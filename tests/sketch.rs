use metrics_sketch::{ExpHistogram, FiniteF64, bucket_index};

fn finite(value: f64) -> FiniteF64 {
    FiniteF64::new(value).expect("the test input is finite")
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
    assert!(FiniteF64::new(f64::NAN).is_none());
    assert!(FiniteF64::new(f64::INFINITY).is_none());
    assert!(FiniteF64::new(f64::NEG_INFINITY).is_none());
}

#[test]
fn matches_exponential_bucket_index_reference() {
    let values = [0.05, 0.1, 0.25, 0.5, 1.0, 1.1, 2f64.sqrt(), 1.5, 2.0, 5.0];
    for scale in [-4, -2, 0, 4, 8] {
        for value in values {
            let got = bucket_index(finite(value), scale);
            let expected = reference_index(value, scale);
            assert!(
                (got - expected).abs() <= 1,
                "value={value} scale={scale} got={got} expected={expected}"
            );
        }
    }
}

#[test]
fn lag_edges_keep_counts_and_bound_memory() {
    let mut histogram = ExpHistogram::new(8, 160);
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
    let mut histogram = ExpHistogram::new(12, 160);
    for value in &values {
        assert!(histogram.observe(finite(*value), 1));
    }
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
    }
}

#[test]
fn quantiles_hold_for_log_normal_bimodal_and_heavy_tail_inputs() {
    let log_normal = (0..2000)
        .map(|index| {
            let x = (index as f64 + 0.5) / 2000.0;
            (-2.0 + 4.0 * x).exp()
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
    let mut previous = ExpHistogram::new(8, 160);
    assert!(previous.observe(finite(0.05), 2));
    assert!(previous.observe(finite(-0.1), 3));
    let mut current = ExpHistogram::new(8, 160);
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

    let mut merged = ExpHistogram::new(8, 160);
    assert!(merged.merge(&previous));
    assert!(merged.merge(&delta));
    assert_eq!(merged.count(), current.count());
}
