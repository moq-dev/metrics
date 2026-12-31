use metrics_store_linux::LockedBlockCache;

#[test]
fn a_cache_that_threads_share_never_goes_over_its_budget() {
    const BUDGET: u64 = 1000;
    let cache = LockedBlockCache::new(BUDGET).unwrap();
    std::thread::scope(|scope| {
        for thread in 0..8u8 {
            let cache = &cache;
            scope.spawn(move || {
                for at in 0..500u32 {
                    let key = format!("tenant-{thread}/{}", at % 7);
                    assert!(cache.insert(&key, &[thread; 100], 20).unwrap());
                    assert!(cache.used_bytes() <= BUDGET);
                    // Another thread may have pushed it out, but nobody ever sees another's bytes.
                    if let Ok(bytes) = cache.get(&key) {
                        assert_eq!(bytes, [thread; 100]);
                    }
                }
            });
        }
    });
    // Eight entries of 120 bytes fit.
    assert_eq!(cache.used_bytes(), 960);
}

#[test]
fn a_budget_and_a_block_are_checked() {
    assert!(LockedBlockCache::new(0).is_err());
    let cache = LockedBlockCache::new(100).unwrap();
    assert!(!cache.insert("large", &[0; 90], 20).unwrap());
    assert!(cache.insert_block("damaged", b"no block").is_err());
    assert_eq!(cache.used_bytes(), 0);
    assert!(cache.get("large").is_err());
}
