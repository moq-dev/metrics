use metrics_sketch::{BucketRun, ExpHistogram, Finite, bucket_index};

fn finite(value: f64) -> Finite {
    Finite::new(value).expect("the test input is finite")
}

fn make_histogram(scale: i8, max_buckets: u16) -> ExpHistogram {
    ExpHistogram::new(scale, max_buckets)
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
    assert!(Finite::new(f64::NAN).is_none());
    assert!(Finite::new(f64::INFINITY).is_none());
    assert!(Finite::new(f64::NEG_INFINITY).is_none());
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

fn import(
    scale: i8,
    positive: &[BucketRun],
    negative: &[BucketRun],
    zeros: u64,
    count: u64,
) -> Option<ExpHistogram> {
    ExpHistogram::from_runs(
        scale,
        160,
        finite(0.0),
        zeros,
        positive,
        negative,
        count,
        finite(0.0),
        None,
        None,
    )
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
    for (scale, cap, threshold) in [
        (-5, 160, 0.),
        (21, 160, 0.),
        (0, 0, 0.),
        (0, 161, 0.),
        (8, 160, -1.),
    ] {
        assert!(
            ExpHistogram::from_runs(
                scale,
                cap,
                finite(threshold),
                0,
                &[],
                &[],
                0,
                finite(0.),
                None,
                None
            )
            .is_none()
        );
    }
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
        assert!(h.observe(finite(value), 1));
    }
    assert_eq!((h.scale(), h.positive_len()), (20, 2));
    let before = runs(&h, false);
    assert!(!h.observe(finite(1.), 1));
    assert_eq!((h.scale(), h.count(), runs(&h, false)), (20, 2, before));
    assert!(!h.observe(finite(f64::MAX), 1));
    assert!(h.downscale(-4));
    assert_eq!(runs(&h, false), [(-68, 1), (63, 1)]);
    assert!(!h.downscale(-5));
    assert!(!h.downscale(0));
    let mut mixed = make_histogram(0, 1);
    assert!(mixed.observe(finite(-0.001), 1));
    assert!(mixed.observe(finite(0.5), 1));
    assert!(!mixed.observe(finite(1e9), 1));
    assert_eq!((mixed.scale(), mixed.count()), (0, 2));
    assert!(mixed.quantile(finite(0.)).unwrap().get() < -0.0005);
}

#[test]
fn subnormals_are_not_zero_after_merge_in_either_order() {
    let tiny = f64::from_bits(1);
    for sign in [-1., 1.] {
        for scale in [-4, 0, 1, 8, 20] {
            for bits in 1..=4 {
                let value = sign * f64::from_bits(bits);
                let index = reference_index(value.abs(), scale);
                assert_eq!(bucket_index(finite(value), scale), index);
                let mut h = make_histogram(scale, 160);
                assert!(h.observe(finite(value), 1));
                assert!(h.fold_zero(finite(-0.0)));
                let mut empty = make_histogram(-4, 160);
                assert!(h.merge(&empty));
                assert!(empty.merge(&h));
                for got in [&h, &empty] {
                    assert_eq!((got.scale(), got.zero_count()), (scale, 0));
                    assert_eq!(runs(got, sign < 0.), [(index, 1)]);
                    assert_eq!(
                        got.quantile(finite(0.5)).unwrap().get().to_bits(),
                        value.to_bits()
                    );
                    assert_eq!(got.sub_delta(&h).unwrap().count(), 0);
                }
                let mut threshold = make_histogram(scale, 160);
                assert!(threshold.fold_zero(finite(tiny)));
                assert!(threshold.merge(&h));
                assert!(h.fold_zero(finite(tiny)));
                // Coarse buckets can also contain values above the threshold.
                let folded = u64::from(index < reference_index(2. * tiny, scale));
                for got in [&h, &threshold] {
                    assert_eq!(got.zero_count(), folded);
                    assert_eq!(got.negative_count() + got.positive_count(), 1 - folded);
                }
                assert!(!h.fold_zero(finite(0.)));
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
            assert!(h.observe(finite(sign * f64::from_bits(bits)), 1));
        }
    }
    let mut old = make_histogram(0, 160);
    for sign in [-1., 1.] {
        assert!(old.observe(finite(sign * tiny), 1));
    }
    assert!(h.downscale(0));
    assert_eq!(runs(&h, false), [(-1075, 1), (-1074, 1), (-1073, 2)]);
    let delta = h.sub_delta(&old).unwrap();
    for negative in [false, true] {
        assert_eq!(runs(&delta, negative), [(-1074, 1), (-1073, 2)]);
    }
    assert!(h.fold_zero(finite(3. * tiny)));
    assert_eq!(h.zero_count(), 4);
    assert!(h.fold_zero(finite(4. * tiny)));
    assert_eq!(h.zero_count(), 8);
    // The pre-alignment test must not lose a reset hidden by folding.
    let mut zeros = make_histogram(0, 160);
    assert!(zeros.fold_zero(finite(tiny)));
    assert!(zeros.observe(finite(0.), 1));
    assert!(old.sub_delta(&zeros).is_none());
    // Both raw zero counts are zero, but aligning the old buckets underflows.
    let mut current = make_histogram(0, 160);
    assert!(current.fold_zero(finite(tiny)));
    assert!(current.observe(finite(1.), 2));
    assert!(current.sub_delta(&old).is_none());
    let mut near = make_histogram(20, 160);
    assert!(near.observe(finite(1.), 1));
    assert!(near.observe(finite(1.0f64.next_up()), 2));
    assert_eq!(runs(&near, false), [(-1, 1), (0, 2)]);
    assert!(near.fold_zero(finite(1.0f64.next_down())));
    assert_eq!(near.zero_count(), 0);
    assert!(near.fold_zero(finite(1.)));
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
    assert!(!full.observe(finite(1.0), 1));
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
        let got = h.quantile(finite(rank as f64 / 8.0)).unwrap().get();
        assert!((low..=high).contains(&got), "rank {rank} gave {got}");
        assert!(got >= previous);
        previous = got;
    }
}

#[test]
fn folding_can_transfer_the_last_available_count_to_zero() {
    let mut full = from_counts(-1, &[u64::MAX - 3], &[2], 1, u64::MAX).unwrap();
    let mut threshold = make_histogram(0, 160);
    assert!(threshold.fold_zero(finite(1.0)));
    assert!(full.merge(&threshold));
    assert_eq!(full.zero_count(), u64::MAX);
    assert_eq!(full.positive_len() + full.negative_len(), 0);
    let current = from_counts(-1, &[1], &[], 0, 1).unwrap();
    assert!(threshold.observe(finite(0.), 1));
    assert!(current.sub_delta(&threshold).is_none());
    assert!(threshold.sub_delta(&current).is_some());
}

#[test]
fn shifts_and_folds_match_rebinning_the_original_observations() {
    let mut h = make_histogram(6, 8);
    let mut seed = 1234567u64;
    let mut observations = Vec::new();
    for i in 0..600 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let x = (seed >> 11) as f64 / (1u64 << 53) as f64 * 2. - 1.;
        let weight = i % 11 + 1;
        assert!(h.observe(finite(x), weight));
        observations.push((x, weight));
        for negative in [true, false] {
            let mut want = std::collections::BTreeMap::new();
            for &(x, count) in &observations {
                if x != 0. && (x < 0.) == negative {
                    *want.entry(reference_index(x.abs(), h.scale())).or_default() += count;
                }
            }
            assert!(want.len() <= usize::from(h.max_buckets()));
            assert_eq!(runs(&h, negative), want.into_iter().collect::<Vec<_>>());
        }
    }
    assert!(h.scale() < 6);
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
        assert_eq!(bucket_index(finite(low), scale), i - 1);
        assert_eq!(bucket_index(finite(high), scale), i);
        let mut h = make_histogram(scale, 160);
        assert!(h.observe(finite(low), 1));
        assert!(h.observe(finite(high), 1));
        assert!(h.fold_zero(finite(low)));
        assert_eq!(h.zero_count(), 1);
        assert_eq!(runs(&h, false), [(i, 1)]);
    }
}

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct AllocationCounter;
thread_local! { static ALLOCATIONS: Cell<usize> = const { Cell::new(0) }; }

unsafe impl GlobalAlloc for AllocationCounter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: AllocationCounter = AllocationCounter;

#[test]
fn empty_and_existing_runs_do_not_allocate() {
    let before = ALLOCATIONS.get();
    let mut h = std::hint::black_box(ExpHistogram::new(8, 160));
    assert!(h.observe(finite(0.), 1));
    assert_eq!(ALLOCATIONS.get(), before);
    assert!(h.observe(finite(1.), 1));
    assert!(h.observe(finite(-1.), 1));
    let before = ALLOCATIONS.get();
    assert!(h.observe(finite(1.), 2));
    assert!(h.observe(finite(-1.), 3));
    assert_eq!(ALLOCATIONS.get(), before);
    assert_eq!(
        (h.positive_count(), h.negative_count(), h.zero_count()),
        (3, 4, 1)
    );
}

#[test]
fn bucket_index_contract_covers_clamped_scale_and_signed_bits() {
    let tiny = f64::from_bits(1);
    let largest = f64::from_bits(0x7fefffffffffffff);
    for value in [tiny, 1.0, largest] {
        for scale in [-100, -4, 0, 20, 100] {
            let clamped = scale.clamp(-4, 20);
            assert_eq!(
                bucket_index(finite(value), scale),
                bucket_index(finite(value), clamped)
            );
            assert_eq!(
                bucket_index(finite(-value), scale),
                bucket_index(finite(value), scale)
            );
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
    assert_eq!(high.quantile(finite(1.0)).unwrap().get(), f64::MAX);
    assert!(high.quantile(finite(0.5)).unwrap().get() < f64::MAX);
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
    assert_eq!(low.quantile(finite(0.5)).unwrap().get().to_bits(), 1);
}
