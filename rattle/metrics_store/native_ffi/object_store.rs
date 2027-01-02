//! Small audited object-store edge.
//!
//! Rattle owns key construction, block validation, cache admission, and the
//! conditional-create contract. This module owns only host I/O. Callers choose
//! one backend while constructing the store and keep it behind `dyn ObjectStore`
//! for deterministic crash and outage simulation.

use super::disk::{create_directories, sync_directory};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug)]
pub enum ObjectStoreError {
    Io(std::io::Error),
    InvalidKey,
    NotFound,
    HttpStatus(u16),
}

impl std::fmt::Display for ObjectStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "the object store failed: {error}"),
            Self::InvalidKey => f.write_str("no object has such a key"),
            Self::NotFound => f.write_str("there is no such object"),
            Self::HttpStatus(status) => write!(f, "the object store answered {status}"),
        }
    }
}

impl std::error::Error for ObjectStoreError {}

/// The object length and bytes must come from the same immutable version.
#[derive(Debug, PartialEq, Eq)]
pub struct RangeResponse {
    pub bytes: Vec<u8>,
    pub total_len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteRange {
    /// Up to this many bytes, ending exactly at EOF. A short object comes back whole.
    Suffix(u64),
    /// Exactly this many bytes. A short object or an offset past EOF is an error.
    Exact { offset: u64, len: u64 },
}

impl ByteRange {
    pub fn bounds(self, total: u64) -> Result<(u64, u64), ObjectStoreError> {
        match self {
            Self::Suffix(n) => Ok((total.saturating_sub(n), n.min(total))),
            Self::Exact { offset, len } if offset <= total && len <= total - offset => {
                Ok((offset, len))
            }
            _ => Err(ObjectStoreError::Io(ErrorKind::UnexpectedEof.into())),
        }
    }
}

pub trait ObjectStore: Send + Sync {
    fn range(&self, key: &str, range: ByteRange) -> Result<RangeResponse, ObjectStoreError>;
    fn suffix(&self, key: &str, len: u64) -> Result<RangeResponse, ObjectStoreError> {
        self.range(key, ByteRange::Suffix(len))
    }
    fn put_if_absent(&self, key: &str, bytes: &[u8]) -> Result<bool, ObjectStoreError>;
    fn get(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError>;
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
    ) -> Result<Vec<String>, ObjectStoreError>;
    fn delete(&self, key: &str) -> Result<bool, ObjectStoreError>;
    fn delete_prefix(&self, prefix: &str) -> Result<u32, ObjectStoreError>;
}

fn count_files(path: &Path) -> Result<u32, ObjectStoreError> {
    let mut count = 0u32;
    for entry in fs::read_dir(path).map_err(ObjectStoreError::Io)? {
        let entry = entry.map_err(ObjectStoreError::Io)?;
        let file_type = entry.file_type().map_err(ObjectStoreError::Io)?;
        if file_type.is_dir() {
            count = count.saturating_add(count_files(&entry.path())?);
        } else if file_type.is_file() {
            count = count.saturating_add(1);
        }
    }
    Ok(count)
}

fn list_files(root: &Path, path: &Path, out: &mut Vec<String>) -> Result<(), ObjectStoreError> {
    for entry in fs::read_dir(path).map_err(ObjectStoreError::Io)? {
        let entry = entry.map_err(ObjectStoreError::Io)?;
        if path == root && entry.file_name() == STAGING {
            continue;
        }
        let child = entry.path();
        if entry.file_type().map_err(ObjectStoreError::Io)?.is_dir() {
            list_files(root, &child, out)?;
        } else if entry.file_type().map_err(ObjectStoreError::Io)?.is_file() {
            let relative = child
                .strip_prefix(root)
                .map_err(|_| ObjectStoreError::InvalidKey)?;
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

fn relative(root: &Path, key: &str) -> Result<PathBuf, ObjectStoreError> {
    if key.is_empty()
        || key.starts_with('/')
        || key.contains(['\\', '\0', '\r', '\n'])
        || key
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || key.split('/').next() == Some(STAGING)
    {
        return Err(ObjectStoreError::InvalidKey);
    }
    Ok(root.join(key))
}

// Even a missing file may have just been removed without a successful sync.
// If an ancestor was removed too, persist its absence in the first surviving parent.
fn sync_parent(path: &Path) -> Result<(), ObjectStoreError> {
    for parent in path.ancestors().skip(1) {
        match sync_directory(parent) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            result => return result.map_err(ObjectStoreError::Io),
        }
    }
    Err(ObjectStoreError::InvalidKey)
}

fn canonical_prefix(prefix: &str) -> Result<String, ObjectStoreError> {
    let trimmed = prefix.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(ObjectStoreError::InvalidKey);
    }
    let _ = relative(Path::new("."), trimmed)?;
    Ok(format!("{trimmed}/"))
}

fn canonical_list_prefix(prefix: &str) -> Result<String, ObjectStoreError> {
    let trimmed = prefix.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    canonical_prefix(trimmed)
}

/// The directory of files that aren't whole yet. No key can name it.
const STAGING: &str = ".staging";

/// Local filesystem backend. A file is synced before it gets its name, and never takes a name that is there.
pub struct LocalFs {
    root: PathBuf,
}

impl LocalFs {
    /// Removes what a crash left. If another process is about to publish one of these files, its call fails, and it has
    /// to try again.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, ObjectStoreError> {
        let root = root.into();
        let staging = root.join(STAGING);
        create_directories(&staging).map_err(ObjectStoreError::Io)?;
        for entry in fs::read_dir(&staging).map_err(ObjectStoreError::Io)? {
            match fs::remove_file(entry.map_err(ObjectStoreError::Io)?.path()) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(ObjectStoreError::Io(error));
                }
                _ => (),
            }
        }
        Ok(Self { root })
    }

    /// Gives a whole file its name, and says whether that was free.
    fn publish(staged: &Path, bytes: &[u8], path: &Path) -> std::io::Result<bool> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(staged)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        let parent = path.parent().ok_or(ErrorKind::InvalidInput)?;
        create_directories(parent)?;
        let is_new = match fs::hard_link(staged, path) {
            Ok(()) => true,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => false,
            Err(error) => return Err(error),
        };
        // If the name was taken, whoever took it may not have come this far.
        sync_directory(parent)?;
        Ok(is_new)
    }
}

impl ObjectStore for LocalFs {
    fn range(&self, key: &str, range: ByteRange) -> Result<RangeResponse, ObjectStoreError> {
        let mut file = fs::File::open(relative(&self.root, key)?).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                ObjectStoreError::NotFound
            } else {
                ObjectStoreError::Io(error)
            }
        })?;
        let total_len = file.metadata().map_err(ObjectStoreError::Io)?.len();
        let (start, len) = range.bounds(total_len)?;
        file.seek(SeekFrom::Start(start))
            .map_err(ObjectStoreError::Io)?;
        let mut bytes = Vec::new();
        file.take(len)
            .read_to_end(&mut bytes)
            .map_err(ObjectStoreError::Io)?;
        if bytes.len() as u64 != len {
            return Err(ObjectStoreError::Io(ErrorKind::UnexpectedEof.into()));
        }
        Ok(RangeResponse { bytes, total_len })
    }

    fn put_if_absent(&self, key: &str, bytes: &[u8]) -> Result<bool, ObjectStoreError> {
        // No two calls share a file, whether they come from threads or from processes.
        static CALLS: AtomicU64 = AtomicU64::new(0);
        let path = relative(&self.root, key)?;
        let call = CALLS.fetch_add(1, Ordering::Relaxed);
        let staged = self
            .root
            .join(STAGING)
            .join(format!("{}-{call}", std::process::id()));
        let result = Self::publish(&staged, bytes, &path);
        let _ = fs::remove_file(&staged);
        result.map_err(ObjectStoreError::Io)
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError> {
        let mut file = fs::File::open(relative(&self.root, key)?).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                ObjectStoreError::NotFound
            } else {
                ObjectStoreError::Io(error)
            }
        })?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(ObjectStoreError::Io)?;
        Ok(bytes)
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
    ) -> Result<Vec<String>, ObjectStoreError> {
        let trimmed = prefix.trim_end_matches('/');
        let prefix_path = if trimmed.is_empty() {
            self.root.clone()
        } else {
            relative(&self.root, trimmed)?
        };
        let mut keys = Vec::new();
        if prefix_path.try_exists().map_err(ObjectStoreError::Io)? && !prefix_path.is_file() {
            list_files(&self.root, &prefix_path, &mut keys)?;
            keys.retain(|key| start_after.is_none_or(|after| key.as_str() > after));
            keys.sort();
        }
        Ok(keys)
    }

    fn delete(&self, key: &str) -> Result<bool, ObjectStoreError> {
        let path = relative(&self.root, key)?;
        let deleted = match fs::remove_file(&path) {
            Ok(()) => true,
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(ObjectStoreError::Io(error)),
        };
        sync_parent(&path)?;
        Ok(deleted)
    }

    fn delete_prefix(&self, prefix: &str) -> Result<u32, ObjectStoreError> {
        let canonical = canonical_prefix(prefix)?;
        let path = relative(&self.root, canonical.trim_end_matches('/'))?;
        if !path.try_exists().map_err(ObjectStoreError::Io)? || path.is_file() {
            sync_parent(&path)?;
            return Ok(0);
        }
        let count = count_files(&path)?;
        fs::remove_dir_all(&path).map_err(ObjectStoreError::Io)?;
        sync_parent(&path)?;
        Ok(count)
    }
}

/// HTTP adapters for S3, B2, and R2 implement this request seam. The caller
/// supplies TLS, credentials, and retries. The storage contract stays identical
/// and conditional creates must send `If-None-Match: *`.
pub trait ObjectTransport: Send + Sync {
    fn request(
        &self,
        method: &str,
        key: &str,
        body: &[u8],
        if_none_match: bool,
    ) -> Result<(u16, Vec<u8>), ObjectStoreError>;
}

pub struct HttpObjectStore<T> {
    pub transport: T,
}

impl<T: ObjectTransport> ObjectStore for HttpObjectStore<T> {
    // This legacy transport cannot express conditional ranges or validate Content-Range.
    fn range(&self, _: &str, _: ByteRange) -> Result<RangeResponse, ObjectStoreError> {
        Err(ObjectStoreError::Io(ErrorKind::Unsupported.into()))
    }
    fn put_if_absent(&self, key: &str, bytes: &[u8]) -> Result<bool, ObjectStoreError> {
        let (status, _) = self.transport.request("PUT", key, bytes, true)?;
        match status {
            200..=299 => Ok(true),
            304 | 412 => Ok(false),
            404 => Err(ObjectStoreError::NotFound),
            _ => Err(ObjectStoreError::HttpStatus(status)),
        }
    }
    fn get(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError> {
        let (status, bytes) = self.transport.request("GET", key, &[], false)?;
        if (200..=299).contains(&status) {
            Ok(bytes)
        } else if status == 404 {
            Err(ObjectStoreError::NotFound)
        } else {
            Err(ObjectStoreError::HttpStatus(status))
        }
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
    ) -> Result<Vec<String>, ObjectStoreError> {
        let cursor = start_after.unwrap_or("").as_bytes();
        let canonical = canonical_list_prefix(prefix)?;
        let (status, bytes) = self.transport.request("LIST", &canonical, cursor, false)?;
        if !(200..=299).contains(&status) {
            return if status == 404 {
                Err(ObjectStoreError::NotFound)
            } else {
                Err(ObjectStoreError::HttpStatus(status))
            };
        }
        let mut keys = Vec::new();
        for line in bytes.split(|byte| *byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            let key = std::str::from_utf8(line).map_err(|_| ObjectStoreError::InvalidKey)?;
            if !key.starts_with(&canonical) || start_after.is_some_and(|after| key <= after) {
                continue;
            }
            relative(Path::new("."), key)?;
            keys.push(key.to_owned());
        }
        keys.sort();
        keys.dedup();
        Ok(keys)
    }

    fn delete(&self, key: &str) -> Result<bool, ObjectStoreError> {
        let (status, _) = self.transport.request("DELETE", key, &[], false)?;
        match status {
            200..=299 => Ok(true),
            404 => Ok(false),
            _ => Err(ObjectStoreError::HttpStatus(status)),
        }
    }
    fn delete_prefix(&self, prefix: &str) -> Result<u32, ObjectStoreError> {
        let canonical = canonical_prefix(prefix)?;
        let (status, bytes) = self
            .transport
            .request("DELETE_PREFIX", &canonical, &[], false)?;
        if !(200..=299).contains(&status) {
            return if status == 404 {
                Err(ObjectStoreError::NotFound)
            } else {
                Err(ObjectStoreError::HttpStatus(status))
            };
        }
        if bytes.len() != 4 {
            return Err(ObjectStoreError::InvalidKey);
        }
        Ok(u32::from_le_bytes(
            bytes.try_into().map_err(|_| ObjectStoreError::InvalidKey)?,
        ))
    }
}
