#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_sketch::{
    Bounds, BucketLimit, BucketRun, ExpHistogram, Finite, NonNegativeFinite, Scale, SketchError,
    bucket_index,
};

fn finite(value: f64) -> Finite {
    Finite::new(value).expect("the test input is finite")
}

fn make_histogram(scale: i8, max_buckets: u16) -> ExpHistogram {
    ExpHistogram::new(
        Scale::new(scale).unwrap(),
        BucketLimit::new(max_buckets).unwrap(),
    )
}

fn index(value: Finite, scale: i8) -> i32 {
    bucket_index(value, Scale::new(scale).unwrap())
}

fn nn(value: f64) -> NonNegativeFinite {
    NonNegativeFinite::new(value).expect("non-negative finite")
}

fn reference_index(value: f64, scale: i8) -> i32 {
    let factor = 2f64.powi(i32::from(scale.max(0)));
    if scale >= 0 {
        (value.log2() * factor).ceil() as i32 - 1
    } else {
        (value.log2() / 2f64.powi(i32::from(-scale))).ceil() as i32 - 1
    }
}

#[test]
fn accepts_only_finite_observations() {
    assert!(Finite::new(f64::NAN).is_none());
    assert!(Finite::new(f64::INFINITY).is_none());
    assert!(Finite::new(f64::NEG_INFINITY).is_none());
}

#[test]
fn matches_exponential_bucket_index_reference() {
    let values = [0.05, 0.1, 0.25, 0.5, 1.0, 1.1, 1.3, 1.5, 2.0, 5.0];
    for scale in [-4, -2, 0, 4, 8] {
        for value in values {
            let got = index(finite(value), scale);
            let expected = reference_index(value, scale);
            assert!(
                got == expected,
                "value={value} scale={scale} got={got} expected={expected}"
            );
        }
    }
}

#[test]
fn merge_aligns_scales_before_consuming_incoming_buckets() {
    let mut left = make_histogram(4, 160);
    assert!(left.observe(finite(0.05), 1).is_ok());
    assert!(left.observe(finite(5.0), 1).is_ok());
    let mut right = make_histogram(4, 160);
    assert!(right.observe(finite(100.0), 1).is_ok());
    assert!(right.observe(finite(1000.0), 1).is_ok());
    assert!(left.merge(&right).is_ok());
    let maximum = left
        .quantile(finite(1.0))
        .expect("merged maximum")
        .expect("non-empty")
        .get();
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
        assert!(histogram.observe(finite(value), 1).is_ok());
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
        assert!(histogram.observe(finite(*value), 1).is_ok());
    }
    let mut previous = f64::NEG_INFINITY;
    for q in [0.5, 0.9, 0.99, 0.999] {
        let expected = exact_quantile(values.clone(), q);
        let got = histogram
            .quantile(finite(q))
            .expect("valid rank")
            .expect("non-empty")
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
    let mut rng = fuzz::Rng::new(1);
    let log_normal = (0..2000)
        .map(|_| {
            let u1 = ((rng.next() >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 1.0);
            let u2 = ((rng.next() >> 11) as f64) / (1u64 << 53) as f64;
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
    assert!(previous.observe(finite(0.05), 2).is_ok());
    assert!(previous.observe(finite(-0.1), 3).is_ok());
    let mut current = make_histogram(8, 160);
    assert!(current.observe(finite(0.05), 2).is_ok());
    assert!(current.observe(finite(-0.1), 3).is_ok());
    assert!(current.observe(finite(1.0), 4).is_ok());
    assert!(current.observe(finite(5.0), 5).is_ok());
    let delta = current.sub_delta(&previous).expect("no reset or underflow");
    assert_eq!(delta.count(), 9);
    assert_eq!(
        delta.positive_count() + delta.negative_count() + delta.zero_count(),
        9
    );

    let mut merged = make_histogram(8, 160);
    assert!(merged.merge(&previous).is_ok());
    assert!(merged.merge(&delta).is_ok());
    assert_eq!(merged.count(), current.count());
}

#[test]
fn delta_rejects_counter_resets_and_bucket_underflow() {
    let mut previous = make_histogram(8, 160);
    assert!(previous.observe(finite(1.0), 3).is_ok());
    let mut reset = make_histogram(8, 160);
    assert!(reset.observe(finite(1.0), 1).is_ok());
    assert_eq!(reset.sub_delta(&previous).err(), Some(SketchError::Reset));

    let mut current = make_histogram(8, 160);
    current.observe(finite(1.0), 2).unwrap();
    current.observe(finite(2.0), 2).unwrap();
    assert_eq!(current.sub_delta(&previous).err(), Some(SketchError::Reset));
}

#[test]
fn unknown_delta_bounds_stay_unknown_when_observing_more_data() {
    let empty = make_histogram(8, 160);
    let mut cumulative = make_histogram(8, 160);
    assert!(cumulative.observe(finite(100.0), 1).is_ok());
    let mut delta = cumulative.sub_delta(&empty).expect("delta from empty");
    assert!(delta.min().is_none());
    assert!(delta.max().is_none());
    assert!(delta.observe(finite(1.0), 1).is_ok());
    assert!(delta.max().is_none());
    assert!(
        delta
            .quantile(finite(1.0))
            .expect("quantile")
            .expect("non-empty")
            .get()
            > 50.0
    );
}

fn import(
    scale: i8,
    positive: &[BucketRun],
    negative: &[BucketRun],
    zeros: u64,
    count: u64,
) -> Option<ExpHistogram> {
    ExpHistogram::from_runs(
        Scale::new(scale).unwrap(),
        BucketLimit::new(160).unwrap(),
        nn(0.0),
        zeros,
        positive,
        negative,
        count,
        finite(0.0),
        None,
    )
    .ok()
}

fn from_counts(
    offset: i32,
    positive: &[u64],
    negative: &[u64],
    zeros: u64,
    count: u64,
) -> Option<ExpHistogram> {
    let sparse = |values: &[u64]| {
        values
            .iter()
            .enumerate()
            .filter(|(_, count)| **count > 0)
            .map(|(i, &count)| BucketRun {
                offset: offset + i as i32,
                count,
            })
            .collect::<Vec<_>>()
    };
    import(0, &sparse(positive), &sparse(negative), zeros, count)
}

fn runs(h: &ExpHistogram, negative: bool) -> Vec<(i32, u64)> {
    let len = if negative {
        h.negative_len()
    } else {
        h.positive_len()
    };
    (0..len)
        .map(|i| {
            let run = if negative {
                h.negative_run(i)
            } else {
                h.positive_run(i)
            }
            .unwrap();
            (run.offset, run.count)
        })
        .collect()
}

#[test]
fn import_checks_structure_and_representable_domain() {
    for scale in [i8::MIN, -5, 21, i8::MAX] {
        assert_eq!(Scale::new(scale).err(), Some(SketchError::InvalidScale));
    }
    for cap in [0, 161, u16::MAX] {
        assert_eq!(
            BucketLimit::new(cap).err(),
            Some(SketchError::InvalidCapacity)
        );
    }
    assert!(NonNegativeFinite::new(-1.).is_none());
    assert_eq!(nn(-0.).get().to_bits(), 0);
    let run = |offset| BucketRun { offset, count: 1 };
    for bad in [
        vec![run(1), run(1)],
        vec![run(2), run(1)],
        vec![run(i32::MAX)],
        vec![run(i32::MIN)],
        vec![BucketRun {
            offset: 1,
            count: 0,
        }],
        (0..161).map(run).collect(),
    ] {
        let total = bad.iter().map(|x| x.count).sum();
        assert!(import(0, &bad, &[], 0, total).is_none());
        assert!(import(0, &[], &bad, 0, total).is_none());
    }
    for scale in -4..=20 {
        let low = reference_index(f64::from_bits(1), scale);
        let high = reference_index(f64::MAX, scale);
        assert!(
            import(scale, &[run(low), run(high)], &[], 0, 2).is_some(),
            "scale {scale}"
        );
        for invalid in [low - 1, high + 1] {
            assert!(import(scale, &[run(invalid)], &[], 0, 1).is_none());
        }
        if scale > 0 {
            assert!(import(scale, &[run(low + 1)], &[], 0, 1).is_none());
        }
    }
}

#[test]
fn spread_costs_only_occupied_runs_and_capacity_failures_are_atomic() {
    let mut h = make_histogram(20, 2);
    for value in [f64::from_bits(1), f64::MAX] {
        assert!(h.observe(finite(value), 1).is_ok());
    }
    assert_eq!((h.scale().get(), h.positive_len()), (20, 2));
    let before = runs(&h, false);
    assert_eq!(h.observe(finite(1.), 1).err(), Some(SketchError::Full));
    assert_eq!(
        (h.scale().get(), h.count(), runs(&h, false)),
        (20, 2, before)
    );
    assert_eq!(
        h.observe(finite(f64::MAX), 1).err(),
        Some(SketchError::Overflow)
    );
    assert!(h.downscale(Scale::new(-4).unwrap()).is_ok());
    assert_eq!(runs(&h, false), [(-68, 1), (63, 1)]);
    assert_eq!(
        h.downscale(Scale::new(0).unwrap()).err(),
        Some(SketchError::InvalidScale)
    );
    let mut mixed = make_histogram(0, 1);
    assert!(mixed.observe(finite(-0.001), 1).is_ok());
    assert!(mixed.observe(finite(0.5), 1).is_ok());
    assert_eq!(mixed.observe(finite(1e9), 1).err(), Some(SketchError::Full));
    assert_eq!((mixed.scale().get(), mixed.count()), (0, 2));
    assert!(
        mixed
            .quantile(finite(0.))
            .unwrap()
            .expect("non-empty")
            .get()
            < -0.0005
    );
}

#[test]
fn subnormals_are_not_zero_after_merge_in_either_order() {
    let tiny = f64::from_bits(1);
    for sign in [-1., 1.] {
        for scale in [-4, 0, 1, 8, 20] {
            for bits in 1..=4 {
                let value = sign * f64::from_bits(bits);
                let bucket = reference_index(value.abs(), scale);
                assert_eq!(index(finite(value), scale), bucket);
                let mut h = make_histogram(scale, 160);
                assert!(h.observe(finite(value), 1).is_ok());
                assert!(h.fold_zero(nn(-0.0)).is_ok());
                let mut empty = make_histogram(-4, 160);
                assert!(h.merge(&empty).is_ok());
                assert!(empty.merge(&h).is_ok());
                for got in [&h, &empty] {
                    assert_eq!((got.scale().get(), got.zero_count()), (scale, 0));
                    assert_eq!(runs(got, sign < 0.), [(bucket, 1)]);
                    assert_eq!(
                        got.quantile(finite(0.5))
                            .unwrap()
                            .expect("non-empty")
                            .get()
                            .to_bits(),
                        value.to_bits()
                    );
                    assert_eq!(got.sub_delta(&h).unwrap().count(), 0);
                }
                let mut threshold = make_histogram(scale, 160);
                assert!(threshold.fold_zero(nn(tiny)).is_ok());
                assert!(threshold.merge(&h).is_ok());
                assert!(h.fold_zero(nn(tiny)).is_ok());
                // Coarse buckets can also contain values above the threshold.
                let folded = u64::from(bucket < reference_index(2. * tiny, scale));
                for got in [&h, &threshold] {
                    assert_eq!(got.zero_count(), folded);
                    assert_eq!(got.negative_count() + got.positive_count(), 1 - folded);
                }
                assert_eq!(
                    h.fold_zero(nn(0.)).err(),
                    Some(SketchError::InvalidThreshold)
                );
            }
        }
    }
}

#[test]
fn threshold_edges_and_delta_resets_are_exact() {
    let tiny = f64::from_bits(1);
    let mut h = make_histogram(8, 160);
    for bits in 1..=4 {
        for sign in [-1., 1.] {
            assert!(h.observe(finite(sign * f64::from_bits(bits)), 1).is_ok());
        }
    }
    let mut old = make_histogram(0, 160);
    for sign in [-1., 1.] {
        assert!(old.observe(finite(sign * tiny), 1).is_ok());
    }
    assert!(h.downscale(Scale::new(0).unwrap()).is_ok());
    assert_eq!(runs(&h, false), [(-1075, 1), (-1074, 1), (-1073, 2)]);
    let delta = h.sub_delta(&old).unwrap();
    for negative in [false, true] {
        assert_eq!(runs(&delta, negative), [(-1074, 1), (-1073, 2)]);
    }
    assert!(h.fold_zero(nn(3. * tiny)).is_ok());
    assert_eq!(h.zero_count(), 4);
    assert!(h.fold_zero(nn(4. * tiny)).is_ok());
    assert_eq!(h.zero_count(), 8);
    // The pre-alignment test must not lose a reset hidden by folding.
    let mut zeros = make_histogram(0, 160);
    assert!(zeros.fold_zero(nn(tiny)).is_ok());
    assert!(zeros.observe(finite(0.), 1).is_ok());
    assert_eq!(old.sub_delta(&zeros).err(), Some(SketchError::Reset));
    // Both raw zero counts are zero, but aligning the old buckets underflows.
    let mut current = make_histogram(0, 160);
    assert!(current.fold_zero(nn(tiny)).is_ok());
    assert!(current.observe(finite(1.), 2).is_ok());
    assert_eq!(current.sub_delta(&old).err(), Some(SketchError::Reset));
    let mut near = make_histogram(20, 160);
    assert!(near.observe(finite(1.), 1).is_ok());
    assert!(near.observe(finite(1.0f64.next_up()), 2).is_ok());
    assert_eq!(runs(&near, false), [(-1, 1), (0, 2)]);
    assert!(near.fold_zero(nn(1.0f64.next_down())).is_ok());
    assert_eq!(near.zero_count(), 0);
    assert!(near.fold_zero(nn(1.)).is_ok());
    assert_eq!(near.zero_count(), 1);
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
    assert_eq!(
        full.observe(finite(1.0), 1).err(),
        Some(SketchError::Overflow)
    );
    assert_eq!(full.count(), limit);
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
        let got = h
            .quantile(finite(rank as f64 / 8.0))
            .unwrap()
            .expect("non-empty")
            .get();
        assert!((low..=high).contains(&got), "rank {rank} gave {got}");
        assert!(got >= previous);
        previous = got;
    }
}

#[test]
fn folding_can_transfer_the_last_available_count_to_zero() {
    let mut full = from_counts(-1, &[u64::MAX - 3], &[2], 1, u64::MAX).unwrap();
    let mut threshold = make_histogram(0, 160);
    assert!(threshold.fold_zero(nn(1.0)).is_ok());
    assert!(full.merge(&threshold).is_ok());
    assert_eq!(full.zero_count(), u64::MAX);
    assert_eq!(full.positive_len() + full.negative_len(), 0);
    let current = from_counts(-1, &[1], &[], 0, 1).unwrap();
    assert!(threshold.observe(finite(0.), 1).is_ok());
    assert_eq!(
        current.sub_delta(&threshold).err(),
        Some(SketchError::Reset)
    );
    assert!(threshold.sub_delta(&current).is_ok());
}

#[test]
fn shifts_and_folds_match_rebinning_the_original_observations() {
    let mut h = make_histogram(6, 8);
    let mut rng = fuzz::Rng::new(1);
    let mut observations = Vec::new();
    for i in 0..600 {
        let x = (rng.next() >> 11) as f64 / (1u64 << 53) as f64 * 2. - 1.;
        let weight = i % 11 + 1;
        assert!(h.observe(finite(x), weight).is_ok());
        observations.push((x, weight));
        for negative in [true, false] {
            let mut want = std::collections::BTreeMap::new();
            for &(x, count) in &observations {
                if x != 0. && (x < 0.) == negative {
                    *want
                        .entry(reference_index(x.abs(), h.scale().get()))
                        .or_default() += count;
                }
            }
            assert!(want.len() <= usize::from(h.max_buckets().get()));
            assert_eq!(runs(&h, negative), want.into_iter().collect::<Vec<_>>());
        }
    }
    assert!(h.scale().get() < 6);
}

#[test]
fn fractional_boundaries_do_not_round_across_adjacent_floats() {
    // Binary64 neighbors bracketing 2^(i / 2^scale), evaluated at 90 decimal digits.
    for (scale, i, below) in [
        (3, 1, 0x3ff172b83c7d517a),
        (8, 4, 0x3ff02c9a3e778060),
        (20, 21, 0x3ff0000e8e629660),
    ] {
        let low = f64::from_bits(below);
        let high = f64::from_bits(below + 1);
        assert_eq!(index(finite(low), scale), i - 1);
        assert_eq!(index(finite(high), scale), i);
        let mut h = make_histogram(scale, 160);
        assert!(h.observe(finite(low), 1).is_ok());
        assert!(h.observe(finite(high), 1).is_ok());
        assert!(h.fold_zero(nn(low)).is_ok());
        assert_eq!(h.zero_count(), 1);
        assert_eq!(runs(&h, false), [(i, 1)]);
    }
}

#[test]
fn empty_and_existing_runs_do_not_allocate() {
    let before = alloc::allocations();
    let mut h = std::hint::black_box(make_histogram(8, 160));
    assert!(h.observe(finite(0.), 1).is_ok());
    assert_eq!(alloc::allocations(), before);
    assert!(h.observe(finite(1.), 1).is_ok());
    assert!(h.observe(finite(-1.), 1).is_ok());
    let before = alloc::allocations();
    assert!(h.observe(finite(1.), 2).is_ok());
    assert!(h.observe(finite(-1.), 3).is_ok());
    assert_eq!(alloc::allocations(), before);
    assert_eq!(
        (h.positive_count(), h.negative_count(), h.zero_count()),
        (3, 4, 1)
    );
}

#[test]
fn bucket_index_contract_covers_valid_scale_and_signed_bits() {
    let tiny = f64::from_bits(1);
    let largest = f64::from_bits(0x7fefffffffffffff);
    for value in [tiny, 1.0, largest] {
        for scale in [-4, 0, 20] {
            assert_eq!(index(finite(-value), scale), index(finite(value), scale));
        }
    }
}

// A high bucket has an exact overflow boundary before extrema are applied.
#[test]
fn quantile_clamps_exact_power_before_polynomial_rounding() {
    let count = 1_u64 << 52;
    let run = BucketRun {
        offset: 1023,
        count,
    };
    let high = import(0, &[run], &[], 0, count).unwrap();
    // The last midpoint is 1 - 2^-53. Its exact power is greater than
    // MAX_FINITE because 2^-d > 1 - d for d > 0.
    assert_eq!(
        high.quantile(finite(1.0))
            .unwrap()
            .expect("non-empty")
            .get(),
        f64::MAX
    );
    assert!(
        high.quantile(finite(0.5))
            .unwrap()
            .expect("non-empty")
            .get()
            < f64::MAX
    );
    let low = import(
        0,
        &[BucketRun {
            offset: -1075,
            count: 1,
        }],
        &[],
        0,
        1,
    )
    .unwrap();
    assert_eq!(
        low.quantile(finite(0.5))
            .unwrap()
            .expect("non-empty")
            .get()
            .to_bits(),
        1
    );
}

/// All that a histogram says, with floats by their bits.
fn dump(h: &ExpHistogram) -> String {
    let bits = |it: Option<Finite>| it.map_or("none".into(), |it| it.get().to_bits().to_string());
    let side = |negative| {
        runs(h, negative)
            .iter()
            .map(|(offset, count)| format!("{offset}:{count}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "{} {} {} {} {} {} {} {} [{}] [{}]",
        h.scale().get(),
        h.max_buckets().get(),
        h.zero_threshold().get().to_bits(),
        h.zero_count(),
        h.count(),
        h.sum().get().to_bits(),
        bits(h.min()),
        bits(h.max()),
        side(false),
        side(true),
    )
}

#[test]
fn refused_allocations_change_and_leak_nothing() {
    let is_refusal = |error: &SketchError| *error == SketchError::Allocation;
    let sample = || {
        let mut h = make_histogram(4, 8);
        for value in [-9.5, -2.0, 0.0, 0.3, 1.0, 7.0, 1e6] {
            h.observe(finite(value), 2).unwrap();
        }
        h
    };
    // Sweeps a change to that histogram.
    let change = |name, call: &dyn Fn(&mut ExpHistogram) -> Result<(), SketchError>| {
        alloc::sweep(
            name,
            sample,
            || (),
            |h, _| call(h),
            is_refusal,
            |h, _| dump(h),
        );
    };
    let other = {
        let mut h = make_histogram(6, 8);
        for value in [-1e3, -2.0, 0.7, 55.0] {
            h.observe(finite(value), 1).unwrap();
        }
        h
    };
    change("observe a new run", &|h| h.observe(finite(3.0), 1));
    change("observe a negative run", &|h| h.observe(finite(-3.0), 1));
    // Both signs shrink until they fit.
    change("merge", &|h| h.merge(&other));
    change("downscale", &|h| h.downscale(Scale::new(-1).unwrap()));
    change("fold_zero", &|h| h.fold_zero(nn(0.5)));
    alloc::sweep(
        "sub_delta",
        || {
            let mut h = sample();
            h.merge(&other).unwrap();
            h
        },
        || (),
        |h, _| h.sub_delta(&other),
        is_refusal,
        |h, delta| (dump(h), delta.map(|it| dump(&it))),
    );
    let (positive, negative) = ([(-1, 2), (4, 1)], [(3, 5)]);
    let side = |runs: &[(i32, u64)]| -> Vec<_> {
        runs.iter()
            .map(|&(offset, count)| BucketRun { offset, count })
            .collect()
    };
    let (positive, negative) = (side(&positive), side(&negative));
    alloc::sweep(
        "from_runs",
        || (),
        || (),
        |_, _| {
            ExpHistogram::from_runs(
                Scale::new(0).unwrap(),
                BucketLimit::new(160).unwrap(),
                nn(0.),
                1,
                &positive,
                &negative,
                9,
                finite(4.),
                None,
            )
        },
        is_refusal,
        |_, h| h.map(|it| dump(&it)),
    );
}

#[test]
fn malformed_runs_are_refused_as_such_without_memory() {
    let run = |offset, count| BucketRun { offset, count };
    for (positive, negative, count, sum, expected) in [
        (
            &[run(1, 1), run(1, 1)][..],
            &[][..],
            2,
            1.,
            SketchError::InvalidRuns,
        ),
        (&[run(1, 1)], &[run(2, 0)], 1, 1., SketchError::InvalidRuns),
        (&[run(1024, 1)], &[], 1, 1., SketchError::InvalidRuns),
        (&[], &[], 0, 1., SketchError::InvalidBounds),
    ] {
        let got = alloc::needs_no_memory(|| {
            ExpHistogram::from_runs(
                Scale::new(0).unwrap(),
                BucketLimit::new(160).unwrap(),
                nn(0.),
                0,
                positive,
                negative,
                count,
                finite(sum),
                None,
            )
            .err()
        });
        assert_eq!(got, Some(expected));
    }
}

/// Reads bytes as calls on two histograms. `sketch.mjs` reads them the same.
struct Script<'a>(std::slice::Iter<'a, u8>);

impl Script<'_> {
    fn byte(&mut self) -> u8 {
        self.0.next().copied().unwrap_or(0)
    }

    fn float(&mut self) -> f64 {
        f64::from_le_bytes([(); 8].map(|()| self.byte()))
    }
}

fn script_answer(bytes: &[u8]) -> String {
    let mut script = Script(bytes.iter());
    let mut pair = [(); 2].map(|()| {
        let scale = (script.byte() % 25) as i8 - 4;
        make_histogram(scale, 1 + u16::from(script.byte() % 160))
    });
    let mut answer = String::new();
    while script.0.len() > 0 {
        let code = script.byte() % 7;
        let before = dump(&pair[0]);
        let second = dump(&pair[1]);
        let [one, two] = &mut pair;
        let result = match code {
            0 | 1 => {
                let (value, weight) = (Finite::new(script.float()), u64::from(script.byte()));
                let Some(value) = value else {
                    answer += "none ";
                    continue;
                };
                [&mut *one, &mut *two][usize::from(code)].observe(value, weight)
            }
            2 => one.merge(two),
            3 => one.downscale(Scale::new((script.byte() % 25) as i8 - 4).unwrap()),
            4 => {
                let Some(threshold) = NonNegativeFinite::new(script.float()) else {
                    answer += "none ";
                    continue;
                };
                one.fold_zero(threshold)
            }
            5 => one.sub_delta(two).map(|delta| *two = delta),
            // A byte over 200 asks for a rank that no histogram has.
            _ => one
                .quantile(finite(f64::from(script.byte()) / 200.))
                .map(|estimate| {
                    assert_eq!((dump(one), dump(two)), (before.clone(), second.clone()));
                    let bits = estimate.map(|it| it.get().to_bits());
                    answer += &bits.map_or("empty ".into(), |it| format!("{it} "));
                }),
        };
        match result {
            Ok(()) => answer += "ok ",
            Err(error) => {
                assert!(error != SketchError::Allocation);
                assert_eq!((dump(one), dump(two)), (before, second), "{error:?}");
                answer += &format!("{error:?} ");
            }
        }
    }
    for h in &pair {
        let total = h.positive_count() + h.negative_count() + h.zero_count();
        assert_eq!(h.count(), total);
        assert!(h.positive_len().max(h.negative_len()) <= usize::from(h.max_buckets().get()));
        if h.is_importable() {
            let [positive, negative] = [false, true].map(|negative| -> Vec<_> {
                runs(h, negative)
                    .iter()
                    .map(|&(offset, count)| BucketRun { offset, count })
                    .collect()
            });
            let again = ExpHistogram::from_runs(
                h.scale(),
                h.max_buckets(),
                h.zero_threshold(),
                h.zero_count(),
                &positive,
                &negative,
                h.count(),
                h.sum(),
                h.bounds(),
            );
            assert_eq!(dump(&again.expect("importable")), dump(h));
        }
        answer += &dump(h);
        answer += ";";
    }
    answer
}

/// Two busy histograms that are merged, subtracted, folded and made coarser.
fn golden_script() -> Vec<u8> {
    let mut bytes = vec![12, 7, 14, 9];
    for (at, value) in [
        1.0,
        2.5,
        -3.0,
        0.0,
        1e-3,
        1e9,
        -0.7,
        40.0,
        1.1,
        f64::from_bits(3),
    ]
    .into_iter()
    .enumerate()
    {
        bytes.push(at as u8 % 2);
        bytes.extend(f64::to_le_bytes(value));
        bytes.push(1 + at as u8);
    }
    bytes.extend([6, 0, 6, 100, 6, 200, 2, 6, 198, 5, 2, 3, 3, 4]);
    bytes.extend(f64::to_le_bytes(0.5));
    bytes.extend([6, 50, 2, 5, 6, 201]);
    bytes
}

#[test]
fn mutated_scripts_keep_every_invariant() {
    let golden = golden_script();
    fuzz::cases("sketch scripts", 1000, |rng| {
        script_answer(&fuzz::mutate(rng, &golden));
    });
}

#[test]
fn records_answers_for_wasm32() {
    let golden = golden_script();
    let mut parity = fuzz::Parity::new();
    let mut add = |bytes: &[u8]| parity.add("script", bytes, &script_answer(bytes));
    (0..=golden.len()).for_each(|end| add(&golden[..end]));
    let rng = &mut fuzz::Rng::new(1);
    for _ in 0..fuzz::iterations(1000) {
        add(&fuzz::mutate(rng, &golden));
    }
    parity.write();
}

#[test]
fn signed_envelope_includes_zero_and_the_nearest_opposite_run() {
    let make = |p: &[BucketRun], n: &[BucketRun], z, sum, extrema: Option<(f64, f64)>| {
        let total = (p.len() + n.len()) as u64 + z;
        ExpHistogram::from_runs(
            Scale::new(0).unwrap(),
            BucketLimit::new(160).unwrap(),
            nn(0.25),
            z,
            p,
            n,
            total,
            finite(sum),
            extrema.map(|(lo, hi)| Bounds::new(finite(lo), finite(hi)).unwrap()),
        )
    };
    assert_eq!(
        Bounds::new(finite(2.), finite(1.)).err(),
        Some(SketchError::InvalidBounds)
    );
    assert_eq!(
        make(&[], &[], 0, -0., None).unwrap().sum().get().to_bits(),
        0
    );
    assert_eq!(
        make(&[], &[], 0, 1., None).err(),
        Some(SketchError::InvalidBounds)
    );
    assert_eq!(
        make(&[], &[], 0, 0., Some((0., 0.))).err(),
        Some(SketchError::InvalidBounds)
    );
    let side = [
        BucketRun {
            offset: -1,
            count: 1,
        },
        BucketRun {
            offset: 2,
            count: 1,
        },
    ];
    for (positive, negative, zeros, good, bad) in [
        (&side[..], &[][..], 0, (1., 8.), (2., 8.)),
        (&[], &side, 0, (-8., -1.), (-8., -2.)),
        (&side, &side, 0, (-8., 8.), (-4., 8.)),
        (&side, &side, 0, (-8., 8.), (-8., 16.)),
        (&side, &[], 1, (-0.25, 8.), (1., 8.)),
        (&[], &side, 1, (-8., 0.25), (-8., -1.)),
        (&[], &[], 2, (-0.25, 0.25), (-0.5, 0.25)),
    ] {
        let h = make(positive, negative, zeros, 0., Some(good)).unwrap();
        assert!(h.is_importable());
        assert_eq!(
            make(positive, negative, zeros, 0., Some(bad)).err(),
            Some(SketchError::InvalidBounds)
        );
    }
}

#[test]
fn invalid_ranks_and_overflow_are_distinct_from_empty_and_reset() {
    let empty = make_histogram(0, 160);
    assert!(empty.quantile(finite(0.5)).unwrap().is_none());
    for q in [-0.01, 1.01] {
        assert_eq!(
            empty.quantile(finite(q)).err(),
            Some(SketchError::InvalidQuantile)
        );
    }
    let snapshot = |count, sum| {
        ExpHistogram::from_runs(
            Scale::new(0).unwrap(),
            BucketLimit::new(160).unwrap(),
            nn(0.),
            count,
            &[],
            &[],
            count,
            finite(sum),
            None,
        )
        .unwrap()
    };
    let current = snapshot(2, f64::MAX);
    let previous = snapshot(1, f64::MIN);
    assert_eq!(
        current.sub_delta(&previous).err(),
        Some(SketchError::Overflow)
    );
    assert_eq!(previous.sub_delta(&current).err(), Some(SketchError::Reset));
    assert_eq!(current.sub_delta(&snapshot(2, 0.)).err(), None);
    let zero = current.sub_delta(&snapshot(2, 0.)).unwrap();
    assert_eq!((zero.count(), zero.sum().get().to_bits()), (0, 0));
    // The difference of the sums is over the largest float, but no observation is left for it to add up.
    let none = snapshot(2, f64::MAX)
        .sub_delta(&snapshot(2, f64::MIN))
        .unwrap();
    assert_eq!((none.count(), none.sum().get().to_bits()), (0, 0));
    let oversized = [
        BucketRun {
            offset: -1,
            count: u64::MAX,
        },
        BucketRun {
            offset: 1,
            count: 1,
        },
    ];
    assert_eq!(
        ExpHistogram::from_runs(
            Scale::new(0).unwrap(),
            BucketLimit::new(160).unwrap(),
            nn(0.),
            0,
            &oversized,
            &[],
            0,
            finite(0.),
            None
        )
        .err(),
        Some(SketchError::Overflow)
    );
}
