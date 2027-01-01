//! The local files of a store: segments of the log, flushes, and the checkpoint.
//!
//! Nothing here knows what the bytes mean. #94 is to port this to `std::fs::logged` of Rattle.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

/// What a store asks of its directory. Every call can fail, so a test can refuse each one, or stop at it as a crash does.
pub trait LogStore: Send {
    /// The names of all files.
    fn list(&self) -> io::Result<Vec<String>>;
    fn read(&self, name: &str) -> io::Result<Vec<u8>>;
    /// Adds bytes to the end of a file, which it makes if there is none, and waits until they are durable. After an error
    /// any part of them may be there.
    fn append(&mut self, name: &str, bytes: &[u8]) -> io::Result<()>;
    /// Cuts a file to its first bytes, and waits until that is durable.
    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()>;
    /// Puts a whole file in the place of the one with this name, and waits until it is durable. A crash leaves one of
    /// the two.
    fn replace(&mut self, name: &str, bytes: &[u8]) -> io::Result<()>;
    /// Removes a file. It is no error if there is none.
    fn remove(&mut self, name: &str) -> io::Result<()>;
}

/// The end of the name of a file that isn't whole yet.
pub const STAGING: &str = ".tmp";

pub fn sync_directory(directory: &Path) -> io::Result<()> {
    File::open(directory)?.sync_all()
}

fn parent_of(path: &Path) -> Option<&Path> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
}

/// Makes a directory with all above it, each of which then has its entry on disk. None is made before the one above it
/// is on disk, so if this one is here, only its own entry may be missing.
pub fn create_directories(directory: &Path) -> io::Result<()> {
    if directory.is_dir() {
        return parent_of(directory).map_or(Ok(()), sync_directory);
    }
    if let Some(parent) = parent_of(directory) {
        create_directories(parent)?;
        match fs::create_dir(directory) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
            _ => sync_directory(parent),
        }
    } else {
        fs::create_dir_all(directory)
    }
}

/// A directory that one store has for itself.
pub struct NativeLogStore {
    directory: PathBuf,
    /// The log is open while it is written. It is opened again after an error, as an fsync that failed may be reported
    /// only once.
    open: Option<(String, File)>,
    /// Holds the lock on the directory.
    lock: File,
}

impl NativeLogStore {
    /// Fails if another process has the directory.
    pub fn open(directory: impl Into<PathBuf>) -> io::Result<Self> {
        let directory = directory.into();
        create_directories(&directory)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(directory.join("lock"))?;
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::Error(error) => error,
            fs::TryLockError::WouldBlock => {
                io::Error::new(ErrorKind::WouldBlock, "another store has this directory")
            }
        })?;
        Ok(Self {
            directory,
            open: None,
            lock,
        })
    }

    fn append_open(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        if self.open.as_ref().is_none_or(|(open, _)| open != name) {
            let path = self.directory.join(name);
            let file = OpenOptions::new().append(true).create(true).open(&path)?;
            // A previous create may have stopped before syncing the name.
            sync_directory(&self.directory)?;
            self.open = Some((name.to_owned(), file));
        }
        let (_, file) = self.open.as_mut().expect("the file was just opened");
        file.write_all(bytes)?;
        file.sync_data()
    }
}

impl Drop for NativeLogStore {
    fn drop(&mut self) {
        // A process that is being started has a copy of the file until it runs, which would keep the lock.
        let _ = self.lock.unlock();
    }
}

impl LogStore for NativeLogStore {
    fn list(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        Ok(names)
    }

    fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        fs::read(self.directory.join(name))
    }

    fn append(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let result = self.append_open(name, bytes);
        if result.is_err() {
            self.open = None;
        }
        result
    }

    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()> {
        self.open = None;
        let path = self.directory.join(name);
        let file = match OpenOptions::new().write(true).open(&path) {
            Ok(file) => file,
            // The write that failed didn't even make the file.
            Err(error) if error.kind() == ErrorKind::NotFound && len == 0 => {
                return sync_directory(&self.directory);
            }
            Err(error) => return Err(error),
        };
        file.set_len(len)?;
        file.sync_all()
    }

    fn replace(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let staged = self.directory.join(format!("{name}{STAGING}"));
        let result = (|| {
            let mut file = File::create(&staged)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            fs::rename(&staged, self.directory.join(name))?;
            sync_directory(&self.directory)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&staged);
        }
        result
    }

    fn remove(&mut self, name: &str) -> io::Result<()> {
        if self.open.as_ref().is_some_and(|(open, _)| open == name) {
            self.open = None;
        }
        match fs::remove_file(self.directory.join(name)) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => sync_directory(&self.directory),
        }
    }
}
