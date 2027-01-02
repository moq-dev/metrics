//! Cold reads against blocks made independently by the block crate.
use super::*;
use metrics_block as b;

#[test]
fn suffix_clamps_but_exact_reads_never_return_short() {
    let key = "tenant/raw/test";
    let store = World::default();
    let mut mock = MockStore::new().unwrap();
    mock.put_if_absent(key, b"abcd").unwrap();
    store.put_if_absent(key, b"abcd").unwrap();
    for len in [0, 1, 4, 9, u64::MAX] {
        let reply = store.suffix(key, len).unwrap();
        assert_eq!(reply.total_len, 4);
        assert_eq!(reply.bytes, b"abcd"[4 - len.min(4) as usize..]);
        assert_eq!(mock.suffix(key, len).unwrap().bytes, reply.bytes);
    }
    for (offset, len) in [
        (1, 2),
        (0, 4),
        (4, 0),
        (5, 0),
        (3, 2),
        (4, 1),
        (1, u64::MAX),
    ] {
        let reply = store.range(key, ByteRange::Exact { offset, len });
        let other = mock.range(key, offset, len);
        if offset <= 4 && len <= 4 - offset {
            let reply = reply.unwrap();
            assert_eq!(reply.total_len, 4);
            assert_eq!(
                reply.bytes,
                b"abcd"[offset as usize..(offset + len) as usize]
            );
            assert_eq!(other.unwrap().bytes, reply.bytes);
        } else {
            assert!(
                matches!(reply, Err(ObjectStoreError::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof)
            );
            assert!(other.is_err());
        }
    }
    assert!(matches!(
        store.suffix("missing", 1),
        Err(ObjectStoreError::NotFound)
    ));
}

const SAMPLES: u64 = 128;
const END: u64 = NOW + SAMPLES;

fn raw(items: u32, series: usize, replaces: Vec<b::BlockHash>) -> (String, Vec<u8>) {
    input_block(items, 0, series, replaces)
}

fn input_block(
    items: u32,
    first: usize,
    series: usize,
    replaces: Vec<b::BlockHash>,
) -> (String, Vec<u8>) {
    series_block(items, first, series, replaces, None)
}

fn series_block(
    items: u32,
    first: usize,
    series: usize,
    replaces: Vec<b::BlockHash>,
    gauge_epoch: Option<u128>,
) -> (String, Vec<u8>) {
    let mut builder = b::BlockBuilder::new(
        b::Meta {
            resolution: b::Resolution::Raw,
            written: Some(b::WriteSpan {
                first: first as u64 + 1,
                last: first as u64 + 1,
            }),
            codec: b::Codec::Zstd,
            range: b::TimeRange::closed(NOW, END).unwrap(),
            cursor_spans: vec![b::CursorSpan {
                ring_epoch: gauge_epoch.unwrap_or(1),
                min_cursor: first as u64 + 1,
                max_cursor: (first + series) as u64,
            }],
            import_batch_hashes: vec![],
            replaces,
        },
        items,
    );
    let mut rng = fuzz::Rng::new(155);
    for id in first..first + series {
        let (kind, starts, values) = if gauge_epoch.is_some() {
            (
                b::SeriesKind::GaugeInt,
                vec![],
                b::Values::Signed((0..SAMPLES).map(|_| rng.below(1 << 24) as i64).collect()),
            )
        } else {
            (
                b::SeriesKind::CounterInt,
                vec![None; SAMPLES as usize],
                b::Values::Integers((0..SAMPLES).map(|_| rng.below(1 << 24)).collect()),
            )
        };
        builder
            .push_series(b::Series {
                scope: Some(b::Scope::parse("a").unwrap()),
                class: b::OverflowClass::Exact,
                metric: "hits".into(),
                labels: vec![
                    b::Label {
                        key: "id".into(),
                        value: format!("{id:05}"),
                        is_folded: false,
                    },
                    b::Label {
                        key: "shard".into(),
                        value: (id / 64).to_string(),
                        is_folded: false,
                    },
                ],
                chunk: b::Chunk::new(
                    kind,
                    (NOW..END).collect(),
                    starts,
                    vec![],
                    values,
                    vec![],
                    None,
                )
                .unwrap(),
            })
            .unwrap();
    }
    compressed_raw(builder)
}

fn compressed_raw(builder: b::BlockBuilder) -> (String, Vec<u8>) {
    let draft = builder.build().unwrap();
    let mut encoder = b::ZstdEncoder::new();
    let pages = (0..)
        .map_while(|at| draft.page(at))
        .map(|p| encoder.compress(p, 3).unwrap())
        .collect();
    named_raw(draft.seal_stored(pages).unwrap())
}

fn named_raw(block: b::Block) -> (String, Vec<u8>) {
    let key = format!(
        "a/raw/{NOW:019}-{END:019}-{:032x}{:032x}.blk",
        block.hash.high, block.hash.low
    );
    (key, block.bytes)
}

#[test]
fn an_empty_compressed_page_is_refused_before_issuing_a_range() {
    let mut builder = b::BlockBuilder::new(
        b::Meta {
            resolution: b::Resolution::Raw,
            written: Some(b::WriteSpan { first: 1, last: 1 }),
            codec: b::Codec::Zstd,
            range: b::TimeRange::closed(NOW, END).unwrap(),
            cursor_spans: vec![b::CursorSpan {
                ring_epoch: 1,
                min_cursor: 1,
                max_cursor: 1,
            }],
            import_batch_hashes: vec![],
            replaces: vec![],
        },
        1,
    );
    builder
        .push_event(b::Event {
            scope: b::Scope::parse("a").unwrap(),
            kind: "log".into(),
            ts_ms: NOW,
            emitter: 1,
            run: 1,
            seq: 1,
            labels: vec![],
            fields: vec![],
        })
        .unwrap();
    let block = builder.build().unwrap().seal_stored(vec![vec![]]).unwrap();
    assert_eq!(b::verify(&block.bytes).unwrap(), block.hash);
    let (key, bytes) = named_raw(block);
    let world = World::default();
    world.state().objects.insert(key.clone(), bytes.clone());
    let mut driver =
        StoreDriver::open_with_backend_seed(world.clone(), small(LOGGED), 1, END, 1, 2).unwrap();
    // One suffix is enough to reject it. Fail any subsequent request, including an
    // exact read of zero bytes, so a non-advancing implementation also fails promptly.
    world.state().reads_left = Some(1);
    let config = CompactConfig {
        max_bytes: 1,
        ..CompactConfig::new()
    };
    assert!(matches!(
        driver.compact(Some("a"), config, END + MINUTE),
        Err(DriverError::Store(StoreError::Corrupt))
    ));
    let state = world.state();
    assert_eq!(state.failures, 0);
    assert_eq!(state.reads, [(Some(ByteRange::Suffix(65536)), bytes.len())]);
    assert_eq!(state.objects, BTreeMap::from([(key, bytes)]));
}

fn scan(driver: &mut StoreDriver, filter: Option<(&str, &str)>) -> Result<RangeFrame, DriverError> {
    let predicates = filter
        .into_iter()
        .map(|(key, value)| LabelPredicate {
            key: key.into(),
            op: PredicateOp::Equal(value.into()),
        })
        .collect();
    driver.scan_raw_series(
        read_hits(None, predicates),
        TimeRange::closed(NOW, END).unwrap(),
        CompactConfig::new(),
        END,
    )
}

#[test]
fn cold_reads_charge_only_the_directory_and_coalesce_the_wanted_pages() {
    let world = World::default();
    let (key, bytes) = raw(1024, 256, vec![]);
    let index = b::Index::open(&bytes, bytes.len() as u64).unwrap();
    let first = index.extent(0).unwrap();
    let end = index.extent(8).unwrap().0;
    let total = bytes.len();
    let mut cache = BlockCache::new(total as u64).unwrap();
    assert!(
        cache
            .insert_tail(&key, &bytes[total - 65536..], total as u64)
            .unwrap()
    );
    assert!(cache.has_directory(&key));
    assert_eq!(cache.get(&key), Err(StoreError::NotFound));
    assert_eq!(cache.stored(&key, 0), Err(StoreError::NotFound));
    world.state().objects.insert(key.clone(), bytes);
    let mut driver = world.open(small(LOGGED), END).unwrap();
    assert_eq!(
        scan(&mut driver, Some(("id", "00000")))
            .unwrap()
            .series_count(),
        1
    );
    assert_eq!(
        driver.cache_used_bytes(),
        key.len() as u64 + index.decoded_heap_bytes()
    );
    assert_eq!(
        std::mem::take(&mut world.state().reads),
        vec![
            (Some(ByteRange::Suffix(65536)), 65536),
            (
                Some(ByteRange::Exact {
                    offset: first.0,
                    len: first.1 as u64
                }),
                first.1 as usize
            )
        ]
    );
    assert_eq!(
        scan(&mut driver, Some(("shard", "0")))
            .unwrap()
            .series_count(),
        64
    );
    assert_eq!(
        std::mem::take(&mut world.state().reads),
        vec![(
            Some(ByteRange::Exact {
                offset: first.0,
                len: end - first.0
            }),
            (end - first.0) as usize
        )]
    );
    assert_eq!(scan(&mut driver, None).unwrap().series_count(), 256);
    assert_eq!(
        std::mem::take(&mut world.state().reads),
        vec![(
            Some(ByteRange::Exact {
                offset: 0,
                len: total as u64
            }),
            total
        )]
    );
    assert_eq!(scan(&mut driver, None).unwrap().series_count(), 256);
    assert!(world.state().reads.is_empty());
}

#[test]
fn a_long_directory_is_bounded_and_any_failed_read_releases_the_lease() {
    let (key, bytes) = raw(64, 1024, vec![]);
    let world = World::default();
    let need = metrics_store::tail_bytes(&key, &bytes, bytes.len() as u64).unwrap();
    assert!(need > 65536);
    let footer = bytes.len() - need as usize;
    let tail = &bytes[footer..];
    for mode in [LOGGED, DOUBLED] {
        for fail in 0..3 {
            world.state().objects.insert(key.clone(), bytes.clone());
            let mut driver = world.open(small(mode), END).unwrap();
            world.state().reads_left = Some(fail);
            assert!(matches!(
                scan(&mut driver, Some(("id", "00000"))),
                Err(DriverError::Object(_))
            ));
            assert_eq!(
                (
                    driver.engine().lease_count(),
                    driver.engine().reader_count()
                ),
                (0, 0)
            );
            world.state().reads_left = None;
            assert_eq!(
                scan(&mut driver, Some(("id", "00000")))
                    .unwrap()
                    .series_count(),
                1
            );
        }
    }
    for at in [
        4,
        footer,
        bytes.len() - 41,
        bytes.len() - 36,
        bytes.len() - 1,
    ] {
        let mut bad = bytes.clone();
        bad[at] ^= 1;
        world.state().objects.insert(key.clone(), bad);
        let mut driver = world.open(small(LOGGED), END).unwrap();
        assert!(
            scan(&mut driver, Some(("id", "00000"))).is_err(),
            "byte {at}"
        );
        assert_eq!(
            (
                driver.engine().lease_count(),
                driver.engine().reader_count()
            ),
            (0, 0)
        );
    }
    let mut compactor = Compactor::new(Some("a"), CompactConfig::new()).unwrap();
    assert!(
        compactor
            .add_tail(&key, tail, bytes.len() as u64 + 1, u64::MAX)
            .is_err()
    );
    let wrong = format!("{}{}.blk", &key[..key.len() - 68], "0".repeat(64));
    assert!(
        compactor
            .add_tail(&wrong, tail, bytes.len() as u64, u64::MAX)
            .is_err()
    );
    assert_eq!(compactor.len(), 0);
    let mut bad = bytes.clone();
    let len = bad.len();
    bad[len - 40..len - 36].copy_from_slice(&u32::MAX.to_le_bytes());
    world.state().objects.insert(key.clone(), bad);
    world.state().reads.clear();
    let mut driver = world.open(small(LOGGED), END).unwrap();
    assert!(matches!(
        scan(&mut driver, None),
        Err(DriverError::Store(StoreError::Limit))
    ));
    assert_eq!(world.state().reads.len(), 1);
    assert!(matches!(
        driver.compact(Some("a"), CompactConfig::new(), END),
        Err(DriverError::Store(StoreError::Limit))
    ));
    assert_eq!(world.state().reads.len(), 2);
}

#[test]
fn a_crashed_merge_with_a_corrupt_page_cannot_retire_its_sources() {
    let (source, original) = raw(512, 256, vec![]);
    let (replacement, mut merged) = raw(1024, 256, vec![b::verify(&original).unwrap()]);
    let len = merged.len() as u64;
    let tail = &merged[merged.len() - 65536..];
    let config = CompactConfig::new();
    let mut compactor = Compactor::new(Some("a"), config).unwrap();
    compactor.add(&source, &original, u64::MAX).unwrap();
    compactor
        .add_tail(&replacement, tail, len, u64::MAX)
        .unwrap();
    let mut engine = Engine::new(small(LOGGED), 1, 2, END).unwrap();
    let leased = engine.leased().unwrap();
    assert_eq!(compactor.to_verify(END, &leased).unwrap(), [1]);
    assert!(compactor.expired(END, &leased, &engine).is_err());
    merged[4] ^= 1;
    assert!(compactor.verify_block(1, &merged).is_err());
    assert!(compactor.expired(END, &leased, &engine).is_err());
    let world = World::default();
    world.state().objects = BTreeMap::from([
        (source.clone(), original.clone()),
        (replacement.clone(), merged.clone()),
    ]);
    for mode in [LOGGED, DOUBLED] {
        let mut driver = world.open(small(mode), END).unwrap();
        assert!(matches!(
            driver.compact(Some("a"), config, END),
            Err(DriverError::Store(StoreError::Corrupt))
        ));
        assert_eq!(world.state().objects[&source], original);
        assert!(world.state().deleted.is_empty());
    }
    merged[4] ^= 1;
    compactor.verify_block(1, &merged).unwrap();
    let expiry = compactor.expired(END, &leased, &engine).unwrap();
    assert!(expiry.write().is_none(), "a merge lost no sources");
    assert_eq!(expiry.recorded(&mut engine).unwrap(), vec![0]);
    world.state().objects.insert(replacement, merged);
    assert_eq!(
        world
            .open(small(LOGGED), END)
            .unwrap()
            .compact(Some("a"), config, END)
            .unwrap()
            .deleted,
        1
    );
    assert!(!world.state().objects.contains_key(&source));
}

/// Compare equal work at the storage boundary, excluding query evaluation and network latency.
/// Run with an optimized metrics_block and metrics_store build. Each timed read starts cold.
#[test]
#[ignore = "local measurement, see the store README"]
fn measure_cold_reads() {
    use std::time::Instant;
    for items in [64, 1024, 4096, 8192, 16384] {
        let world = World::default();
        for first in (0..1024).step_by(128) {
            let (key, block) = input_block(items, first, 128, vec![]);
            world.state().objects.insert(key, block);
        }
        let mut driver = world.open(small(LOGGED), END).unwrap();
        driver
            .compact(
                Some("a"),
                CompactConfig {
                    page_items: items,
                    ..CompactConfig::new()
                },
                END + MINUTE,
            )
            .unwrap();
        let (key, block) = world
            .state()
            .objects
            .iter()
            .find(|(name, _)| name.starts_with("a/raw/"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .unwrap();
        let index = b::Index::open(&block, block.len() as u64).unwrap();
        assert!(index.replaced(7).is_some());
        let pages = index.page_count();
        let footer = b::Trailer::read(&block).unwrap().footer_len;
        eprintln!(
            "items={items} pages={pages} block={} footer={footer} digests={}",
            block.len(),
            pages * 32
        );
        for (probe, selected) in [
            (0, 0),
            (4096, 1),
            (16384, 1),
            (65536, 1),
            (65536, (pages / 4).max(1)),
        ] {
            let mut timings = vec![];
            for _ in 0..11 {
                world.state().reads.clear();
                let start = Instant::now();
                if probe == 0 {
                    let bytes = world.get(&key).unwrap();
                    b::verify(&bytes).unwrap();
                } else {
                    let mut response = world.suffix(&key, probe).unwrap();
                    let total = response.total_len;
                    let need = tail_bytes(&key, &response.bytes, total).unwrap();
                    if need > probe {
                        let mut first = world
                            .range(
                                &key,
                                ByteRange::Exact {
                                    offset: total - need,
                                    len: need - probe,
                                },
                            )
                            .unwrap()
                            .bytes;
                        first.extend_from_slice(&response.bytes);
                        response.bytes = first;
                    }
                    let index = b::Index::open(&response.bytes, total).unwrap();
                    let offset = index.extent(0).unwrap().0;
                    let len = index.extent(selected).unwrap().0 - offset;
                    let bytes = world
                        .range(&key, ByteRange::Exact { offset, len })
                        .unwrap()
                        .bytes;
                    for at in 0..selected {
                        let (start, len) = index.extent(at).unwrap();
                        let begin = (start - offset) as usize;
                        assert!(
                            index
                                .page(at)
                                .unwrap()
                                .holds(&bytes[begin..begin + len as usize])
                                .unwrap()
                        );
                    }
                }
                timings.push(start.elapsed().as_micros());
            }
            timings.sort();
            let state = world.state();
            eprintln!(
                "probe={probe} selected={selected} requests={} bytes={} us={}/{}/{}",
                state.reads.len(),
                state.reads.iter().map(|r| r.1).sum::<usize>(),
                timings[0],
                timings[5],
                timings[10]
            );
        }
    }
}

#[test]
fn a_flush_splits_at_an_envelope_boundary_before_the_footer_can_overflow() {
    // Each of 1,024 independent streams can carry these verified labels into a directory.
    // Their possible full postings charge fits once, twice requires a seal before further writes.
    let keys: Vec<_> = (0..64).map(|at| format!("key{at:02}")).collect();
    let value = "x".repeat(256);
    let pairs: Vec<_> = keys
        .iter()
        .map(|key| (key.as_str(), value.as_str()))
        .collect();
    let source = source(1, None, PrincipalRole::System, &pairs);
    let make = |id| {
        let mut batch = Frame::new(1, id);
        for i in 0..1024 {
            batch = batch.delta(NOW, "a", &format!("m{i}"), 1);
        }
        batch.encode()
    };
    let frames = [make(1), make(2)];
    let world = World::default();
    let mut config = small(LOGGED);
    config.max_ring_bytes = 128 << 20;
    config.max_points_per_series = 4096;
    // Cancelling the host write must return the entire footer reservation.
    let mut engine = Engine::new(config, 1, 2, NOW).unwrap();
    let mut envelope = Envelope::new(&source).unwrap();
    envelope.push_frame(&frames[0]).unwrap();
    engine.prepare(NOW, &envelope).unwrap();
    engine.abort_append();
    engine.apply(NOW, &envelope).unwrap();
    assert!(!engine.needs_flush(NOW));
    let mut driver = world.open(config, NOW).unwrap();
    assert_eq!(
        driver.append_all(NOW, &source, &[&frames[0], &frames[1]], None),
        AppendOutcome::Refused(StoreError::Limit)
    );
    assert_eq!(driver.engine().logged(), 0);
    commit(&mut driver, NOW, &source, &frames[0]);
    assert!(!driver.engine().needs_flush(NOW));
    commit(&mut driver, NOW, &source, &frames[1]);
    assert!(driver.engine().needs_flush(NOW));
    commit(
        &mut driver,
        NOW,
        &system(2),
        &Frame::new(2, 1).delta(NOW, "b", "hits", 2).encode(),
    );
    assert!(driver.engine().flushed() > 0);
    driver.flush(NOW).unwrap();
    for (key, block) in &world.state().objects {
        assert!(tail_bytes(key, block, block.len() as u64).unwrap() <= (64 << 20) + 40);
        check_block(key, block).unwrap();
    }
}

#[test]
fn refused_tail_admission_preserves_the_cache_and_compactor() {
    let (key, block) = raw(128, 1, vec![]);
    let total = block.len() as u64;
    let need = tail_bytes(&key, &block, total).unwrap() as usize;
    let tail = &block[block.len() - need..];
    let charge = b::Index::open(tail, total).unwrap().decoded_heap_bytes() + key.len() as u64;
    alloc::sweep(
        "tail cache",
        || {
            let mut cache = BlockCache::new(charge).unwrap();
            cache.insert("old", b"kept", 0).unwrap();
            cache
        },
        || (),
        |cache, ()| cache.insert_tail(&key, tail, total),
        |error| *error == StoreError::Allocation,
        |cache, result| {
            (
                result,
                cache.used_bytes(),
                cache.get("old"),
                cache.has_directory(&key),
            )
        },
    );
    alloc::sweep(
        "compaction tail",
        || Compactor::new(Some("a"), CompactConfig::new()).unwrap(),
        || (),
        |compactor, ()| compactor.add_tail(&key, tail, total, u64::MAX),
        |error| *error == StoreError::Allocation,
        |compactor, _| compactor.len(),
    );
}

#[test]
fn an_oversized_rollup_does_not_block_other_work_or_retention() {
    // A single input may exceed a job's byte budget. Its rollup directory must still fit.
    let world = World::default();
    let (large, block) = raw(1024, 128, vec![]);
    let (small_key, small_block) = input_block(1024, 128, 1, vec![]);
    let (old, old_block) = input_block(1024, 129, 1, vec![]);
    let replacement = input_block(1024, 129, 1, vec![b::verify(&old_block).unwrap()]);
    world.state().objects = BTreeMap::from([
        (large.clone(), block),
        (small_key.clone(), small_block),
        (old.clone(), old_block),
        replacement,
    ]);
    let mut driver = world.open(small(LOGGED), END).unwrap();
    let config = CompactConfig {
        max_bytes: 4096,
        ..CompactConfig::new()
    };
    let result = driver.compact(Some("a"), config, END + MINUTE).unwrap();
    assert!(result.written > 0);
    let state = world.state();
    assert!(state.objects.contains_key(&large));
    assert!(state.objects.contains_key(&small_key));
    assert!(state.deleted.contains_key(&old));
    for (key, bytes) in &state.objects {
        if key.starts_with("a/1m/") {
            assert!(b::Trailer::read(bytes).unwrap().footer_len <= 1024);
            let index = b::Index::open(bytes, bytes.len() as u64).unwrap();
            assert!(index.decoded_heap_bytes() <= config.max_bytes);
            assert!(index.cursor_span(0).unwrap().min_cursor > 128);
        }
    }
}

#[test]
fn an_encoded_rollup_that_fits_can_still_exceed_the_decoded_budget() {
    let (key, bytes) = raw(1024, 128, vec![]);
    let compact = |config| {
        let world = World::default();
        world.state().objects.insert(key.clone(), bytes.clone());
        let mut driver = world.open(small(LOGGED), END).unwrap();
        driver.compact(Some("a"), config, END + MINUTE).unwrap();
        world
    };
    let world = compact(CompactConfig::new());
    let state = world.state();
    let (_, rollup) = state
        .objects
        .iter()
        .find(|(key, _)| key.starts_with("a/1m/"))
        .unwrap();
    let index = b::Index::open(rollup, rollup.len() as u64).unwrap();
    let budget = index.decoded_heap_bytes() - 1;
    assert!(
        u64::from(b::Trailer::read(rollup).unwrap().footer_len) + 3 * (index.page_count() as u64)
            < budget
    );
    let limited = compact(CompactConfig {
        max_bytes: budget,
        ..CompactConfig::new()
    });
    assert_eq!(limited.state().objects, BTreeMap::from([(key, bytes)]));
}

#[test]
fn a_late_gauge_reads_only_the_matching_page_of_an_already_rolled_input() {
    let world = World::default();
    let (key, bytes) = series_block(1024, 0, 256, vec![], Some(1));
    let total = bytes.len() as u64;
    let (offset, len) = b::Index::open(&bytes, total).unwrap().extent(0).unwrap();
    assert!(total > 65536);
    world.state().objects.insert(key, bytes);
    let config = CompactConfig::new();
    let now = END + MINUTE;
    world
        .open(small(LOGGED), now)
        .unwrap()
        .compact(Some("a"), config, now)
        .unwrap();
    let (key, late) = series_block(1024, 0, 1, vec![], Some(2));
    world.state().objects.insert(key, late);
    world.state().reads.clear();
    world
        .open(small(LOGGED), now)
        .unwrap()
        .compact(Some("a"), config, now)
        .unwrap();
    let state = world.state();
    assert!(
        state.reads.contains(&(
            Some(ByteRange::Exact {
                offset,
                len: u64::from(len)
            }),
            len as usize
        )),
        "{:?}",
        state.reads
    );
    assert!(state.reads.iter().all(|(_, bytes)| (*bytes as u64) < total));
}

#[test]
fn a_late_event_reads_the_overlapping_event_pages_in_one_range() {
    let events = |epoch, count| {
        let mut builder = b::BlockBuilder::new(
            b::Meta {
                resolution: b::Resolution::Raw,
                written: Some(b::WriteSpan {
                    first: epoch as u64,
                    last: epoch as u64,
                }),
                codec: b::Codec::Zstd,
                range: b::TimeRange::closed(NOW, END).unwrap(),
                cursor_spans: vec![b::CursorSpan {
                    ring_epoch: epoch,
                    min_cursor: 1,
                    max_cursor: count,
                }],
                import_batch_hashes: vec![],
                replaces: vec![],
            },
            64,
        );
        let mut rng = fuzz::Rng::new(345);
        for seq in 1..=count {
            let text = (0..160)
                .map(|_| char::from(b'a' + rng.below(26) as u8))
                .collect();
            builder
                .push_event(b::Event {
                    scope: b::Scope::parse("a").unwrap(),
                    kind: "log".into(),
                    ts_ms: NOW,
                    emitter: 1,
                    run: epoch,
                    seq,
                    labels: vec![],
                    fields: vec![("message".into(), text)],
                })
                .unwrap();
        }
        compressed_raw(builder)
    };
    let world = World::default();
    let (key, bytes) = events(1, 1024);
    let total = bytes.len() as u64;
    assert!(total > 65536);
    let index = b::Index::open(&bytes, total).unwrap();
    assert_eq!(index.event_page_count(), 16);
    let (offset, _) = index.extent(0).unwrap();
    let (last, size) = index.extent(15).unwrap();
    let len = last + u64::from(size) - offset;
    world.state().objects.insert(key, bytes);
    let now = END + MINUTE;
    let mut driver = world.open(small(LOGGED), now).unwrap();
    driver
        .compact(Some("a"), CompactConfig::new(), now)
        .unwrap();
    let (key, late) = events(2, 1);
    world.state().objects.insert(key, late);
    world.state().reads.clear();
    driver
        .compact(Some("a"), CompactConfig::new(), now)
        .unwrap();
    let state = world.state();
    let ranges: Vec<_> = state
        .reads
        .iter()
        .filter_map(|(range, _)| match range {
            Some(ByteRange::Exact { offset, len }) => Some((*offset, *len)),
            _ => None,
        })
        .collect();
    assert_eq!(ranges, [(offset, len)]);
}

#[test]
fn settled_replacements_need_only_a_suffix_even_during_unrelated_deletion() {
    let world = World::default();
    let config = CompactConfig::new();
    let absent = b::BlockHash { high: 7, low: 8 };
    let (key, mut settled) = input_block(1024, 256, 256, vec![absent]);
    // The directory is intact. This body must never authorize any deletion.
    assert!(settled.len() > 65536);
    settled[4] ^= 1;
    world.state().objects.insert(key.clone(), settled);
    let mut driver = world.open(small(LOGGED), END).unwrap();
    world.state().reads.clear();
    let result = driver.compact(Some("a"), config, END).unwrap();
    assert_eq!((result.written, result.deleted), (0, 0));
    assert_eq!(
        world.state().reads,
        [(Some(ByteRange::Suffix(65536)), 65536)]
    );

    let (source, original) = raw(512, 256, vec![]);
    let (replacement, merged) = raw(1024, 256, vec![b::verify(&original).unwrap()]);
    let len = merged.len();
    world.state().objects.insert(source.clone(), original);
    world.state().objects.insert(replacement, merged);
    world.state().reads.clear();
    let result = driver.compact(Some("a"), config, END).unwrap();
    assert_eq!((result.written, result.deleted), (0, 1));
    let state = world.state();
    assert!(state.objects.contains_key(&key));
    assert!(state.deleted.contains_key(&source));
    assert_eq!(state.reads.len(), 4);
    assert_eq!(
        state.reads[3],
        (
            Some(ByteRange::Exact {
                offset: 0,
                len: len as u64
            }),
            len
        )
    );
}

#[test]
fn raw_expiry_checks_its_cover_and_one_newer_block() {
    let world = World::default();
    let (key, bytes) = raw(1024, 128, vec![]);
    world.state().objects.insert(key.clone(), bytes.clone());
    let now = END + MINUTE;
    let mut driver = world.open(small(LOGGED), now).unwrap();
    driver
        .compact(Some("a"), CompactConfig::new(), now)
        .unwrap();
    commit(
        &mut driver,
        now,
        &system(1),
        &Frame::new(1, 1).gauge(now, "a", "depth", 1).encode(),
    );
    driver.flush(now).unwrap();
    let state = world.state();
    let minute = state
        .objects
        .iter()
        .find(|(name, _)| name.starts_with("a/1m/"))
        .unwrap();
    let recent = state
        .objects
        .iter()
        .find(|(name, _)| name.starts_with("a/raw/") && **name != key)
        .unwrap();
    let leased = driver.engine().leased().unwrap();
    let mut compactor = Compactor::new(
        Some("a"),
        CompactConfig {
            hot_ms: 0,
            raw_ms: 0,
            ..CompactConfig::new()
        },
    )
    .unwrap();
    compactor.add(&key, &bytes, u64::MAX).unwrap();
    for (name, block) in [minute, recent] {
        compactor
            .add_tail(name, &block[4..], block.len() as u64, u64::MAX)
            .unwrap();
    }
    let mut engine = Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
    assert!(compactor.to_verify(NOW, &leased).unwrap().is_empty());
    assert!(
        compactor
            .expired(NOW, &leased, &engine)
            .unwrap()
            .recorded(&mut engine)
            .unwrap()
            .is_empty()
    );
    assert_eq!(compactor.to_verify(now, &leased).unwrap(), [1, 2]);
    assert!(compactor.expired(now, &leased, &engine).is_err());
    compactor.verify_block(2, recent.1).unwrap();
    assert_eq!(compactor.to_verify(now, &leased).unwrap(), [1]);
    let mut damaged = minute.1.clone();
    damaged[4] ^= 1;
    assert!(compactor.verify_block(1, &damaged).is_err());
    assert!(compactor.expired(now, &leased, &engine).is_err());
    compactor.verify_block(1, minute.1).unwrap();
    assert!(compactor.to_verify(now, &leased).unwrap().is_empty());
    let fresh = || Engine::new(small(LOGGED), 1, 2, NOW).unwrap();
    let prepare = |engine: &Engine| compactor.expired(now, &leased, engine);
    let pending = |engine: &Engine| prepare(engine).unwrap().write().is_some();
    let oom = |error: &StoreError| *error == StoreError::Allocation;
    alloc::sweep(
        "prepare expiry",
        fresh,
        || (),
        |engine, ()| prepare(engine),
        oom,
        |engine, result| {
            (
                pending(engine),
                result.map(|expiry| expiry.write().unwrap().2.to_vec()),
            )
        },
    );
    alloc::sweep(
        "install expiry",
        fresh,
        || prepare(&engine).unwrap(),
        |engine, expiry| expiry.recorded(engine),
        oom,
        |engine, result| (pending(engine), result),
    );

    let expiry = prepare(&engine).unwrap();
    let (prefix, offset, slot) = expiry.write().unwrap();
    let mut file = Expired::initial().unwrap();
    file[offset..offset + slot.len()].copy_from_slice(slot);
    // Even with a valid older slot, a failed allocation must not lose the new span.
    alloc::sweep_opaque(
        "load expiry",
        fresh,
        |engine| engine.load_expired(prefix, &file),
        oom,
        |engine| pending(&engine),
    );
    for at in (0..file.len()).step_by(127) {
        file[at] ^= 1;
        let mut loaded = fresh();
        loaded.load_expired(prefix, &file).unwrap();
        assert_eq!(
            pending(&loaded),
            (offset..offset + slot.len()).contains(&at)
        );
        file[at] ^= 1;
    }
    assert_eq!(expiry.recorded(&mut engine).unwrap(), [0]);
    assert!(!pending(&engine));
}

#[test]
fn stranded_sources_are_lost_only_for_their_own_tenant() {
    let world = World::default();
    let config = CompactConfig {
        raw_ms: HOUR,
        ..CompactConfig::new()
    };
    let (key, first) = input_block(64, 0, 1, vec![]);
    world.put_if_absent(&key, &first).unwrap();
    let mut driver = world.open(small(LOGGED), NOW).unwrap();
    driver.compact(Some("a"), config, NOW + HOUR).unwrap();
    // The rollups cover cursor 1. A repeated flush with cursor 2 as well
    // cannot be added to them without double-counting cursor 1.
    let (key, repeated) = input_block(64, 0, 2, vec![]);
    world.put_if_absent(&key, &repeated).unwrap();
    let high = NOW + 2 * HOUR;
    driver.advance_clock(high);
    commit(
        &mut driver,
        high,
        &system(1),
        &Frame::new(2, 1)
            .delta(high, "a", "hits", 2)
            .delta(NOW, "b", "hits", 3)
            .encode(),
    );
    driver.flush(high).unwrap();
    assert!(driver.compact(Some("a"), config, high).unwrap().stranded > 0);
    assert!(!world.state().objects.contains_key(&key));
    drop(driver);
    let mut driver = world.open(small(LOGGED), high).unwrap();
    for width in [MINUTE, HOUR] {
        let start = NOW - NOW % width;
        let range = TimeRange::closed(start, start + width).unwrap();
        let scan = |name| {
            RawScan::new(
                ReadGrant::new(Grant::root(), PrincipalRole::System).unwrap(),
                Some(ScopeSelector::new(ScopeKind::Recursive, name).unwrap()),
                Some("hits".to_owned()),
                Vec::new(),
                width,
                width,
                RawOperator::Increase,
            )
            .unwrap()
        };
        assert!(matches!(
            driver.scan_raw_series(scan("a"), range, config, high),
            Err(DriverError::Query(QueryError::ResolutionUnavailable))
        ));
        let frame = driver
            .scan_raw_series(scan("b"), range, config, high)
            .unwrap();
        assert_eq!((frame.series_count(), frame.quality_count()), (1, 0));
    }
}
