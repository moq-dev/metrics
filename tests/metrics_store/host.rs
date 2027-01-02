//! Test host for generated metrics_store. The journal and recovery choose and order all durable operations.

use crate::world::{ObjectStoreError, World};
use metrics_store::{Action, Fetch, Rewrite};
use metrics_store::{
    AuthorizedPlan, BlockCache, Codec, CompactConfig, Compactor, Engine, Envelope, Journal,
    Persist, QueryError, RangeFrame, RawScan, Recovery, Reload, StoreConfig, StoreError, StreamId,
    TimeRange, partition,
};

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
            Self::Store(StoreError::UncoveredV2) => f.write_str(
                "unflushed v2 log records. Open and flush with the old version before upgrading",
            ),
            Self::Store(StoreError::UncoveredV1) => f.write_str(
                "unflushed v1 log records. Open and flush with the old version before upgrading",
            ),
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

const ZSTD_LEVEL: u8 = 3;

pub struct StoreDriver {
    engine: Engine,
    objects: World,
    cache: BlockCache,
    journal: Journal,
    encoder: metrics_block::ZstdEncoder,
    last_error: Option<DriverError>,
}

impl StoreDriver {
    pub fn open_with_backend_seed(
        objects: World,
        config: StoreConfig,
        cache_budget: u64,
        now_ms: u64,
        key0: u64,
        key1: u64,
    ) -> Result<Self, DriverError> {
        let mut engine = Engine::new(config, key0, key1, now_ms)?;
        {
            let mut state = objects.state();
            let state = &mut *state;
            for key in state.objects.keys() {
                if let Some((name, _)) = key.split_once('/') {
                    if let std::collections::btree_map::Entry::Vacant(slot) =
                        state.expired.entry(format!("{name}/"))
                    {
                        slot.insert(metrics_store::Expired::initial()?);
                    }
                }
            }
            for (prefix, bytes) in &state.expired {
                engine.load_expired(prefix, bytes)?;
            }
        }
        let mut driver = Self {
            engine,
            objects,
            cache: BlockCache::seeded(cache_budget, key1)?,
            journal: Journal::new(),
            encoder: metrics_block::ZstdEncoder::new(),
            last_error: None,
        };
        driver.recover(now_ms)?;
        Ok(driver)
    }

    fn recover(&mut self, now_ms: u64) -> Result<(), DriverError> {
        let mut recovery = Recovery::new();
        for name in self.objects.files()? {
            if let Err(error) = recovery.discover(&name) {
                return Err(if error == StoreError::Invalid {
                    DriverError::UnknownFile(name)
                } else {
                    error.into()
                });
            }
        }
        let mut input = None;
        loop {
            let action = recovery.advance(&mut self.journal, &mut self.engine, now_ms, input)?;
            input = None;
            let name = recovery.name().ok_or(StoreError::Invalid);
            match action {
                Reload::Discard => self.objects.remove(name?)?,
                Reload::Checkpoint | Reload::File | Reload::Segment => {
                    match self.objects.read(name?) {
                        Ok(bytes) => input = Some(bytes),
                        Err(error)
                            if action == Reload::Checkpoint
                                && error.kind() == std::io::ErrorKind::NotFound =>
                        {
                            ()
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
                Reload::Publish => publish(&self.objects, name?, recovery.bytes()?)?,
                Reload::Replace => self.objects.replace(name?, recovery.bytes()?)?,
                Reload::Decompress { raw_len } => {
                    input = Some(decode_page(Codec::Zstd, recovery.bytes()?, raw_len)?)
                }
                Reload::Truncate { len } => self.objects.truncate(name?, len)?,
                Reload::Flush => {
                    self.flush(now_ms)?;
                }
                Reload::Retire => self.retire()?,
                Reload::Done => return Ok(()),
                Reload::List => return Err(StoreError::Invalid.into()),
            }
        }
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
        let prepared = match self.engine.prepare_or_flush(now_ms, envelope) {
            Ok(Some(record)) => Ok(record),
            Err(error) => Err(error),
            Ok(None) => {
                if let Err(error) = self.flush(now_ms) {
                    self.last_error = Some(error);
                    return if self.engine.is_halted() {
                        AppendOutcome::Ambiguous
                    } else {
                        AppendOutcome::Refused(StoreError::Backpressure)
                    };
                }
                self.engine.prepare(now_ms, envelope)
            }
        };
        let record = match prepared {
            Ok(record) => record,
            Err(StoreError::Duplicate) => return AppendOutcome::Duplicate,
            Err(error) => return AppendOutcome::Refused(error),
        };
        if self.engine.has_log() {
            if let Err(error) = self.journal.append(&self.engine) {
                self.engine.abort_append();
                return AppendOutcome::Refused(error);
            }
            if let Err(error) = self.write(&record) {
                self.engine.abort_append();
                self.last_error = Some(error);
                return AppendOutcome::Ambiguous;
            }
        }
        match self.engine.commit_append() {
            Ok(_) => AppendOutcome::Committed,
            Err(error) => {
                self.last_error = Some(error.into());
                AppendOutcome::Ambiguous
            }
        }
    }

    fn write(&mut self, record: &[u8]) -> Result<(), DriverError> {
        self.objects
            .append(self.journal.active().ok_or(StoreError::Invalid)?, record)?;
        Ok(self.journal.appended(record.len() as u64)?)
    }

    fn mend(&mut self) -> Result<(), DriverError> {
        if let Some(len) = self.journal.repair() {
            let name = self.journal.active().ok_or(StoreError::Invalid)?;
            self.objects.truncate(name, len)?;
            if len == 0 {
                self.objects.remove(name)?;
            }
            self.journal.repaired();
        }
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
        loop {
            match self.journal.next(&mut self.engine, now_ms)? {
                Persist::Idle => return Ok(false),
                Persist::Compress => {
                    let stored = self
                        .encoder
                        .compress(self.engine.page().ok_or(StoreError::Invalid)?, ZSTD_LEVEL)
                        .map_err(|_| DriverError::Compression)?;
                    self.engine.supply(stored)?;
                    continue;
                }
                Persist::File => self.objects.replace(
                    self.journal.name().ok_or(StoreError::Invalid)?,
                    self.engine.flush_file().ok_or(StoreError::Invalid)?,
                )?,
                Persist::Publish { at } => {
                    let key = self.engine.flush_key(at).ok_or(StoreError::Invalid)?;
                    let block = self.engine.flush_bytes(at).ok_or(StoreError::Invalid)?;
                    publish(&self.objects, key, block)?;
                    let _ = self.cache.insert_block(key, block);
                }
                Persist::Checkpoint => self.objects.replace(
                    self.journal.name().ok_or(StoreError::Invalid)?,
                    self.engine.flush_checkpoint().ok_or(StoreError::Invalid)?,
                )?,
                Persist::Retire => {
                    self.retire()?;
                    continue;
                }
                Persist::Committed => return Ok(true),
            }
            self.journal.persisted(&mut self.engine, now_ms)?;
        }
    }

    fn retire(&mut self) -> Result<(), DriverError> {
        let result = self
            .objects
            .remove(self.journal.retiring().ok_or(StoreError::Invalid)?);
        self.journal.retired(result.is_ok());
        if let Err(error) = result {
            self.last_error = Some(error.into());
        }
        Ok(())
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

    fn fetch(&self, mut input: Fetch) -> Result<Fetch, DriverError> {
        while let Some(range) = input.request() {
            input.accept(self.objects.range(input.key(), range)?)?;
        }
        Ok(input)
    }

    /// Leave a directory in the LRU when it fits. A miss never makes an unverified cache entry.
    fn load(&mut self, key: &str) -> Result<Option<Fetch>, DriverError> {
        if self.cache.has_directory(key) {
            return Ok(None);
        }
        let response = self.fetch(Fetch::tail(key)?)?;
        if self
            .cache
            .insert_tail(key, response.bytes(), response.total())?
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
        let before = self.engine.compact_before()?;
        let mut compactor = Compactor::new(tenant, config)?;
        for key in self.objects.list(&partition(tenant)?, None)? {
            // Recheck the live object before trusting it to retire sources, even after a failed earlier run.
            let tail = self.fetch(Fetch::tail(&key)?)?;
            compactor.add_tail(&key, tail.bytes(), tail.total(), before)?;
            if tail.total() == tail.bytes().len() as u64 {
                self.cache.insert_block(&key, tail.bytes())?;
            }
        }
        let mut written = 0;
        let mut job = Rewrite::new();
        loop {
            match job.next(&mut compactor, Some(now_ms))? {
                Action::Plan => continue,
                Action::Done => break,
                Action::Read => {
                    let (at, page) = compactor.wants().ok_or(StoreError::Invalid)?;
                    let key = compactor.key(at).ok_or(StoreError::Invalid)?;
                    let stored = if self.cache.has_block(key) {
                        self.cache.stored(key, page.at)?
                    } else {
                        if let Some(range) = job.request(&compactor)? {
                            let reply = self.objects.range(key, range)?;
                            job.accept(&mut compactor, reply)?;
                        }
                        job.stored(&compactor)?
                    };
                    compactor.read(&decode_page(page.codec, stored, page.raw_len)?)?;
                }
                Action::Compress => {
                    let page = compactor.page().ok_or(StoreError::Invalid)?;
                    compactor.supply(
                        self.encoder
                            .compress(page, ZSTD_LEVEL)
                            .map_err(|_| DriverError::Compression)?,
                    )?;
                }
                Action::Publish => {
                    publish(
                        &self.objects,
                        compactor.output_key().ok_or(StoreError::Invalid)?,
                        compactor.output_bytes().ok_or(StoreError::Invalid)?,
                    )?;
                    job.published(&mut compactor)?;
                    written += 1;
                }
            }
        }
        let stranded = compactor.stranded()?;
        let leased = self.engine.leased()?;
        for at in compactor.to_verify(now_ms, &leased)? {
            let key = compactor.key(at).ok_or(StoreError::Invalid)?;
            let reply = self.objects.range(key, compactor.verification(at)?)?;
            compactor.verified(at, reply)?;
        }
        let mut deleted = 0;
        let expiry = compactor.expired(now_ms, &leased, &self.engine)?;
        let written_slot = expiry.write().map(|(_, offset, _)| offset);
        if let Some((prefix, offset, bytes)) = expiry.write() {
            self.objects.record(prefix, offset, bytes)?;
        }
        let gone = expiry.recorded(&mut self.engine)?;
        self.objects
            .state()
            .check_expiry(&compactor, &gone, written_slot);
        for at in gone {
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
        let cache = BlockCache::new(cache_budget)?;
        let prefix = partition(Some(tenant))?;
        let deleted = self.objects.delete_prefix(&prefix)?;
        self.objects.state().expired.remove(&prefix);
        self.engine.clear_expired(&prefix)?;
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

    /// Finish sealing staged history. A closed flush remains readable on a write error.
    fn make_readable(&mut self, now_ms: u64) -> Result<(), DriverError> {
        if self.engine.is_halted() {
            return Err(StoreError::Ambiguous.into());
        }
        if self.engine.has_unread() {
            if let Err(error) = self.flush(now_ms) {
                if self.engine.has_unread() {
                    return Err(error);
                }
                self.last_error = Some(error);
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
                    Some(tail) => self.engine.add_block_tail(id, tail.bytes(), tail.total())?,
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
        let mut open: Option<Fetch> = None;
        while let Some(key) = self.engine.wants_page_of(id) {
            let page = self.engine.wants_page(id).ok_or(StoreError::Invalid)?;
            let stored = if let Some(bytes) = self.engine.pending_page(id)? {
                bytes
            } else if self.cache.has_block(key) {
                self.cache.stored(key, page.at)?
            } else {
                if !open.as_ref().is_some_and(|input| input.covers(key, page)) {
                    let whole = self.engine.wants_whole(id);
                    let input =
                        self.fetch(Fetch::pages(key, page, whole, self.engine.page_range(id))?)?;
                    if whole {
                        self.cache.insert_tail(key, input.bytes(), input.total())?;
                    }
                    open = Some(input);
                }
                open.as_ref().ok_or(StoreError::Invalid)?.stored(page)?
            };
            self.engine
                .supply_page(id, &decode_page(page.codec, stored, page.raw_len)?)?;
        }
        Ok(self.engine.take_history(id)?)
    }
}

/// Stores a block under its name. If something has the name, that has to be the very same block.
fn publish(objects: &World, key: &str, block: &[u8]) -> Result<(), DriverError> {
    if objects.put_if_absent(key, block)? || objects.get(key)? == block {
        Ok(())
    } else {
        Err(StoreError::Conflict.into())
    }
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
        Codec::Zstd => {
            metrics_block::decompress(stored, raw_len).map_err(|_| DriverError::Compression)
        }
    }
}
