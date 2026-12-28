use metrics_sketch::{ExpHistogram, FiniteF64, bucket_index};

fn finite(value: f64) -> FiniteF64 {
    FiniteF64::new(value).expect("the test input is finite")
}

fn make_histogram(scale: i8, max_buckets: u16) -> ExpHistogram {
    ExpHistogram::new(scale, max_buckets).expect("bounded test histogram allocation")
}

fn reference_index(value: f64, scale: i8) -> i32 {
    let scale = scale.clamp(-4, 20);
    let factor = 2f64.powi(i32::from(scale.max(0)));
    if scale >= 0 {
        (value.log2() * factor).ceil() as i32 - 1
    } else {
        (value.log2() / 2f64.powi(i32::from(-scale))).ceil() as i32 - 1
    }
}

#[test]
fn accepts_only_finite_observations() {
    assert!(FiniteF64::new(f64::NAN).is_none());
    assert!(FiniteF64::new(f64::INFINITY).is_none());
    assert!(FiniteF64::new(f64::NEG_INFINITY).is_none());
}

#[test]
fn matches_exponential_bucket_index_reference() {
    let values = [0.05, 0.1, 0.25, 0.5, 1.0, 1.1, 1.3, 1.5, 2.0, 5.0];
    for scale in [-5, -4, -2, 0, 4, 8, 21] {
        for value in values {
            let got = bucket_index(finite(value), scale);
            let expected = reference_index(value, scale);
            assert!(
                got == expected,
                "value={value} scale={scale} got={got} expected={expected}"
            );
        }
    }
}

#[test]
fn downscale_preserves_count_with_odd_offsets_and_rejects_unrepresentable_spans() {
    let mut histogram = make_histogram(0, 2);
    assert!(histogram.observe(finite(4.0), 1));
    assert!(histogram.observe(finite(8.0), 1));
    assert!(histogram.observe(finite(1.5), 1));
    assert_eq!(histogram.count(), 3);
    assert_eq!(histogram.positive_count(), 3);
    assert!(histogram.quantile(finite(1.0)).is_some());

    let mut minimum = make_histogram(-4, 2);
    assert!(minimum.observe(finite(0.5), 1));
    assert!(!minimum.observe(finite(1e9), 1));
    assert_eq!(minimum.count(), 1);

    let mut mixed = make_histogram(0, 2);
    assert!(mixed.observe(finite(-0.001), 1));
    assert!(mixed.observe(finite(0.5), 1));
    let scale_before = mixed.scale();
    assert!(!mixed.observe(finite(1e9), 1));
    assert_eq!(mixed.scale(), scale_before);
    assert_eq!(mixed.count(), 2);
    assert!(mixed.quantile(finite(0.0)).expect("negative minimum").get() < -0.0005);
}

#[test]
fn merge_aligns_scales_before_consuming_incoming_buckets() {
    let mut left = make_histogram(4, 160);
    assert!(left.observe(finite(0.05), 1));
    assert!(left.observe(finite(5.0), 1));
    let mut right = make_histogram(4, 160);
    assert!(right.observe(finite(100.0), 1));
    assert!(right.observe(finite(1000.0), 1));
    assert!(left.merge(&right));
    let maximum = left.quantile(finite(1.0)).expect("merged maximum").get();
    assert!(
        maximum > 900.0 && maximum < 1100.0,
        "merged maximum {maximum}"
    );
}

#[test]
fn lag_edges_keep_counts_and_bound_memory() {
    let mut histogram = make_histogram(8, 160);
    for step in 0..4000u64 {
        let value = 0.05 + (step % 1000) as f64 * 0.00495;
        assert!(histogram.observe(finite(value), 1));
        assert_eq!(
            histogram.count(),
            histogram.positive_count() + histogram.negative_count() + histogram.zero_count()
        );
        assert!(histogram.positive_len() <= 160);
        assert!(histogram.negative_len() <= 160);
    }
}

fn exact_quantile(mut values: Vec<f64>, q: f64) -> f64 {
    values.sort_by(|one, two| one.partial_cmp(two).unwrap());
    values[((values.len() - 1) as f64 * q).floor() as usize]
}

fn assert_distribution(values: Vec<f64>) {
    let mut histogram = make_histogram(12, 160);
    for value in &values {
        assert!(histogram.observe(finite(*value), 1));
    }
    let mut previous = f64::NEG_INFINITY;
    for q in [0.5, 0.9, 0.99, 0.999] {
        let expected = exact_quantile(values.clone(), q);
        let got = histogram
            .quantile(finite(q))
            .expect("non-empty histogram")
            .get();
        let relative = (got - expected).abs() / expected.max(f64::MIN_POSITIVE);
        assert!(
            relative < 0.2,
            "q={q} got={got} expected={expected} relative={relative}"
        );
        assert!(got >= previous, "quantiles must be monotonic at q={q}");
        previous = got;
    }
}

#[test]
fn quantiles_hold_for_log_normal_bimodal_and_heavy_tail_inputs() {
    let mut seed = 0x6d5a_56da_9f1b_4e23u64;
    let log_normal = (0..2000)
        .map(|_| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let u1 = ((seed >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 1.0);
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let u2 = ((seed >> 11) as f64) / (1u64 << 53) as f64;
            let z = (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos();
            (0.2 * z).exp()
        })
        .collect();
    assert_distribution(log_normal);

    let bimodal = (0..2000)
        .map(|index| {
            if index % 2 == 0 {
                0.05 + (index % 40) as f64 * 0.002
            } else {
                2.0 + (index % 40) as f64 * 0.08
            }
        })
        .collect();
    assert_distribution(bimodal);

    let heavy_tail = (0..2000)
        .map(|index| 0.05 * (1.0 + (index % 1000) as f64).powf(1.4))
        .collect();
    assert_distribution(heavy_tail);
}

#[test]
fn merge_and_delta_conserve_the_interval() {
    let mut previous = make_histogram(8, 160);
    assert!(previous.observe(finite(0.05), 2));
    assert!(previous.observe(finite(-0.1), 3));
    let mut current = make_histogram(8, 160);
    assert!(current.observe(finite(0.05), 2));
    assert!(current.observe(finite(-0.1), 3));
    assert!(current.observe(finite(1.0), 4));
    assert!(current.observe(finite(5.0), 5));
    let delta = current.sub_delta(&previous).expect("no reset or underflow");
    assert_eq!(delta.count(), 9);
    assert_eq!(
        delta.positive_count() + delta.negative_count() + delta.zero_count(),
        9
    );

    let mut merged = make_histogram(8, 160);
    assert!(merged.merge(&previous));
    assert!(merged.merge(&delta));
    assert_eq!(merged.count(), current.count());
}

#[test]
fn delta_rejects_counter_resets_and_bucket_underflow() {
    let mut previous = make_histogram(8, 160);
    assert!(previous.observe(finite(1.0), 3));
    let mut reset = make_histogram(8, 160);
    assert!(reset.observe(finite(1.0), 1));
    assert!(reset.sub_delta(&previous).is_none());

    let mut current = make_histogram(8, 160);
    assert!(current.observe(finite(1.0), 2));
    assert!(current.sub_delta(&previous).is_none());
}

#[test]
fn unknown_delta_bounds_stay_unknown_when_observing_more_data() {
    let empty = make_histogram(8, 160);
    let mut cumulative = make_histogram(8, 160);
    assert!(cumulative.observe(finite(100.0), 1));
    let mut delta = cumulative.sub_delta(&empty).expect("delta from empty");
    assert!(delta.min().is_none());
    assert!(delta.max().is_none());
    assert!(delta.observe(finite(1.0), 1));
    assert!(delta.max().is_none());
    assert!(delta.quantile(finite(1.0)).expect("quantile").get() > 50.0);
}

#[test]
fn from_parts_rejects_negative_zero_thresholds() {
    assert!(
        ExpHistogram::from_parts(8, 160, finite(-1.0), 0, 0, &[], 0, &[], 0, 0.0, None, None,)
            .is_none()
    );
}

fn from_counts(
    offset: i32,
    positive: &[u64],
    negative: &[u64],
    zeros: u64,
    count: u64,
) -> Option<ExpHistogram> {
    ExpHistogram::from_parts(
        0,
        160,
        finite(0.0),
        zeros,
        offset,
        positive,
        offset,
        negative,
        count,
        0.0,
        None,
        None,
    )
}

#[test]
fn imported_counts_must_add_up_without_saturation() {
    let limit = u64::MAX;
    for (positive, negative, zeros) in [
        (&[limit, 1][..], &[][..], 0),
        (&[], &[1, limit], 0),
        (&[limit], &[1], 0),
        (&[limit], &[], 1),
        (&[limit - 1], &[], 0),
    ] {
        assert!(from_counts(0, positive, negative, zeros, limit).is_none());
    }
    let mut full = from_counts(0, &[limit - 2], &[1], 1, limit).unwrap();
    assert_eq!(full.positive_count(), limit - 2);
    assert!(!full.observe(finite(1.0), 1));
    assert_eq!(full.count(), limit);
}

#[test]
fn imported_bucket_ranges_need_a_representable_exclusive_end() {
    let end = i32::MAX;
    assert!(from_counts(end, &[], &[], 0, 0).is_some());
    assert!(from_counts(end, &[1], &[], 0, 1).is_none());
    assert!(from_counts(end, &[], &[1], 0, 1).is_none());
    assert!(from_counts(end - 1, &[0, 1], &[], 0, 1).is_none());
    assert!(from_counts(end - 1, &[], &[1, 0], 0, 1).is_none());
    for offset in [i32::MIN, end - 2] {
        let mut both = from_counts(offset, &[1, 2], &[3, 4], 1, 11).unwrap();
        assert_eq!(both.positive_offset(), offset);
        assert_eq!(both.negative_offset(), offset);
        assert_eq!(both.positive_bucket(1), 2);
        assert_eq!(both.negative_bucket(1), 4);
        assert!(!both.observe(finite(1.0), 1));
        assert_eq!(both.count(), 11);
        assert_eq!(both.scale(), 0);
    }

    // Exercise the final legal slot through merge, including its span calculation.
    let mut both = from_counts(end - 2, &[1, 2], &[3, 4], 1, 11).unwrap();
    assert!(both.merge(&from_counts(end - 1, &[2], &[3], 0, 5).unwrap()));
    assert_eq!(both.positive_bucket(1), 4);
    assert_eq!(both.negative_bucket(1), 7);
    assert_eq!(both.count(), 16);
}

#[test]
fn weighted_ranks_cross_empty_buckets_and_zero_in_order() {
    // Count minus one is a power of two so each q maps exactly to its rank.
    let h = from_counts(-1, &[2, 0, 1], &[1, 0, 3], 2, 9).unwrap();
    let mut previous = f64::NEG_INFINITY;
    for (rank, (low, high)) in [
        (-4.0, -2.0),
        (-4.0, -2.0),
        (-4.0, -2.0),
        (-1.0, -0.5),
        (0.0, 0.0),
        (0.0, 0.0),
        (0.5, 1.0),
        (0.5, 1.0),
        (2.0, 4.0),
    ]
    .into_iter()
    .enumerate()
    {
        let got = h.quantile(finite(rank as f64 / 8.0)).unwrap().get();
        assert!((low..=high).contains(&got), "rank {rank} gave {got}");
        assert!(got >= previous);
        previous = got;
    }
}

#[test]
fn folding_can_transfer_the_last_available_count_to_zero() {
    let mut full = from_counts(-1, &[u64::MAX - 3], &[2], 1, u64::MAX).unwrap();
    let threshold = make_histogram(0, 160)
        .with_zero_threshold(finite(1.0))
        .unwrap();
    assert!(full.merge(&threshold));
    assert_eq!(full.zero_count(), u64::MAX);
    assert_eq!(full.positive_count(), 0);
    assert_eq!(full.negative_count(), 0);

    let old = from_counts(-1, &[], &[], 1, 1).unwrap();
    let current = from_counts(-1, &[1], &[], 0, 1)
        .unwrap()
        .with_zero_threshold(finite(1.0))
        .unwrap();
    assert!(current.sub_delta(&old).is_none());
    assert!(old.sub_delta(&current).is_some());
}

#[test]
fn shifts_and_folds_match_rebinning_the_original_observations() {
    let mut h = make_histogram(6, 8);
    let mut observations = Vec::new();
    for (index, value) in [1.5, -1.0, 1.47, -0.8, 1.0, 12.5, -0.01, 0.001, -70.0, 0.0]
        .into_iter()
        .enumerate()
    {
        let weight = 1u64 << index;
        assert!(h.observe(finite(value), weight));
        observations.push((value, weight));
        assert_eq!(h.count(), (weight << 1) - 1);
        for (negative, offset, len) in [
            (true, h.negative_offset(), h.negative_len()),
            (false, h.positive_offset(), h.positive_len()),
        ] {
            assert!(len <= h.max_buckets());
            let mut expected = vec![0u64; usize::from(len)];
            for &(x, count) in &observations {
                if x == 0.0 || (x < 0.0) != negative {
                    continue;
                }
                let slot = reference_index(x.abs(), h.scale()) - offset;
                expected[usize::try_from(slot).unwrap()] += count;
            }
            for i in 0..len {
                let got = if negative {
                    h.negative_bucket(i)
                } else {
                    h.positive_bucket(i)
                };
                assert_eq!(got, expected[usize::from(i)]);
            }
        }
    }
}
