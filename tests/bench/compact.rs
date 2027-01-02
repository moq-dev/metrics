//! Frozen compaction benchmark: 16 raw blocks, 10k series, mixed scopes and events,
//! measuring raw merge, 1m rollup, and metadata planning/expiry overhead.
//! `just bench-compact` runs it.

use metrics_block as blk;
use metrics_store as store;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[path = "../../rattle/metrics_block/ffi/zstd.rs"]
mod zstd;

struct TrackingAlloc;

static LIVE_BYTES: AtomicIsize = AtomicIsize::new(0);
static PEAK_BYTES: AtomicIsize = AtomicIsize::new(0);
const FLUSH_DELTA: isize = 64 * 1024;

thread_local! {
    static LOCAL_DELTA: Cell<isize> = const { Cell::new(0) };
}

#[inline]
fn flush_global(delta: isize) {
    if delta == 0 {
        return;
    }
    let now = LIVE_BYTES.fetch_add(delta, Ordering::Relaxed) + delta;
    if delta > 0 && now > PEAK_BYTES.load(Ordering::Relaxed) {
        PEAK_BYTES.fetch_max(now, Ordering::Relaxed);
    }
}

#[inline]
fn record_delta(delta: isize) {
    let flushed = LOCAL_DELTA.try_with(|cell| {
        let next = cell.get() + delta;
        if next >= FLUSH_DELTA || next <= -FLUSH_DELTA {
            cell.set(0);
            flush_global(next);
        } else {
            cell.set(next);
        }
    });
    if flushed.is_err() {
        flush_global(delta);
    }
}

impl TrackingAlloc {
    fn flush_thread() {
        let _ = LOCAL_DELTA.try_with(|cell| {
            let pending = cell.replace(0);
            flush_global(pending);
        });
    }

    fn reset_peak() -> usize {
        Self::flush_thread();
        let now = LIVE_BYTES.load(Ordering::Relaxed).max(0);
        PEAK_BYTES.store(now, Ordering::Relaxed);
        now as usize
    }

    fn peak_bytes() -> usize {
        Self::flush_thread();
        PEAK_BYTES.load(Ordering::Relaxed).max(0) as usize
    }
}

unsafe impl GlobalAlloc for TrackingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record_delta(layout.size() as isize);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record_delta(-(layout.size() as isize));
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let out = unsafe { System.realloc(ptr, layout, new_size) };
        if !out.is_null() {
            record_delta(new_size as isize - layout.size() as isize);
        }
        out
    }
}

#[global_allocator]
static ALLOC: TrackingAlloc = TrackingAlloc;

/// Aligned to an exact hour: 472_223 * 3_600_000.
const START: u64 = 1_700_002_800_000;
const MINUTE: u64 = 60_000;
const BLOCKS: usize = 16;
const SERIES: usize = 10_000;
const SAMPLES_PER_BLOCK: usize = 30;
const STEP_MS: u64 = 2_000;
const EVENTS_PER_BLOCK: usize = 1_000;
const PAGE_ITEMS: u32 = 8192;
const TRAILER_BYTES: usize = 40;
const LEVEL: i32 = 3;
const TENANT: &str = "t0";

/// Marsaglia's xorshift64*.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.next() % limit
    }

    fn around(&mut self, size: i64) -> i64 {
        self.below(2 * size as u64 + 1) as i64 - size
    }
}

fn read_vm_hwm_kib() -> Option<u64> {
    let text = fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb = rest.split_whitespace().next()?;
            return kb.parse::<u64>().ok();
        }
    }
    None
}

fn hex_hash(hash: blk::BlockHash) -> String {
    format!("{:032x}{:032x}", hash.high, hash.low)
}

fn make_histogram(rng: &mut Rng) -> blk::StoredHistogram {
    let mut runs = Vec::with_capacity(6);
    let mut total = 0u64;
    let mut offset = 0i32;
    for _ in 0..6 {
        offset += 1 + rng.below(3) as i32;
        let count = 1 + rng.below(25);
        total += count;
        runs.push(blk::BucketRun { offset, count });
    }
    let zero_count = rng.below(4);
    total += zero_count;
    let hist = blk::ExpHistogram::from_runs(
        blk::Scale::new(2).unwrap(),
        blk::BucketLimit::new(160).unwrap(),
        blk::NonNegativeFinite::new(0.0).unwrap(),
        zero_count,
        &runs,
        &[],
        total,
        blk::Finite::new(total as f64 * 1.25).unwrap(),
        None,
    )
    .unwrap();
    blk::StoredHistogram::of(&hist).unwrap()
}

fn build_raw_block(block_idx: usize) -> (String, Vec<u8>) {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ ((block_idx as u64 + 1) * 0xbf58_476d_1ce4_e5b9));
    let block_start = START + block_idx as u64 * MINUTE;
    let block_end = block_start + MINUTE;
    let ordinal = (block_idx + 1) as u64;
    let meta = blk::Meta {
        resolution: blk::Resolution::Raw,
        written: Some(blk::WriteSpan {
            first: ordinal,
            last: ordinal,
        }),
        codec: blk::Codec::Zstd,
        range: blk::TimeRange::closed(block_start, block_end).unwrap(),
        cursor_spans: vec![blk::CursorSpan {
            ring_epoch: 1,
            min_cursor: block_idx as u64 * 10_000 + 1,
            max_cursor: (block_idx as u64 + 1) * 10_000,
        }],
        import_batch_hashes: vec![],
        replaces: vec![],
    };
    let mut builder = blk::BlockBuilder::new(meta, PAGE_ITEMS);
    let regions = ["us-east", "us-west", "eu-west", "ap-south"];
    let envs = ["prod", "staging"];

    for s in 0..SERIES {
        let svc = s / 1000;
        let pod = (s / 100) % 10;
        let scope_text = format!("{TENANT}/svc-{svc:02}/pod-{pod:02}");
        let scope = Some(blk::Scope::parse(&scope_text).unwrap());
        let region = regions[s % regions.len()];
        let host = format!("host-{:03}", s / 20);
        let env = envs[s / 4 % envs.len()];
        let labels = vec![
            blk::Label {
                key: "env".into(),
                value: env.into(),
                is_folded: false,
            },
            blk::Label {
                key: "host".into(),
                value: host,
                is_folded: false,
            },
            blk::Label {
                key: "region".into(),
                value: region.into(),
                is_folded: false,
            },
        ];
        let timestamps: Vec<u64> = (0..SAMPLES_PER_BLOCK)
            .map(|i| block_start + i as u64 * STEP_MS + (s as u64 % 7))
            .collect();

        let (metric, kind, values) = match s % 20 {
            0..=5 => {
                let metric = format!("requests_total_{}", s % 6);
                let vals = (0..SAMPLES_PER_BLOCK)
                    .map(|_| (500 + rng.around(40)) as u64)
                    .collect();
                (
                    metric,
                    blk::SeriesKind::CounterInt,
                    blk::Values::Integers(vals),
                )
            }
            6..=8 => {
                let metric = format!("cpu_seconds_{}", s % 3);
                let vals: Vec<_> = (0..SAMPLES_PER_BLOCK)
                    .map(|_| {
                        blk::NonNegativeFinite::new((250 + rng.around(30)) as f64 / 1000.0).unwrap()
                    })
                    .collect();
                (
                    metric,
                    blk::SeriesKind::CounterFloat,
                    blk::Values::positives(vals).unwrap(),
                )
            }
            9..=12 => {
                let metric = format!("memory_bytes_{}", s % 4);
                let mut cur = 1_000_000i64 + (s as i64) * 4096;
                let vals = (0..SAMPLES_PER_BLOCK)
                    .map(|_| {
                        cur += rng.around(20) * 4096;
                        cur
                    })
                    .collect();
                (metric, blk::SeriesKind::GaugeInt, blk::Values::Signed(vals))
            }
            13..=16 => {
                let metric = format!("load_avg_{}", s % 4);
                let noisy = s % 2 == 0;
                let mut cur = 2.5 + (s % 10) as f64 * 0.25;
                let vals: Vec<_> = (0..SAMPLES_PER_BLOCK)
                    .map(|_| {
                        if noisy {
                            cur += rng.around(1 << 20) as f64 / (1u64 << 32) as f64 / 3.0;
                            blk::Finite::new(cur).unwrap()
                        } else {
                            let units = 250 + rng.around(30);
                            blk::Finite::new(units as f64 / 100.0).unwrap()
                        }
                    })
                    .collect();
                (
                    metric,
                    blk::SeriesKind::GaugeFloat,
                    blk::Values::reals(vals).unwrap(),
                )
            }
            _ => {
                let metric = format!("latency_hist_{}", s % 3);
                let vals = (0..SAMPLES_PER_BLOCK)
                    .map(|_| make_histogram(&mut rng))
                    .collect();
                (
                    metric,
                    blk::SeriesKind::Histogram,
                    blk::Values::Histograms(vals),
                )
            }
        };

        let starts = if kind.is_gauge() {
            vec![]
        } else {
            vec![Some(block_start); SAMPLES_PER_BLOCK]
        };
        let chunk =
            blk::Chunk::new(kind, timestamps, starts, vec![], values, vec![], None).unwrap();
        builder
            .push_series(blk::Series {
                scope,
                class: blk::OverflowClass::Exact,
                metric,
                labels,
                chunk,
            })
            .unwrap();
    }

    // Mixed scopes for events, including scopes lexicographically before (`a-audit`),
    // interleaved with (`svc-XX`), and after (`z-events`) the metric scopes.
    let event_scopes = [
        format!("{TENANT}/a-audit"),
        format!("{TENANT}/svc-02/pod-05"),
        format!("{TENANT}/svc-07/pod-01"),
        format!("{TENANT}/z-events/edge"),
    ];
    let event_kinds = ["deploy", "restart", "scale", "config_reload"];
    for e in 0..EVENTS_PER_BLOCK {
        let scope = blk::Scope::parse(&event_scopes[e % event_scopes.len()]).unwrap();
        let kind = event_kinds[e % event_kinds.len()].to_string();
        let ts_ms = block_start + (e as u64 * MINUTE) / EVENTS_PER_BLOCK as u64;
        let emitter = (e % 16) as u64 + 1;
        let run = 1u128;
        let seq = (block_idx * EVENTS_PER_BLOCK + e + 1) as u64;
        let labels = vec![
            blk::Label {
                key: "region".into(),
                value: regions[e % regions.len()].into(),
                is_folded: false,
            },
            blk::Label {
                key: "service".into(),
                value: format!("svc-{:02}", e % 10),
                is_folded: false,
            },
        ];
        let fields = vec![
            ("detail".into(), format!("evt-{block_idx}-{e}")),
            ("rev".into(), format!("r{}", e % 50)),
        ];
        builder
            .push_event(blk::Event {
                scope,
                kind,
                ts_ms,
                emitter,
                run,
                seq,
                labels,
                fields,
            })
            .unwrap();
    }

    let draft = builder.build().unwrap();
    let stored: Vec<Vec<u8>> = (0..)
        .map_while(|i| draft.page(i))
        .map(|p| zstd::compress(p, LEVEL).unwrap())
        .collect();
    let sealed = draft.seal_stored(stored).unwrap();
    let key = format!(
        "{TENANT}/raw/{block_start:019}-{block_end:019}-{}.blk",
        hex_hash(sealed.hash)
    );
    (key, sealed.bytes)
}

struct Metrics {
    name: &'static str,
    input_zstd_bytes: u64,
    input_raw_bytes: u64,
    output_bytes: u64,
    output_pages: usize,
    output_chunks: usize,
    output_events: usize,
    output_hash: String,
    plan: Duration,
    io_verify: Duration,
    decompress: Duration,
    merge: Duration,
    compress: Duration,
    publish: Duration,
    total: Duration,
    peak_heap_bytes: usize,
    vm_hwm_kib: u64,
}

fn raw_page_bytes(block: &[u8]) -> u64 {
    let index = blk::Index::open(block, block.len() as u64).unwrap();
    (0..index.page_count())
        .map(|i| index.page(i).unwrap().raw_len as u64)
        .sum()
}

fn read_range(bytes: &[u8], range: store::ByteRange) -> store::RangeResponse {
    let total_len = bytes.len() as u64;
    let (offset, len) = match range {
        store::ByteRange::Suffix(n) => {
            let take = n.min(total_len);
            (total_len - take, take)
        }
        store::ByteRange::Exact { offset, len } => (offset, len),
    };
    let start = offset as usize;
    let end = (offset + len) as usize;
    store::RangeResponse {
        bytes: bytes[start..end].to_vec(),
        total_len,
    }
}

enum WorkTask {
    Verify(store::VerifyTask),
    Series(store::SeriesTask),
    Decode {
        block: usize,
        page: usize,
        raw_len: u32,
        stored: Vec<u8>,
    },
    Seal(store::PendingPage),
}

enum WorkDone {
    Verify(store::VerifiedBlock),
    Series(store::SeriesDone),
    Decode {
        block: usize,
        page: usize,
        raw_len: usize,
        chunks: Vec<store::Chunk>,
    },
    Seal(store::SealedPage),
}

fn execute_task(task: WorkTask) -> WorkDone {
    match task {
        WorkTask::Verify(v) => WorkDone::Verify(v.verify().unwrap()),
        WorkTask::Series(s) => WorkDone::Series(s.run().unwrap()),
        WorkTask::Decode {
            block,
            page,
            raw_len,
            stored,
        } => {
            let raw = zstd::decompress(&stored, raw_len).unwrap();
            let chunks = store::parse_chunks(&raw).unwrap();
            WorkDone::Decode {
                block,
                page,
                raw_len: raw.len(),
                chunks,
            }
        }
        WorkTask::Seal(pending) => {
            let items = pending.items();
            let raw = pending.into_raw().unwrap();
            let raw_len = raw.len();
            let stored = zstd::compress(&raw, LEVEL).unwrap();
            let sealed = store::SealedPage::new(items, raw_len, stored).unwrap();
            WorkDone::Seal(sealed)
        }
    }
}

struct PoolState {
    pending: Vec<(usize, WorkTask)>,
    done: Vec<Option<WorkDone>>,
    remaining: usize,
    stopped: bool,
}

struct WorkerPool {
    shared: Arc<(Mutex<PoolState>, Condvar)>,
    handles: Vec<JoinHandle<()>>,
}

impl WorkerPool {
    fn new(threads: usize) -> Self {
        let shared = Arc::new((
            Mutex::new(PoolState {
                pending: Vec::new(),
                done: Vec::new(),
                remaining: 0,
                stopped: false,
            }),
            Condvar::new(),
        ));
        let mut handles = Vec::new();
        for _ in 1..threads {
            let shared = Arc::clone(&shared);
            handles.push(std::thread::spawn(move || {
                loop {
                    let item = {
                        let mut guard = shared.0.lock().unwrap();
                        loop {
                            if let Some(item) = guard.pending.pop() {
                                break Some(item);
                            }
                            if guard.stopped {
                                break None;
                            }
                            guard = shared.1.wait(guard).unwrap();
                        }
                    };
                    let Some((idx, task)) = item else { break };
                    let result = execute_task(task);
                    TrackingAlloc::flush_thread();
                    let mut guard = shared.0.lock().unwrap();
                    guard.done[idx] = Some(result);
                    guard.remaining -= 1;
                    if guard.remaining == 0 {
                        shared.1.notify_all();
                    }
                }
            }));
        }
        Self { shared, handles }
    }

    fn run_batch(&self, tasks: Vec<WorkTask>) -> Vec<WorkDone> {
        if self.handles.is_empty() || tasks.len() <= 1 {
            return tasks.into_iter().map(execute_task).collect();
        }
        let n = tasks.len();
        {
            let mut guard = self.shared.0.lock().unwrap();
            guard.done = (0..n).map(|_| None).collect();
            guard.pending = tasks.into_iter().enumerate().rev().collect();
            guard.remaining = n;
        }
        self.shared.1.notify_all();
        loop {
            let next = {
                let mut guard = self.shared.0.lock().unwrap();
                guard.pending.pop()
            };
            let Some((idx, task)) = next else { break };
            let result = execute_task(task);
            let mut guard = self.shared.0.lock().unwrap();
            guard.done[idx] = Some(result);
            guard.remaining -= 1;
        }
        let mut guard = self.shared.0.lock().unwrap();
        while guard.remaining > 0 {
            guard = self.shared.1.wait(guard).unwrap();
        }
        let mut out = Vec::with_capacity(n);
        for slot in guard.done.drain(..) {
            out.push(slot.unwrap());
        }
        out
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        {
            let mut guard = self.shared.0.lock().unwrap();
            guard.stopped = true;
        }
        self.shared.1.notify_all();
        for h in self.handles.drain(..) {
            h.join().unwrap();
        }
    }
}

fn run_one_step(
    name: &'static str,
    blocks: &BTreeMap<String, Vec<u8>>,
    now_ms: u64,
    expected_tier: &str,
    threads: usize,
) -> (Metrics, String, Vec<u8>) {
    let pool = WorkerPool::new(threads);
    let parallel = threads > 1;
    let config = store::CompactConfig::new();
    let mut compactor = store::Compactor::new(Some(TENANT), config).unwrap();
    if parallel {
        compactor.set_parallel(true);
    }
    let mut input_zstd_bytes = 0u64;
    let mut input_raw_bytes = 0u64;
    for (key, bytes) in blocks {
        if key.contains("/raw/") {
            input_zstd_bytes += bytes.len() as u64;
            input_raw_bytes += raw_page_bytes(bytes);
        }
        // Supply only the tail (like production object listing), not the whole body.
        let trailer = blk::Trailer::read(bytes).unwrap();
        let tail_len = trailer.footer_len as usize + TRAILER_BYTES;
        let tail = &bytes[bytes.len() - tail_len..];
        compactor
            .add_tail(key, tail, bytes.len() as u64, u64::MAX)
            .unwrap();
    }

    let base_heap = TrackingAlloc::reset_peak();
    let t_total = Instant::now();
    let mut job = store::Rewrite::new();
    let mut plan_dur = Duration::ZERO;
    let mut io_verify_dur = Duration::ZERO;
    let mut decompress_dur = Duration::ZERO;
    let mut merge_dur = Duration::ZERO;
    let mut compress_dur = Duration::ZERO;
    let mut publish_dur = Duration::ZERO;

    let out_key;
    let out_bytes;
    let mut planned = false;
    let mut verified_primaries = false;

    loop {
        let t0 = Instant::now();
        let action = job.next(&mut compactor, Some(now_ms)).unwrap();
        let dt = t0.elapsed();
        if !planned {
            plan_dur += dt;
            planned = true;
        } else if matches!(action, store::Action::Compress | store::Action::Publish) {
            merge_dur += dt;
        }

        match action {
            store::Action::Done => panic!("expected {expected_tier} job, got Done"),
            store::Action::Plan => {
                verified_primaries = false;
            }
            store::Action::Read => {
                if parallel && !verified_primaries {
                    verified_primaries = true;
                    let tv = Instant::now();
                    let mut tasks = Vec::new();
                    for i in 0..compactor.primary_count() {
                        let Some(at) = compactor.primary_at(i) else {
                            continue;
                        };
                        if job.has_primary(at) {
                            continue;
                        }
                        let key = compactor.key(at).unwrap();
                        let bytes = blocks[key].clone();
                        tasks.push(WorkTask::Verify(compactor.verify_task(at, bytes).unwrap()));
                    }
                    if !tasks.is_empty() {
                        for done in pool.run_batch(tasks) {
                            let WorkDone::Verify(verified) = done else {
                                unreachable!()
                            };
                            job.accept_verified(&mut compactor, verified).unwrap();
                        }
                    }
                    io_verify_dur += tv.elapsed();
                }

                if parallel {
                    let tm_s = Instant::now();
                    let series = compactor.take_series(16).unwrap();
                    if !series.is_empty() {
                        let tasks = series.into_iter().map(WorkTask::Series).collect();
                        for done in pool.run_batch(tasks) {
                            let WorkDone::Series(finished) = done else {
                                unreachable!()
                            };
                            compactor.supply_series(finished).unwrap();
                        }
                        merge_dur += tm_s.elapsed();
                        continue;
                    }
                    let td = Instant::now();
                    let wants = compactor.prefetch_wants(16).unwrap();
                    let mut tasks = Vec::new();
                    for (at, block, page) in wants {
                        if let Some(stored) = job.primary_stored(at, page).unwrap() {
                            tasks.push(WorkTask::Decode {
                                block,
                                page: page.at,
                                raw_len: page.raw_len,
                                stored: stored.to_vec(),
                            });
                        }
                    }
                    if !tasks.is_empty() {
                        let decoded = pool.run_batch(tasks);
                        decompress_dur += td.elapsed();
                        let tm = Instant::now();
                        for done in decoded {
                            let WorkDone::Decode {
                                block,
                                page,
                                raw_len,
                                chunks,
                            } = done
                            else {
                                unreachable!()
                            };
                            compactor
                                .supply_parsed(block, page, raw_len, chunks)
                                .unwrap();
                        }
                        merge_dur += tm.elapsed();
                        continue;
                    }
                }

                let tv = Instant::now();
                let (at, page) = compactor.wants().unwrap();
                let key = compactor.key(at).unwrap().to_string();
                if let Some(range) = job.request(&compactor).unwrap() {
                    let reply = read_range(&blocks[&key], range);
                    job.accept(&mut compactor, reply).unwrap();
                }
                let stored = job.stored(&compactor).unwrap();
                io_verify_dur += tv.elapsed();

                let td = Instant::now();
                let raw = zstd::decompress(stored, page.raw_len).unwrap();
                decompress_dur += td.elapsed();

                let tm = Instant::now();
                compactor.read(&raw).unwrap();
                merge_dur += tm.elapsed();
            }
            store::Action::Compress => {
                let tc = Instant::now();
                if parallel {
                    let pending = compactor.take_pending(32).unwrap();
                    if !pending.is_empty() {
                        let tasks = pending.into_iter().map(WorkTask::Seal).collect();
                        for done in pool.run_batch(tasks) {
                            let WorkDone::Seal(sealed) = done else {
                                unreachable!()
                            };
                            compactor.supply_sealed(sealed).unwrap();
                        }
                        compress_dur += tc.elapsed();
                        continue;
                    }
                }
                let raw = compactor.page().unwrap();
                let stored = zstd::compress(raw, LEVEL).unwrap();
                compactor.supply(stored).unwrap();
                compress_dur += tc.elapsed();
            }
            store::Action::Publish => {
                let tp = Instant::now();
                out_key = compactor.output_key().unwrap().to_string();
                out_bytes = compactor.output_bytes().unwrap().to_vec();
                job.published(&mut compactor).unwrap();
                publish_dur += tp.elapsed();
                break;
            }
        }
    }

    let total = t_total.elapsed();
    let peak_heap = TrackingAlloc::peak_bytes().saturating_sub(base_heap);
    let vm_hwm_kib = read_vm_hwm_kib().unwrap_or(0);

    assert!(
        out_key.contains(expected_tier),
        "expected {expected_tier} output, got {out_key}"
    );
    let verified_hash = blk::verify(&out_bytes).unwrap();
    let out_index = blk::Index::open(&out_bytes, out_bytes.len() as u64).unwrap();
    let output_events: usize = (0..out_index.event_page_count())
        .map(|i| out_index.page(i).unwrap().items as usize)
        .sum();

    (
        Metrics {
            name,
            input_zstd_bytes,
            input_raw_bytes,
            output_bytes: out_bytes.len() as u64,
            output_pages: out_index.page_count(),
            output_chunks: out_index.chunk_count(),
            output_events,
            output_hash: hex_hash(verified_hash),
            plan: plan_dur,
            io_verify: io_verify_dur,
            decompress: decompress_dur,
            merge: merge_dur,
            compress: compress_dur,
            publish: publish_dur,
            total,
            peak_heap_bytes: peak_heap,
            vm_hwm_kib,
        },
        out_key,
        out_bytes,
    )
}

fn run_metadata_bench(blocks: &BTreeMap<String, Vec<u8>>, now_ms: u64) {
    let config = store::CompactConfig::new();
    let mut compactor = store::Compactor::new(Some(TENANT), config).unwrap();
    for (key, bytes) in blocks {
        let trailer = blk::Trailer::read(bytes).unwrap();
        let tail_len = trailer.footer_len as usize + TRAILER_BYTES;
        let tail = &bytes[bytes.len() - tail_len..];
        compactor
            .add_tail(key, tail, bytes.len() as u64, u64::MAX)
            .unwrap();
    }
    let leased = store::ReaderLeases::new(64).unwrap().leased().unwrap();
    let iters = 50usize;
    let base_heap = TrackingAlloc::reset_peak();
    let t0 = Instant::now();
    let mut stranded_sum = 0usize;
    let mut verify_sum = 0usize;
    for _ in 0..iters {
        stranded_sum += compactor.stranded().unwrap();
        verify_sum += compactor.to_verify(now_ms, &leased).unwrap().len();
    }
    let elapsed = t0.elapsed();
    let peak_heap = TrackingAlloc::peak_bytes().saturating_sub(base_heap);
    let us_per_cycle = elapsed.as_secs_f64() * 1e6 / iters as f64;
    println!(
        "RESULT meta total_ms={:.3} us_per_cycle={:.1} peak_heap_mib={:.2} stranded={} verify={}",
        elapsed.as_secs_f64() * 1e3,
        us_per_cycle,
        peak_heap as f64 / (1024.0 * 1024.0),
        stranded_sum,
        verify_sum,
    );
}

fn print_metrics(m: &Metrics) {
    let secs = m.total.as_secs_f64();
    let raw_mbs = (m.input_raw_bytes as f64 / (1024.0 * 1024.0)) / secs;
    let zstd_mbs = (m.input_zstd_bytes as f64 / (1024.0 * 1024.0)) / secs;
    println!(
        "RESULT {} wall_ms={:.2} raw_mbs={:.2} zstd_mbs={:.2} peak_heap_mib={:.2} vm_hwm_mib={:.2} \
         plan_ms={:.2} verify_ms={:.2} decomp_ms={:.2} merge_ms={:.2} comp_ms={:.2} pub_ms={:.2} \
         in_raw_mib={:.2} in_zstd_mib={:.2} out_mib={:.2} pages={} chunks={} events={} hash={}",
        m.name,
        secs * 1e3,
        raw_mbs,
        zstd_mbs,
        m.peak_heap_bytes as f64 / (1024.0 * 1024.0),
        m.vm_hwm_kib as f64 / 1024.0,
        m.plan.as_secs_f64() * 1e3,
        m.io_verify.as_secs_f64() * 1e3,
        m.decompress.as_secs_f64() * 1e3,
        m.merge.as_secs_f64() * 1e3,
        m.compress.as_secs_f64() * 1e3,
        m.publish.as_secs_f64() * 1e3,
        m.input_raw_bytes as f64 / (1024.0 * 1024.0),
        m.input_zstd_bytes as f64 / (1024.0 * 1024.0),
        m.output_bytes as f64 / (1024.0 * 1024.0),
        m.output_pages,
        m.output_chunks,
        m.output_events,
        &m.output_hash[..16],
    );
}

fn ensure_fixtures(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let manifest_path = dir.join("manifest.txt");
    if manifest_path.exists() {
        let mut map = BTreeMap::new();
        for line in fs::read_to_string(&manifest_path).unwrap().lines() {
            if line.is_empty() {
                continue;
            }
            let (file, key) = line.split_once('\t').unwrap();
            let bytes = fs::read(dir.join(file)).unwrap();
            map.insert(key.to_string(), bytes);
        }
        return map;
    }

    fs::create_dir_all(dir).unwrap();
    let mut raw_blocks = BTreeMap::new();
    let mut manifest = String::new();
    for b in 0..BLOCKS {
        let (key, bytes) = build_raw_block(b);
        let file = format!("raw_{b:02}.blk");
        fs::write(dir.join(&file), &bytes).unwrap();
        manifest.push_str(&format!("{file}\t{key}\n"));
        raw_blocks.insert(key, bytes);
    }
    // Also produce the 1m rollup block so the `raw` merge workload can load it cleanly
    // in a fresh process without counting rollup's RSS or time.
    let now_ms = START + 20 * MINUTE;
    let (_m, rollup_key, rollup_bytes) =
        run_one_step("prep-rollup", &raw_blocks, now_ms, "/1m/", 1);
    let file = "rollup_1m.blk";
    fs::write(dir.join(file), &rollup_bytes).unwrap();
    manifest.push_str(&format!("{file}\t{rollup_key}\n"));
    raw_blocks.insert(rollup_key, rollup_bytes);
    fs::write(&manifest_path, manifest).unwrap();
    raw_blocks
}

fn load_fixtures(dir: &Path, include_rollup: bool) -> BTreeMap<String, Vec<u8>> {
    let manifest_path = dir.join("manifest.txt");
    let mut map = BTreeMap::new();
    for line in fs::read_to_string(&manifest_path).unwrap().lines() {
        if line.is_empty() {
            continue;
        }
        let (file, key) = line.split_once('\t').unwrap();
        if !include_rollup && !key.contains("/raw/") {
            continue;
        }
        let bytes = fs::read(dir.join(file)).unwrap();
        map.insert(key.to_string(), bytes);
    }
    map
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut dir = PathBuf::from(".tmp/bench-compact/fixtures");
    let mut run_mode: Option<String> = None;
    let mut threads: usize = 8;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                dir = PathBuf::from(&args[i]);
            }
            "--run" => {
                i += 1;
                run_mode = Some(args[i].clone());
            }
            "--threads" => {
                i += 1;
                threads = args[i].parse().expect("valid --threads");
            }
            other => panic!("unknown arg: {other}"),
        }
        i += 1;
    }

    let now_ms = START + 20 * MINUTE;

    if let Some(mode) = run_mode {
        match mode.as_str() {
            "rollup" => {
                let blocks = load_fixtures(&dir, false);
                let (m, _, _) = run_one_step("rollup-1m", &blocks, now_ms, "/1m/", threads);
                print_metrics(&m);
            }
            "raw" => {
                let blocks = load_fixtures(&dir, true);
                let (m, _, _) = run_one_step("raw-merge", &blocks, now_ms, "/raw/", threads);
                print_metrics(&m);
            }
            "meta" => {
                let blocks = load_fixtures(&dir, true);
                run_metadata_bench(&blocks, now_ms);
            }
            other => panic!("unknown --run mode: {other}"),
        }
        return;
    }

    ensure_fixtures(&dir);
    let exe = std::env::current_exe().unwrap();
    let threads_arg = threads.to_string();
    for mode in ["rollup", "raw", "meta"] {
        let status = Command::new(&exe)
            .args([
                "--dir",
                dir.to_str().unwrap(),
                "--run",
                mode,
                "--threads",
                &threads_arg,
            ])
            .status()
            .unwrap();
        assert!(status.success(), "sub-run {mode} failed");
    }
}
