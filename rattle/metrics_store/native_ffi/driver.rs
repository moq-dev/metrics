//! Drives the generated `Engine` with files, an object store and zstd.
//!
//! The order of the steps is here, and so is what a failed one leaves behind. What a batch, a block or a checkpoint is,
//! and whether one counts, is up to the engine.
//!
//! The directory of a store has
//!
//! * `<first record>.log`, segments of the log. Each flush starts a new one, and so does a write that failed.
//! * `<flush>.flush`, all blocks of a flush and its checkpoint in one file. This is the flush's commit point: once it is
//!   there, a restart stores the rest of it again, byte for byte.
//! * `checkpoint`, a copy of that of the last flush whose blocks are all in the object store.

use super::disk::{LogStore, NativeLogStore, STAGING};
use super::object_store::{ByteRange, LocalFs, ObjectStore, ObjectStoreError, RangeResponse};
use super::zstd;
use metrics_store::{
    AuthorizedPlan, BlockCache, Codec, CompactConfig, Compactor, Engine, Envelope, FlushFile,
    Index, PageSpan, QueryError, RangeFrame, RawScan, StoreConfig, StoreError, StreamId, TimeRange,
    partition,
};
use std::io::Read;
use std::path::PathBuf;

#[derive(Debug)]
pub enum DriverError {
    Store(StoreError),
    Object(ObjectStoreError),
    Compression,
    Io(std::io::Error),
    /// A file that no store makes. It may have the wrong directory.
    UnknownFile(String),
    Query(QueryError),
}

impl std::fmt::Display for DriverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Store(error) => write!(f, "the store refused: {error:?}"),
            Self::Object(error) => error.fmt(f),
            Self::Compression => f.write_str("zstd failed"),
            Self::Io(error) => write!(f, "the log failed: {error}"),
            Self::UnknownFile(name) => write!(f, "the log has a file that isn't its own: {name}"),
            Self::Query(error) => write!(f, "the query was refused: {error:?}"),
        }
    }
}

impl std::error::Error for DriverError {}

impl From<StoreError> for DriverError {
    fn from(value: StoreError) -> Self {
        Self::Store(value)
    }
}
impl From<ObjectStoreError> for DriverError {
    fn from(value: ObjectStoreError) -> Self {
        Self::Object(value)
    }
}
impl From<QueryError> for DriverError {
    fn from(value: QueryError) -> Self {
        Self::Query(value)
    }
}
impl From<std::io::Error> for DriverError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// What came of a batch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppendOutcome {
    Committed,
    /// It counted before.
    Duplicate,
    /// Nothing of it is stored, so the sender may give it up, or send its samples in another batch.
    Refused(StoreError),
    /// It may come back with the log. Only the very same batch may be sent again.
    Ambiguous,
}

/// What a compaction did, in blocks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Compacted {
    pub written: u32,
    pub deleted: u32,
    /// Those that no rollup can take any more. This is worth an alarm.
    pub stranded: usize,
}

const CHECKPOINT: &str = "checkpoint";
const ZSTD_LEVEL: i32 = 3;

/// A file of the log.
struct Segment {
    name: String,
    first: u64,
    /// How many records are whole, and how long they are together.
    records: u64,
    len: u64,
}

impl Segment {
    fn new(first: u64) -> Self {
        Self {
            name: format!("{first:020}.log"),
            first,
            records: 0,
            len: 0,
        }
    }

    /// Whether every record in it is in a flush.
    fn is_covered(&self, covered: u64) -> bool {
        self.first.saturating_add(self.records) <= covered.saturating_add(1)
    }
}

/// A file of a flush, and when that was sealed.
struct Flushed {
    sequence: u64,
    sealed_ms: u64,
}

fn flush_name(sequence: u64) -> String {
    format!("{sequence:020}.flush")
}

/// How much of the flush that waits is done, so that another try goes on from there.
#[derive(Default)]
struct Progress {
    is_filed: bool,
    published: usize,
}

pub struct StoreDriver {
    engine: Engine,
    log: Box<dyn LogStore>,
    objects: Box<dyn ObjectStore>,
    cache: BlockCache,
    segments: Vec<Segment>,
    flushes: Vec<Flushed>,
    progress: Progress,
    /// Whether the last segment goes on. A new one starts after each flush and each write that failed.
    is_open: bool,
    /// Whether the last segment may have more than its whole records.
    is_torn: bool,
    last_error: Option<DriverError>,
}

impl StoreDriver {
    /// Opens a store whose objects are in a local directory.
    pub fn open(
        object_root: impl Into<PathBuf>,
        log_dir: impl Into<PathBuf>,
        config: StoreConfig,
        cache_budget: u64,
        now_ms: u64,
    ) -> Result<Self, DriverError> {
        let objects = LocalFs::open(object_root)?;
        let log = NativeLogStore::open(log_dir)?;
        Self::open_with_backend(
            Box::new(objects),
            Box::new(log),
            config,
            cache_budget,
            now_ms,
        )
    }

    /// Brings back all that a store had acknowledged. It changes nothing of what it can't read, and fails.
    pub fn open_with_backend(
        objects: Box<dyn ObjectStore>,
        log: Box<dyn LogStore>,
        config: StoreConfig,
        cache_budget: u64,
        now_ms: u64,
    ) -> Result<Self, DriverError> {
        let (key0, key1) = fresh_seed_words()?;
        Self::open_with_backend_seed(objects, log, config, cache_budget, now_ms, key0, key1)
    }

    /// The same with hash words from the caller, for simulations that have to repeat. Each start needs new ones: blocks
    /// tell by them which start of the ring they are from, so with old ones a reader takes new samples for stored ones.
    pub fn open_with_backend_seed(
        objects: Box<dyn ObjectStore>,
        log: Box<dyn LogStore>,
        config: StoreConfig,
        cache_budget: u64,
        now_ms: u64,
        key0: u64,
        key1: u64,
    ) -> Result<Self, DriverError> {
        let engine = Engine::new(config, key0, key1, now_ms)?;
        let mut driver = Self {
            engine,
            log,
            objects,
            cache: BlockCache::seeded(cache_budget, key1)?,
            segments: Vec::new(),
            flushes: Vec::new(),
            progress: Progress::default(),
            is_open: false,
            is_torn: false,
            last_error: None,
        };
        driver.recover(now_ms)?;
        Ok(driver)
    }

    fn recover(&mut self, now_ms: u64) -> Result<(), DriverError> {
        self.find_files()?;
        let files = self.restore()?;
        // The last totals come before anything is replayed, and before any stream counts as forgotten.
        for file in &files {
            for at in 0..file.block_count() {
                self.seed(file.block(at).ok_or(StoreError::Corrupt)?)?;
            }
        }
        drop(files);
        self.engine.settle();
        let logs = self.read_log()?;
        for (at, records) in logs {
            let mut from = 0;
            while let Some(record) = metrics_store::record_at(&records, from)? {
                if self.engine.needs_flush(now_ms) {
                    self.flush(now_ms)?;
                }
                self.engine
                    .replay(now_ms, &records[record.start..record.end])?;
                from = record.next;
            }
            debug_assert_eq!(from, records.len(), "segment {at} was checked before");
        }
        self.drop_covered();
        Ok(())
    }

    fn find_files(&mut self) -> Result<(), DriverError> {
        let numbered = |name: &str, end: &str| {
            name.strip_suffix(end)
                .filter(|number| number.len() == 20)
                .and_then(|number| number.parse::<u64>().ok())
        };
        for name in self.log.list()? {
            if name.ends_with(STAGING) {
                // It was never put in its place, so nothing counts on it.
                self.log.remove(&name)?;
            } else if let Some(first) = numbered(&name, ".log") {
                self.segments.push(Segment::new(first));
            } else if let Some(sequence) = numbered(&name, ".flush") {
                self.flushes.push(Flushed {
                    sequence,
                    sealed_ms: 0,
                });
            } else if name != CHECKPOINT && name != "lock" {
                return Err(DriverError::UnknownFile(name));
            }
        }
        self.segments.sort_by_key(|segment| segment.first);
        self.flushes.sort_by_key(|flush| flush.sequence);
        Ok(())
    }

    /// Goes on from the last flush, and first stores the rest of one that was cut off. Gives the flushes that are here.
    fn restore(&mut self) -> Result<Vec<FlushFile>, DriverError> {
        let checkpoint = match self.log.read(CHECKPOINT) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let mut files = Vec::new();
        for flush in &mut self.flushes {
            let file = FlushFile::decode(&self.log.read(&flush_name(flush.sequence))?)?;
            if file.sequence() != flush.sequence {
                return Err(StoreError::Corrupt.into());
            }
            flush.sealed_ms = file.sealed_ms();
            files.push(file);
        }
        let stored = match &checkpoint {
            Some(checkpoint) => metrics_store::checkpoint_sequence(checkpoint)?,
            None => 0,
        };
        let Some(newest) = files.last() else {
            // The last flush always stays, so without one there was none.
            return if checkpoint.is_none() {
                Ok(files)
            } else {
                Err(StoreError::Corrupt.into())
            };
        };
        if stored.checked_add(1) == Some(newest.sequence()) {
            for at in 0..newest.block_count() {
                let (Some(key), Some(block)) = (newest.key(at), newest.block(at)) else {
                    return Err(StoreError::Corrupt.into());
                };
                publish(&*self.objects, key, block)?;
            }
            self.log.replace(CHECKPOINT, newest.checkpoint())?;
        } else if stored != newest.sequence() {
            return Err(StoreError::Corrupt.into());
        }
        self.engine.restore(newest.checkpoint())?;
        Ok(files)
    }

    fn seed(&mut self, block: &[u8]) -> Result<(), DriverError> {
        let index = open_index(block)?;
        for page in 0..index.page_count() {
            self.engine
                .seed_page(&index, page, &raw_page(&index, page, block)?)?;
        }
        Ok(())
    }

    /// Reads and checks all segments before any of them counts, and cuts off what a crash left at the end.
    fn read_log(&mut self) -> Result<Vec<(u64, Vec<u8>)>, DriverError> {
        let mut logs = Vec::new();
        let count = self.segments.len();
        for (at, segment) in self.segments.iter_mut().enumerate() {
            let mut bytes = self.log.read(&segment.name)?;
            let whole = metrics_store::scan_segment(&bytes, at + 1 == count)?;
            if whole != bytes.len() {
                self.log.truncate(&segment.name, whole as u64)?;
                bytes.truncate(whole);
            }
            segment.len = whole as u64;
            let mut from = 0;
            while let Some(record) = metrics_store::record_at(&bytes, from)? {
                segment.records += 1;
                from = record.next;
            }
            logs.push((segment.first, bytes));
        }
        Ok(logs)
    }

    /// Takes one frame of a source.
    pub fn append(&mut self, now_ms: u64, source: &[u8], frame: &[u8]) -> AppendOutcome {
        self.append_all(now_ms, source, &[frame], None)
    }

    /// Takes frames that have to count together. A request is a digest, and until when a repeat of it is told apart.
    pub fn append_all(
        &mut self,
        now_ms: u64,
        source: &[u8],
        frames: &[&[u8]],
        request: Option<(u128, u64)>,
    ) -> AppendOutcome {
        let envelope = Envelope::new(source).and_then(|mut envelope| {
            for frame in frames {
                envelope.push_frame(frame)?;
            }
            if let Some((digest, expires_ms)) = request {
                envelope.set_request(digest, expires_ms);
            }
            Ok(envelope)
        });
        match envelope {
            Ok(envelope) => self.take(now_ms, &envelope),
            Err(error) => AppendOutcome::Refused(error),
        }
    }

    /// Takes a frame whose samples are mostly history, and stores it right away.
    ///
    /// With a log, a committed frame is safe even if the blocks can't be stored yet. `last_error` says so then.
    pub fn ingest_historical(&mut self, now_ms: u64, source: &[u8], frame: &[u8]) -> AppendOutcome {
        let outcome = self.append(now_ms, source, frame);
        if !matches!(outcome, AppendOutcome::Committed | AppendOutcome::Duplicate) {
            return outcome;
        }
        match self.flush(now_ms) {
            Ok(_) => outcome,
            Err(error) => {
                self.last_error = Some(error);
                if self.engine.has_log() {
                    outcome
                } else {
                    AppendOutcome::Ambiguous
                }
            }
        }
    }

    fn take(&mut self, now_ms: u64, envelope: &Envelope) -> AppendOutcome {
        if self.engine.is_halted() {
            return AppendOutcome::Ambiguous;
        }
        // A record that was reported as ambiguous has to be gone before the log goes on.
        if let Err(error) = self.mend() {
            self.last_error = Some(error);
            return AppendOutcome::Ambiguous;
        }
        // An unauthorized or repeated batch doesn't wait for a flush, and doesn't cause one either.
        match self.engine.admit(now_ms, envelope) {
            Ok(()) | Err(StoreError::Backpressure) => (),
            Err(StoreError::Duplicate) => return AppendOutcome::Duplicate,
            Err(error) => return AppendOutcome::Refused(error),
        }
        if self.engine.needs_flush(now_ms) {
            if let Err(error) = self.flush(now_ms) {
                self.last_error = Some(error);
                return if self.engine.is_halted() {
                    AppendOutcome::Ambiguous
                } else {
                    AppendOutcome::Refused(StoreError::Backpressure)
                };
            }
        }
        match self.engine.admit(now_ms, envelope) {
            Ok(()) => (),
            Err(StoreError::Duplicate) => return AppendOutcome::Duplicate,
            Err(error) => return AppendOutcome::Refused(error),
        }
        if self.engine.has_log() {
            let record = match self.engine.record(now_ms, envelope) {
                Ok(record) => record,
                Err(error) => return AppendOutcome::Refused(error),
            };
            if let Err(error) = self.write(&record) {
                self.last_error = Some(error.into());
                return AppendOutcome::Ambiguous;
            }
        }
        match self.engine.apply(now_ms, envelope) {
            Ok(()) => AppendOutcome::Committed,
            Err(error) => {
                self.last_error = Some(error.into());
                AppendOutcome::Ambiguous
            }
        }
    }

    fn write(&mut self, record: &[u8]) -> std::io::Result<()> {
        if !self.is_open {
            self.segments.push(Segment::new(self.engine.logged() + 1));
            self.is_open = true;
        }
        let segment = self
            .segments
            .last_mut()
            .expect("the log has an open segment");
        if let Err(error) = self.log.append(&segment.name, record) {
            self.is_torn = true;
            return Err(error);
        }
        segment.records += 1;
        segment.len += record.len() as u64;
        Ok(())
    }

    /// Takes back whatever a failed write left. The log then goes on in a new segment.
    fn mend(&mut self) -> Result<(), DriverError> {
        if !self.is_torn {
            return Ok(());
        }
        if let Some(segment) = self.segments.last() {
            self.log.truncate(&segment.name, segment.len)?;
            if segment.records == 0 {
                self.log.remove(&segment.name)?;
                self.segments.pop();
            }
        }
        self.is_torn = false;
        self.is_open = false;
        Ok(())
    }

    /// Flushes if it is time to. Call it now and then, so that the last samples of a quiet store are stored as well.
    pub fn tick(&mut self, now_ms: u64) -> Result<bool, DriverError> {
        if self.engine.needs_flush(now_ms) {
            self.flush(now_ms)
        } else {
            Ok(false)
        }
    }

    /// Stores everything that isn't yet, and says whether there was anything. After an error, another call goes on with
    /// the same flush where this one stopped.
    pub fn flush(&mut self, now_ms: u64) -> Result<bool, DriverError> {
        self.mend()?;
        if self.engine.pending_sequence() == 0 {
            self.progress = Progress::default();
        }
        if !self.engine.seal(now_ms)? {
            return Ok(false);
        }
        // The records from here on are of the next flush.
        self.is_open = false;
        while let Some(page) = self.engine.page() {
            let stored = zstd::compress(page, ZSTD_LEVEL).ok_or(DriverError::Compression)?;
            self.engine.supply(stored)?;
        }
        self.engine.close()?;
        let sequence = self.engine.pending_sequence();
        if !self.progress.is_filed {
            self.log.replace(
                &flush_name(sequence),
                self.engine.flush_file().ok_or(StoreError::Invalid)?,
            )?;
            self.progress.is_filed = true;
        }
        while self.progress.published < self.engine.flush_block_count() {
            let at = self.progress.published;
            let (Some(key), Some(block)) = (self.engine.flush_key(at), self.engine.flush_bytes(at))
            else {
                return Err(StoreError::Invalid.into());
            };
            publish(&*self.objects, key, block)?;
            // Without memory for it, a reader gets the block from the object store.
            let _ = self.cache.insert_block(key, block);
            self.progress.published += 1;
        }
        self.log.replace(
            CHECKPOINT,
            self.engine.flush_checkpoint().ok_or(StoreError::Invalid)?,
        )?;
        self.engine.commit()?;
        self.flushes.push(Flushed {
            sequence,
            sealed_ms: now_ms,
        });
        self.drop_covered();
        self.drop_old_flushes(now_ms);
        Ok(true)
    }

    /// Removes the segments that the last flush has. One that can't be removed now is tried again after the next.
    fn drop_covered(&mut self) {
        let covered = self.engine.covered();
        let mut left = Vec::new();
        for segment in self.segments.drain(..) {
            if !segment.is_covered(covered) {
                left.push(segment);
            } else if let Err(error) = self.log.remove(&segment.name) {
                self.last_error = Some(error.into());
                left.push(segment);
            }
        }
        self.segments = left;
    }

    /// Removes flushes whose streams the live window has let go by now. The last one stays.
    fn drop_old_flushes(&mut self, now_ms: u64) {
        let keep_ms = self.engine.window_ms().saturating_mul(2);
        let mut left = Vec::new();
        let last = self.flushes.last().map_or(0, |flush| flush.sequence);
        for flush in self.flushes.drain(..) {
            if flush.sequence == last || flush.sealed_ms.saturating_add(keep_ms) >= now_ms {
                left.push(flush);
            } else if let Err(error) = self.log.remove(&flush_name(flush.sequence)) {
                self.last_error = Some(error.into());
                left.push(flush);
            }
        }
        self.flushes = left;
    }

    /// A stored block, whose hash is checked unless it is in the cache.
    pub fn read_block(&mut self, key: &str) -> Result<Vec<u8>, DriverError> {
        match self.cache.get(key) {
            Ok(bytes) => Ok(bytes),
            Err(StoreError::NotFound) => {
                let block = self.fetch_block(key)?;
                let _ = self.cache.insert_block(key, &block);
                Ok(block)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn fetch_block(&self, key: &str) -> Result<Vec<u8>, DriverError> {
        let block = self.objects.get(key)?;
        metrics_store::check_block(key, &block)?;
        Ok(block)
    }

    /// Read only the missing prefix of a long directory. A changed length is never a successful retry.
    fn tail(&self, key: &str) -> Result<RangeResponse, DriverError> {
        let probe = self.objects.suffix(key, PROBE)?;
        if probe.bytes.len() as u64 != probe.total_len.min(PROBE) {
            return Err(StoreError::Corrupt.into());
        }
        let need = metrics_store::tail_bytes(key, &probe.bytes, probe.total_len)?;
        if need <= probe.bytes.len() as u64 {
            return Ok(probe);
        }
        let mut bytes = self.exact(
            key,
            probe.total_len,
            probe.total_len - need,
            need - probe.bytes.len() as u64,
        )?;
        bytes
            .try_reserve_exact(probe.bytes.len())
            .map_err(|_| StoreError::Allocation)?;
        bytes.extend_from_slice(&probe.bytes);
        Ok(RangeResponse {
            bytes,
            total_len: probe.total_len,
        })
    }

    fn exact(&self, key: &str, total: u64, offset: u64, len: u64) -> Result<Vec<u8>, DriverError> {
        let response = self.objects.range(key, ByteRange::Exact { offset, len })?;
        if response.total_len != total || response.bytes.len() as u64 != len {
            return Err(StoreError::Corrupt.into());
        }
        Ok(response.bytes)
    }

    /// Leave a directory in the LRU when it fits. A miss never makes an unverified cache entry.
    fn load(&mut self, key: &str) -> Result<Option<RangeResponse>, DriverError> {
        if self.cache.has_directory(key) {
            return Ok(None);
        }
        let response = self.tail(key)?;
        if self
            .cache
            .insert_tail(key, &response.bytes, response.total_len)?
        {
            return Ok(None);
        }
        Ok(Some(response))
    }

    /// Rolls up and merges the blocks of a tenant until nothing is left to do, and deletes what is replaced or too old.
    /// Without a tenant it does so for the blocks that no tenant has.
    pub fn compact(
        &mut self,
        tenant: Option<&str>,
        config: CompactConfig,
        now_ms: u64,
    ) -> Result<Compacted, DriverError> {
        let mut compactor = Compactor::new(tenant, config)?;
        for key in self.objects.list(&partition(tenant)?, None)? {
            // Recheck the live object before trusting it to retire sources, even after a failed earlier run.
            let tail = self.tail(&key)?;
            compactor.add_tail(&key, &tail.bytes, tail.total_len)?;
            if tail.total_len == tail.bytes.len() as u64 {
                self.cache.insert_block(&key, &tail.bytes)?;
            }
        }
        let mut written = 0;
        while compactor.plan(now_ms)? {
            // Keep primary inputs open for the step. Additional overlaps can be sparse and unbounded in count.
            let mut open = std::collections::BTreeMap::new();
            while let Some((block, page)) = compactor.wants() {
                let key = compactor.key(block).ok_or(StoreError::Invalid)?;
                let stored = if self.cache.has_block(key) {
                    self.cache.stored(key, page.at)?
                } else if !compactor.wants_whole() {
                    let (offset, len) = compactor.page_range().ok_or(StoreError::Invalid)?;
                    let bytes = self.exact(key, page.total, offset, len)?;
                    let mut consumed = 0;
                    while consumed < len {
                        let (at, next) = compactor.wants().ok_or(StoreError::Invalid)?;
                        if at != block || next.offset != offset + consumed {
                            return Err(StoreError::Invalid.into());
                        }
                        let stored = page_bytes(&bytes, offset, next)?;
                        next.check(stored)?;
                        compactor.read(&decode_page(next.codec, stored, next.raw_len)?)?;
                        consumed += u64::from(next.stored_len);
                    }
                    continue;
                } else {
                    if let std::collections::btree_map::Entry::Vacant(place) = open.entry(block) {
                        let bytes = self.exact(key, page.total, 0, page.total)?;
                        compactor.verify_block(block, &bytes)?;
                        place.insert(bytes);
                    }
                    page_bytes(open.get(&block).ok_or(StoreError::Invalid)?, 0, page)?
                };
                compactor.read(&decode_page(page.codec, stored, page.raw_len)?)?;
            }
            if !compactor.finish()? {
                continue;
            }
            while let Some(page) = compactor.page() {
                let stored = zstd::compress(page, ZSTD_LEVEL).ok_or(DriverError::Compression)?;
                compactor.supply(stored)?;
            }
            let (Some(key), Some(block)) = (compactor.output_key(), compactor.output_bytes())
            else {
                return Err(StoreError::Invalid.into());
            };
            let (key, block) = (key.to_owned(), block.to_vec());
            publish(&*self.objects, &key, &block)?;
            compactor.add(&key, &block)?;
            written += 1;
        }
        let stranded = compactor.stranded()?;
        let leased = self.engine.leased()?;
        for at in compactor.to_verify(now_ms, &leased)? {
            let key = compactor.key(at).ok_or(StoreError::Invalid)?;
            let total = compactor.total(at).ok_or(StoreError::Invalid)?;
            let bytes = self.exact(key, total, 0, total)?;
            compactor.verify_block(at, &bytes)?;
        }
        let mut deleted = 0;
        for at in compactor.expired(now_ms, &leased)? {
            deleted += u32::from(
                self.objects
                    .delete(compactor.key(at).ok_or(StoreError::Invalid)?)?,
            );
        }
        Ok(Compacted {
            written,
            deleted,
            stranded,
        })
    }

    /// Deletes every stored block of a tenant, and gives how many there were. What is live or waits for a flush goes on.
    pub fn delete_tenant(&mut self, tenant: &str, cache_budget: u64) -> Result<u32, DriverError> {
        let cache = BlockCache::seeded(cache_budget, fresh_seed_words()?.1)?;
        let deleted = self.objects.delete_prefix(&partition(Some(tenant))?)?;
        self.cache = cache;
        Ok(deleted)
    }

    /// Accepts a time that `append` refuses as a jump, once the host's clock is known to be right.
    pub fn advance_clock(&mut self, now_ms: u64) {
        self.engine.advance_clock(now_ms);
    }

    /// The last thing that went wrong without failing a call.
    pub fn last_error(&self) -> Option<&DriverError> {
        self.last_error.as_ref()
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn cache_used_bytes(&self) -> u64 {
        self.cache.used_bytes()
    }

    /// Answers a plan over a range up to now, from the stored tiers and what the ring has beyond them.
    ///
    /// `config` is the one that `compact` has, as it says since when each tier keeps everything.
    pub fn query(
        &mut self,
        plan: AuthorizedPlan,
        range: TimeRange,
        config: CompactConfig,
        now_ms: u64,
    ) -> Result<RangeFrame, DriverError> {
        self.make_readable(now_ms)?;
        let id = self.engine.open_query(plan, range, config, now_ms)?;
        self.or_cancel(id, |driver| {
            driver.find_history(id)?;
            driver.read_history(id)
        })
    }

    /// The same for a scan of series as they are, for PromQL and operators of the store.
    pub fn scan_raw_series(
        &mut self,
        scan: RawScan,
        range: TimeRange,
        config: CompactConfig,
        now_ms: u64,
    ) -> Result<RangeFrame, DriverError> {
        self.make_readable(now_ms)?;
        let id = self.engine.open_scan(scan, range, config, now_ms)?;
        self.or_cancel(id, |driver| {
            driver.find_history(id)?;
            driver.read_history(id)
        })
    }

    /// Follows a live range. The first `next_frame` has its history, whose blocks no compaction deletes until then, and
    /// each one after it what came into the ring since. The two meet at a cursor and not at a time, so a sample that is
    /// late is in the next frame.
    pub fn subscribe(
        &mut self,
        plan: AuthorizedPlan,
        range: TimeRange,
        config: CompactConfig,
        now_ms: u64,
    ) -> Result<StreamId, DriverError> {
        self.make_readable(now_ms)?;
        let id = self.engine.follow(plan, range, config, now_ms)?;
        self.or_cancel(id, |driver| driver.find_history(id))?;
        Ok(id)
    }

    /// The next frame of a subscription, or nothing if none is due. If its history can't be read, the subscription ends.
    /// A later frame that fails can be tried again.
    pub fn next_frame(
        &mut self,
        id: StreamId,
        now_ms: u64,
    ) -> Result<Option<RangeFrame>, DriverError> {
        if self.engine.is_halted() {
            return Err(StoreError::Ambiguous.into());
        }
        if self.engine.has_history(id) {
            return self
                .or_cancel(id, |driver| driver.read_history(id))
                .map(Some);
        }
        Ok(self.engine.poll(id, now_ms)?)
    }

    /// Ends a subscription, and says whether there was one.
    pub fn unsubscribe(&mut self, id: StreamId) -> bool {
        self.engine.cancel(id)
    }

    /// Stores what is neither in the ring nor in a block that is stored, as a reader would miss it.
    fn make_readable(&mut self, now_ms: u64) -> Result<(), DriverError> {
        if self.engine.is_halted() {
            return Err(StoreError::Ambiguous.into());
        }
        // The first one may only end a flush that is from before some of it.
        for _ in 0..2 {
            if self.engine.has_unread() {
                self.flush(now_ms)?;
            }
        }
        if self.engine.has_unread() {
            return Err(StoreError::Backpressure.into());
        }
        Ok(())
    }

    /// Lets go of all that a reader holds if a step of it fails.
    fn or_cancel<T>(
        &mut self,
        id: StreamId,
        step: impl FnOnce(&mut Self) -> Result<T, DriverError>,
    ) -> Result<T, DriverError> {
        let result = step(self);
        if result.is_err() {
            self.engine.cancel(id);
        }
        result
    }

    /// Lists the blocks that may have some of a reader's history and reads their footers, until it is clear which pages
    /// it needs. From then on it holds the blocks of those.
    fn find_history(&mut self, id: StreamId) -> Result<(), DriverError> {
        let mut at = 0;
        while let Some(prefix) = self.engine.list_prefix(id, at).map(str::to_owned) {
            for key in self.objects.list(&prefix, None)? {
                // A local store may have a file that is still being written.
                if key.ends_with(".blk") {
                    self.engine.offer(id, &key)?;
                }
            }
            at += 1;
        }
        self.engine.offered(id)?;
        loop {
            while let Some(key) = self.engine.wants_block(id).map(str::to_owned) {
                match self.load(&key)? {
                    Some(tail) => self
                        .engine
                        .add_block_tail(id, &tail.bytes, tail.total_len)?,
                    None => self.engine.add_cached(id, &mut self.cache)?,
                }
            }
            if self.engine.plan_reads(id)? {
                return Ok(());
            }
        }
    }

    /// Reads those pages. All pages of a block follow each other, so each block is opened once.
    fn read_history(&mut self, id: StreamId) -> Result<RangeFrame, DriverError> {
        while let Some(key) = self.engine.wants_page_of(id).map(str::to_owned) {
            if self.cache.has_block(&key) {
                while self.engine.wants_page_of(id) == Some(&key) {
                    let page = self.engine.wants_page(id).ok_or(StoreError::Invalid)?;
                    let raw =
                        decode_page(page.codec, self.cache.stored(&key, page.at)?, page.raw_len)?;
                    self.engine.supply_page(id, &raw)?;
                }
                continue;
            }
            let total = self.engine.wants_page(id).ok_or(StoreError::Invalid)?.total;
            let whole = self.engine.wants_whole(id);
            while self.engine.wants_page_of(id) == Some(&key) {
                let (offset, len) = if whole {
                    (0, total)
                } else {
                    self.engine.page_range(id).ok_or(StoreError::Invalid)?
                };
                let bytes = self.exact(&key, total, offset, len)?;
                if whole {
                    self.cache.insert_tail(&key, &bytes, total)?;
                }
                while self.engine.wants_page_of(id) == Some(&key) {
                    let page = self.engine.wants_page(id).ok_or(StoreError::Invalid)?;
                    if page.offset < offset
                        || page.offset + u64::from(page.stored_len) > offset + len
                    {
                        break;
                    }
                    let stored = page_bytes(&bytes, offset, page)?;
                    if !whole {
                        page.check(stored)?;
                    }
                    let raw = decode_page(page.codec, stored, page.raw_len)?;
                    self.engine.supply_page(id, &raw)?;
                }
            }
        }
        Ok(self.engine.take_history(id)?)
    }
}

const PROBE: u64 = 64 << 10;

fn page_bytes(bytes: &[u8], offset: u64, page: PageSpan) -> Result<&[u8], DriverError> {
    let from = usize::try_from(page.offset.checked_sub(offset).ok_or(StoreError::Corrupt)?)
        .map_err(|_| StoreError::Limit)?;
    bytes
        .get(from..from.saturating_add(page.stored_len as usize))
        .ok_or(StoreError::Corrupt.into())
}

/// Stores a block under its name. If something has the name, that has to be the very same block.
fn publish(objects: &dyn ObjectStore, key: &str, block: &[u8]) -> Result<(), DriverError> {
    if objects.put_if_absent(key, block)? || objects.get(key)? == block {
        Ok(())
    } else {
        Err(StoreError::Conflict.into())
    }
}

fn open_index(block: &[u8]) -> Result<Index, DriverError> {
    Index::open(block, block.len() as u64).map_err(|_| StoreError::Corrupt.into())
}

fn raw_page(index: &Index, page: usize, block: &[u8]) -> Result<Vec<u8>, DriverError> {
    let stored = index.stored(page, block).map_err(|_| StoreError::Corrupt)?;
    let raw_len = index.page(page).ok_or(StoreError::Corrupt)?.raw_len;
    decode_page(index.codec(), stored, raw_len)
}

fn decode_page(codec: Codec, stored: &[u8], raw_len: u32) -> Result<Vec<u8>, DriverError> {
    match codec {
        Codec::Raw => {
            let mut raw = Vec::new();
            raw.try_reserve_exact(stored.len())
                .map_err(|_| StoreError::Allocation)?;
            raw.extend_from_slice(stored);
            Ok(raw)
        }
        Codec::Zstd => zstd::decompress(stored, raw_len).ok_or(DriverError::Compression),
    }
}

fn fresh_seed_words() -> std::io::Result<(u64, u64)> {
    let mut words = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut words)?;
    let word = |at: usize| u64::from_le_bytes(std::array::from_fn(|byte| words[at + byte]));
    Ok((word(0), word(8)))
}
