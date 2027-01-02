#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_otlp::{Principal as OtlpPrincipal, PrincipalRole as OtlpRole, RunId as OtlpRunId};
use metrics_promql::*;
use metrics_ring::{
    Batch, CollectorTime, CounterValue, Grant, HotRing, IngestOutcome, Labels, Limits,
    LimitsConfig, PrincipalRole, Source, new_seed,
};

// `DataQuality::TYPE_MISMATCH_SKIPPED` in `metrics_core`.
const TYPE_MISMATCH_SKIPPED: u8 = 16;
// A sign is the densest: one byte for a token of 16, an operator of 64 and then a node of 72 while the nodes grow.
// The first operand makes four slots of each and of a shape of 16.
const PARSE_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 2 * (16 + 64) + 3 * 72,
    fixed: 4 * (16 + 64 + 72 + 16),
};
// An open group is the densest: a character of 4, a frame of 40 and two states of 40 while those grow.
const REGEX_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 2 * (4 + 40) + 3 * 2 * 40,
    fixed: 4 * (4 + 40 + 40),
};

#[test]
fn arithmetic_and_interpreter() {
    assert_eq!(parse_case(&[]), 0);
    assert_eq!(regex_case(&[]), 0);
    let out = Access::root()
        .instant(&parse("2+3*4").unwrap(), &Input::new(1, 2).unwrap(), 0, 1)
        .unwrap();
    assert_eq!(out.number(0), Some(14f64.to_bits()));
}

#[test]
fn elementary_math_and_power_are_real_operations() {
    let input = Input::new(1, 2).unwrap();
    let access = Access::root();
    for (query, expected) in [
        ("2^3", 8.0),
        ("ln(2)", 2.0_f64.ln()),
        ("exp(0)", 1.0),
        ("log2(8)", 3.0),
        ("log10(100)", 2.0),
    ] {
        let vector = access
            .instant(&parse(query).unwrap(), &input, 0, 1_000)
            .unwrap();
        assert_eq!(vector.number(0), Some(expected.to_bits()), "{query}");
    }
}

#[test]
fn regex_bounds_and_parser_forms_fail_loudly() {
    let re = compile("^(west|east)-[0-9]+$").unwrap();
    assert!(is_match(&re, "west-42").unwrap());
    assert!(!is_match(&re, "north-42").unwrap());
    assert!(compile(&"a".repeat(513)).is_err());
    assert!(compile("[[:alpha:]]+").is_err());
    for query in [
        "up{pod=~\"x|z\"}",
        "rate(requests[30s])",
        "sum by (job)(up)",
        "up / on(job) group_left(zone) limit",
        "{job=\"api\"}",
    ] {
        let expression = parse(query).unwrap_or_else(|error| panic!("{query}: {error:?}"));
        assert!(expression.node_count() <= 64);
        assert!(expression.depth() <= 32);
    }
}

#[test]
fn parser_rejects_unary_plus_ranges_and_invalid_group_left() {
    for query in [
        "+requests[5m]",
        "rate(+requests[5m])",
        "up group_left",
        "up + group_left(zone)",
        "up / on(job) group_left(__name__) down",
    ] {
        assert!(parse(query).is_err(), "accepted invalid query {query}");
    }
    assert!(parse("up / ignoring(instance) group_left(zone) down").is_ok());
}

#[test]
fn selector_predicate_limit_counts_name_matcher() {
    let mut query = String::from("{__name__=\"up\"");
    for index in 0..32 {
        query.push_str(&format!(",label{index}=\"v\""));
    }
    query.push('}');
    assert!(matches!(parse(&query), Err(QueryError::Limit)));
}

fn counter_input() -> Input {
    let mut input = Input::new(1, 2).unwrap();
    let mut requests = series("tenant/a", false, "requests", 0).unwrap();
    requests.label("job", "api").unwrap();
    for (at, value, start) in [
        (0, 100.0_f64, Some(0)),
        (10_000, 110.0, Some(0)),
        (20_000, 3.0, Some(20_000)),
        (30_000, 13.0, Some(20_000)),
    ] {
        requests.counter(at, value.to_bits(), start).unwrap();
    }
    input.add(requests).unwrap();
    input
}

#[test]
fn otlp_explicit_histogram_flows_through_ring_into_promql() {
    let request = br#"{"resourceMetrics":[{"scopeMetrics":[{"scope":{"name":"meter","version":"1"},"metrics":[{"name":"latency","histogram":{"aggregationTemporality":1,"dataPoints":[{"startTimeUnixNano":"1000000000000000","timeUnixNano":"1000000000000000","count":"3","sum":4,"bucketCounts":[1,1,1],"explicitBounds":[1,2]},{"startTimeUnixNano":"1000000000000000","timeUnixNano":"1000005000000000","count":"5","sum":8,"bucketCounts":[2,2,1],"explicitBounds":[1,2]}]}}]}]}]}"#;
    let principal = OtlpPrincipal::scoped("tenant", OtlpRole::Tenant, "tenant/app").unwrap();
    let export =
        metrics_otlp::decode_json(request, &principal, OtlpRunId::new(1).unwrap(), 1).unwrap();
    assert_eq!(export.rejected_data_points(), 0);

    let limits = Limits::new(LimitsConfig::new(16_000_000, 128, 128, 16)).unwrap();
    let now = 1_000_000_000u64;
    let mut ring = HotRing::new(
        limits,
        new_seed(0x1020_3040, 0x5060_7080).unwrap(),
        CollectorTime::new(now + 10_000),
    )
    .unwrap();
    let source = Source::new(1, Grant::root(), PrincipalRole::System, Labels::empty());
    for index in 0..export.batch_count() {
        let batch = Batch::decode(&export.encode_batch(index).unwrap()).unwrap();
        let outcome = ring.ingest(CollectorTime::new(now + 10_000), &source, &batch);
        assert!(
            matches!(outcome, IngestOutcome::Committed(_)),
            "ingest outcome {outcome:?}"
        );
    }

    let mut input = Input::new(1, 2).unwrap();
    let mut key = ring.next_series(None);
    while let Some(series_key) = key {
        let name = ring.series_name(series_key).unwrap();
        if name.ends_with("_bucket") {
            let mut item = series(ring.series_scope(series_key).unwrap(), false, name, 0).unwrap();
            for label in 0..ring.series_label_count(series_key).unwrap() {
                item.label(
                    ring.series_label_key(series_key, label).unwrap(),
                    ring.series_label_value(series_key, label).unwrap(),
                )
                .unwrap();
            }
            let mut cumulative = 0.0;
            for point in 0..ring.series_point_count(series_key).unwrap() {
                let Some(CounterValue::Float(value)) = ring.point_counter(series_key, point) else {
                    panic!("bucket is not a float counter");
                };
                cumulative += value.get();
                item.counter(
                    ring.point_timestamp_ms(series_key, point).unwrap(),
                    cumulative.to_bits(),
                    ring.point_start_ms(series_key, point),
                )
                .unwrap();
            }
            input.add(item).unwrap();
        }
        key = ring.next_series(Some(series_key));
    }

    let query = parse("histogram_quantile(0.99, sum by (le) (rate(latency_bucket[5m])))").unwrap();
    let result = Access::root()
        .instant(&query, &input, 1_000_005_000, 300_000)
        .unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result.number(0), Some(2.0_f64.to_bits()));
}

fn classic_input(rows: &[(&str, &str, &str, f64)]) -> Input {
    let mut input = Input::new(1, 2).unwrap();
    for (name, group, le, value) in rows {
        let mut item = series("tenant/a", false, name, 0).unwrap();
        if !group.is_empty() {
            item.label("job", group).unwrap();
        }
        item.label("le", le).unwrap();
        item.gauge(0, value.to_bits()).unwrap();
        input.add(item).unwrap();
    }
    input
}

#[test]
fn classic_quantile_drops_idle_groups_and_missing_inf_without_quality() {
    let input = classic_input(&[
        ("idle_bucket", "idle", "1", 0.0),
        ("idle_bucket", "idle", "2", 0.0),
        ("idle_bucket", "idle", "+Inf", 0.0),
        ("idle_bucket", "busy", "1", 2.0),
        ("idle_bucket", "busy", "2", 4.0),
        ("idle_bucket", "busy", "+Inf", 6.0),
        ("missing_bucket", "", "1", 1.0),
        ("missing_bucket", "", "2", 2.0),
    ]);
    let out = Access::root()
        .instant(
            &parse("histogram_quantile(0.5, idle_bucket)").unwrap(),
            &input,
            0,
            1,
        )
        .unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out.number(0), Some(1.5_f64.to_bits()));
    assert_eq!(out.flags(), 0);
    let missing = Access::root()
        .instant(
            &parse("histogram_quantile(0.5, missing_bucket)").unwrap(),
            &input,
            0,
            1,
        )
        .unwrap();
    assert_eq!((missing.len(), missing.flags()), (0, 0));
}

#[test]
fn classic_quantile_accepts_inf_spellings_and_marks_zero_rank_empty_bucket() {
    let input = classic_input(&[
        ("spelled_bucket", "", "1", 0.0),
        ("spelled_bucket", "", "2", 1.0),
        ("spelled_bucket", "", "Inf", 1.0),
    ]);
    let out = Access::root()
        .instant(
            &parse("histogram_quantile(0, spelled_bucket)").unwrap(),
            &input,
            0,
            1,
        )
        .unwrap();
    assert_eq!(out.len(), 0);
    assert_ne!(out.flags() & 2, 0);

    let input = classic_input(&[
        ("spelled_bucket", "", "1", 0.0),
        ("spelled_bucket", "", "2", 1.0),
        ("spelled_bucket", "", "+inf", 1.0),
        ("spelled_bucket", "long", "1", 1.0),
        ("spelled_bucket", "long", "+iNfiNiTy", 1.0),
    ]);
    let out = Access::root()
        .instant(
            &parse("histogram_quantile(0.5, spelled_bucket)").unwrap(),
            &input,
            0,
            1,
        )
        .unwrap();
    assert_eq!(out.len(), 2);
}

#[test]
fn positive_quantile_underflow_is_reported() {
    let tiny = f64::from_bits(1);
    let input = classic_input(&[
        ("tiny_bucket", "positive", "1", 0.0),
        ("tiny_bucket", "positive", "2", tiny),
        ("tiny_bucket", "positive", "+INF", tiny),
        ("tiny_bucket", "zero", "0", 0.0),
        ("tiny_bucket", "zero", "2", tiny),
        ("tiny_bucket", "zero", "+INF", tiny),
    ]);
    let out = Access::root()
        .instant(
            &parse("histogram_quantile(0.5, tiny_bucket)").unwrap(),
            &input,
            0,
            1,
        )
        .unwrap();
    assert_eq!(out.len(), 0);
    assert_ne!(out.flags() & 2, 0);
}

#[test]
fn classic_quantile_fits_a_full_hour_of_routes() {
    // Scan 1,024 series. Charging 64 comparisons per bucket
    // consumes nearly all MAX_WORK before scanning any of the labels.
    let mut input = Input::new(1, 2).unwrap();
    for route in 0..64 {
        for bucket in (1..=16).rev() {
            let mut item = series("tenant/a", false, "latency_bucket", 0).unwrap();
            let upper = if bucket == 16 {
                "inf".to_string()
            } else {
                bucket.to_string()
            };
            item.label("le", &upper).unwrap();
            item.label("route", &format!("/{route:02}")).unwrap();
            item.gauge(0, f64::from(bucket).to_bits()).unwrap();
            input.add(item).unwrap();
        }
    }
    let query = parse("histogram_quantile(0.5, latency_bucket)").unwrap();
    let out = Access::root()
        .range(&query, &input, 0, 3_600_000, 15_000, 3_600_001)
        .unwrap();
    assert_eq!(out.len(), 64 * 241);
    for at in 0..out.len() {
        assert_eq!(out.number(at), Some(8f64.to_bits()));
    }
}

#[test]
fn mixed_sum_is_input_order_independent() {
    fn run(histogram_first: bool) -> (usize, u8) {
        let mut input = Input::new(1, 2).unwrap();
        let mut number = series("tenant/a", false, "mixed_number", 0).unwrap();
        number.gauge(0, 1.0_f64.to_bits()).unwrap();
        let mut native = series("tenant/a", false, "mixed_histogram", 0).unwrap();
        native.histogram(0, histogram(1)).unwrap();
        if histogram_first {
            input.add(native).unwrap();
            input.add(number).unwrap();
        } else {
            input.add(number).unwrap();
            input.add(native).unwrap();
        }
        let out = Access::root()
            .instant(
                &parse("sum({__name__=~\"mixed_.*\"})").unwrap(),
                &input,
                0,
                1,
            )
            .unwrap();
        (out.len(), out.flags())
    }
    assert_eq!(run(false), run(true));
}

#[test]
fn unary_plus_preserves_names_and_histograms() {
    let mut input = Input::new(1, 2).unwrap();
    let mut gauge = series("tenant/a", false, "up", 0).unwrap();
    gauge.gauge(0, 1.0_f64.to_bits()).unwrap();
    input.add(gauge).unwrap();
    let out = Access::root()
        .instant(&parse("+up").unwrap(), &input, 0, 1)
        .unwrap();
    assert_eq!(out.label_at(0, "__name__"), Some("up"));
    assert_eq!(out.number(0), Some(1.0_f64.to_bits()));
}

#[test]
fn negative_classic_buckets_are_excluded() {
    let input = classic_input(&[
        ("negative_bucket", "", "1", -1.0),
        ("negative_bucket", "", "2", 5.0),
        ("negative_bucket", "", "+Inf", 10.0),
    ]);
    let out = Access::root()
        .instant(
            &parse("histogram_quantile(0.5, negative_bucket)").unwrap(),
            &input,
            0,
            1,
        )
        .unwrap();
    assert_eq!(out.len(), 0);
    assert_ne!(out.flags() & 2, 0);
}

#[test]
fn overflow_and_skipped_histogram_remain_a_usable_empty_result() {
    let mut input = Input::new(1, 2).unwrap();
    let mut zero = series("tenant/a", false, "zero", 0).unwrap();
    zero.gauge(0, 0.0_f64.to_bits()).unwrap();
    input.add(zero).unwrap();
    let mut histogram_series = series("tenant/a", false, "zero_histogram", 0).unwrap();
    histogram_series.histogram(0, histogram(1)).unwrap();
    input.add(histogram_series).unwrap();
    let out = Access::root()
        .instant(&parse("1 / {__name__=~\"zero.*\"}").unwrap(), &input, 0, 1)
        .unwrap();
    assert_eq!(out.len(), 0);
    assert_ne!(out.flags() & 2, 0);
    assert_ne!(out.flags() & TYPE_MISMATCH_SKIPPED, 0);
}

#[test]
fn duplicate_kind_mask_rejects_repeated_kinds_per_key() {
    let mut input = Input::new(1, 2).unwrap();
    for (scope, kind) in [
        ("tenant/a", 1u8),
        ("tenant/a", 2),
        ("tenant/b", 1),
        ("tenant/b", 2),
        ("tenant/b", 2),
    ] {
        let mut item = series(scope, false, "same", 0).unwrap();
        if kind == 1 {
            item.counter(0, 1.0_f64.to_bits(), Some(0)).unwrap();
        } else {
            item.gauge(0, 1.0_f64.to_bits()).unwrap();
        }
        input.add(item).unwrap();
    }
    assert!(matches!(
        Access::root().instant(&parse("same").unwrap(), &input, 0, 1),
        Err(QueryError::Invalid)
    ));
}

#[test]
fn count_mixed_kinds_and_sum_overflow_report_quality() {
    let mut input = Input::new(1, 2).unwrap();
    let mut gauge = series("tenant/a", false, "mixed_count", 0).unwrap();
    gauge.gauge(0, 1.0_f64.to_bits()).unwrap();
    input.add(gauge).unwrap();
    let mut hist = series("tenant/a", false, "mixed_count_hist", 0).unwrap();
    hist.histogram(0, histogram(1)).unwrap();
    input.add(hist).unwrap();
    assert_eq!(
        Access::root()
            .instant(
                &parse("count({__name__=~\"mixed_count.*\"})").unwrap(),
                &input,
                0,
                1,
            )
            .unwrap()
            .number(0),
        Some(2.0_f64.to_bits())
    );
    let mut overflow = Input::new(1, 2).unwrap();
    for name in ["overflow_a", "overflow_b"] {
        let mut item = series("tenant/a", false, name, 0).unwrap();
        item.gauge(0, 1e308_f64.to_bits()).unwrap();
        overflow.add(item).unwrap();
    }
    let out = Access::root()
        .instant(
            &parse("sum({__name__=~\"overflow_.*\"})").unwrap(),
            &overflow,
            0,
            1,
        )
        .unwrap();
    assert_eq!(out.len(), 0);
    assert_ne!(out.flags() & 2, 0);
}

#[test]
fn classic_quantile_mixed_native_and_invalid_bounds_preserves_quality() {
    let mut input = classic_input(&[
        ("mixed_bucket", "", "1", 1.0),
        ("mixed_bucket", "", "2", 2.0),
        ("mixed_bucket", "", "+Inf", 3.0),
        ("mixed_bucket", "", "invalid", 1.0),
    ]);
    let mut native = series("tenant/a", false, "mixed_bucket", 0).unwrap();
    let mut h = histogram(3);
    observed(&mut h, 1.0, 2);
    native.histogram(0, h).unwrap();
    input.add(native).unwrap();
    let out = Access::root()
        .instant(
            &parse("histogram_quantile(0.5, mixed_bucket)").unwrap(),
            &input,
            0,
            1,
        )
        .unwrap();
    assert_eq!(out.len(), 0);
    assert_eq!(out.flags(), TYPE_MISMATCH_SKIPPED);
}

#[test]
fn classic_quantile_count_overflow_is_excluded() {
    let input = classic_input(&[
        ("overflow_bucket", "", "1", f64::MAX),
        ("overflow_bucket", "", "1.0", f64::MAX),
        ("overflow_bucket", "", "+Inf", f64::MAX),
    ]);
    let out = Access::root()
        .instant(
            &parse("histogram_quantile(0.5, overflow_bucket)").unwrap(),
            &input,
            0,
            1,
        )
        .unwrap();
    assert_eq!((out.len(), out.flags()), (0, 2));
}

#[test]
fn counters_resets_staleness_and_histogram_kinds_are_explicit() {
    let access = Access::root();
    let input = counter_input();
    let rate = access
        .instant(
            &parse("rate(requests[30s])").unwrap(),
            &input,
            30_000,
            30_000,
        )
        .unwrap();
    assert_eq!(rate.number(0), Some(0.65_f64.to_bits()));
    let increase = access
        .instant(
            &parse("increase(requests[30s])").unwrap(),
            &input,
            30_000,
            30_000,
        )
        .unwrap();
    assert_eq!(increase.number(0), Some(19.5_f64.to_bits()));

    let mut mixed = Input::new(1, 2).unwrap();
    let mut wrong = series("tenant/b", false, "requests", 0).unwrap();
    wrong.gauge(30_000, 1.0_f64.to_bits()).unwrap();
    mixed.add(wrong).unwrap();
    assert!(matches!(
        access.instant(
            &parse("rate(requests[30s])").unwrap(),
            &mixed,
            30_000,
            30_000
        ),
        Err(QueryError::TypeMismatch)
    ));

    let mut stale = Input::new(1, 2).unwrap();
    let mut up = series("tenant/c", false, "up", 0).unwrap();
    up.gauge(0, 1.0_f64.to_bits()).unwrap();
    up.gauge(10_000, 3.0_f64.to_bits()).unwrap();
    up.end(20_000).unwrap();
    stale.add(up).unwrap();
    let vector = access
        .instant(
            &parse("avg_over_time(up[30s])").unwrap(),
            &stale,
            20_000,
            30_000,
        )
        .unwrap();
    assert_eq!(vector.number(0), Some(2.0_f64.to_bits()));

    // An end marker ends an instant series but not the samples before it in a range.
    let instant = access
        .instant(&parse("up").unwrap(), &stale, 20_000, 30_000)
        .unwrap();
    assert_eq!(instant.len(), 0);
    let mut ended = Input::new(1, 2).unwrap();
    let mut requests = series("tenant/d", false, "requests", 0).unwrap();
    requests
        .counter(10_000, 1.0_f64.to_bits(), Some(0))
        .unwrap();
    requests
        .counter(20_000, 3.0_f64.to_bits(), Some(0))
        .unwrap();
    requests.end(30_000).unwrap();
    ended.add(requests).unwrap();
    let irate = access
        .instant(
            &parse("irate(requests[30s])").unwrap(),
            &ended,
            30_000,
            30_000,
        )
        .unwrap();
    assert_eq!(irate.number(0), Some(0.2_f64.to_bits()));
}

#[test]
fn joins_grants_and_quality_flags_are_contained() {
    let mut input = Input::new(1, 2).unwrap();
    let mut up_a = series("tenant/a", false, "up", 0).unwrap();
    up_a.label("job", "api").unwrap();
    up_a.label("pod", "a").unwrap();
    up_a.gauge(30_000, 2.0_f64.to_bits()).unwrap();
    let mut up_b = series("tenant/a", false, "up", 0).unwrap();
    up_b.label("job", "api").unwrap();
    up_b.label("pod", "b").unwrap();
    up_b.gauge(30_000, 1.0_f64.to_bits()).unwrap();
    let mut limit = series("tenant/a", false, "limit", 0).unwrap();
    limit.label("job", "api").unwrap();
    limit.label("zone", "west").unwrap();
    limit.gauge(30_000, 2.0_f64.to_bits()).unwrap();
    input.add(up_a).unwrap();
    input.add(up_b).unwrap();
    input.add(limit).unwrap();
    let access = Access::root();
    let joined = access
        .instant(
            &parse("up / on(job) group_left(zone) limit").unwrap(),
            &input,
            30_000,
            30_000,
        )
        .unwrap();
    assert_eq!(joined.len(), 2);
    assert_eq!(joined.label_at(0, "zone"), Some("west"));

    let scoped = Access::prefix("tenant/a", ScopeKind::Exact, "tenant/a").unwrap();
    assert!(scoped.lower(&parse("up").unwrap(), 0).is_ok());
    assert!(Access::prefix("tenant/a", ScopeKind::Exact, "tenant/b").is_err());

    let mut typed = Input::new(1, 2).unwrap();
    let mut counter = series("tenant/a", false, "mixed", 0).unwrap();
    counter.counter(30_000, 3.0_f64.to_bits(), Some(0)).unwrap();
    counter.counter(40_000, 4.0_f64.to_bits(), Some(0)).unwrap();
    let mut gauge = series("tenant/a", false, "mixed", TYPE_MISMATCH_SKIPPED).unwrap();
    gauge.gauge(40_000, 5.0_f64.to_bits()).unwrap();
    typed.add(counter).unwrap();
    typed.add(gauge).unwrap();
    let out = access
        .instant(&parse("rate(mixed[10s])").unwrap(), &typed, 40_000, 30_000)
        .unwrap();
    assert_eq!(out.flags() & TYPE_MISMATCH_SKIPPED, TYPE_MISMATCH_SKIPPED);
}

fn observed(histogram: &mut ExpHistogram, value: f64, weight: u64) {
    histogram
        .observe(Finite::from_bits(value.to_bits()).unwrap(), weight)
        .unwrap();
}

fn histogram(scale: i8) -> ExpHistogram {
    ExpHistogram::new(Scale::new(scale).unwrap(), BucketLimit::new(160).unwrap())
}

/// Counts of `{{schema:S count:N sum:X buckets:[..] offset:O}}`, a cumulative Prometheus histogram.
struct Native {
    schema: i8,
    count: u64,
    sum: f64,
    offset: i32,
    buckets: Vec<u64>,
}

impl Native {
    fn parse(text: &str) -> Native {
        let mut native = Native {
            schema: 0,
            count: 0,
            sum: 0.0,
            offset: 0,
            buckets: Vec::new(),
        };
        let (head, tail) = text.split_once("buckets:[").expect("buckets");
        let (buckets, tail) = tail.split_once(']').expect("closed buckets");
        native.buckets = buckets.split(' ').map(|n| n.parse().unwrap()).collect();
        for field in head.split_whitespace().chain(tail.split_whitespace()) {
            match field.split_once(':').expect("field") {
                ("schema", v) => native.schema = v.parse().unwrap(),
                ("count", v) => native.count = v.parse().unwrap(),
                ("sum", v) => native.sum = v.parse().unwrap(),
                ("offset", v) => native.offset = v.parse().unwrap(),
                _ => panic!("unknown histogram field {field}"),
            }
        }
        assert_eq!(native.buckets.iter().sum::<u64>(), native.count);
        native
    }

    /// The increase since `previous`, which is what a stored histogram point holds.
    fn since(&self, previous: Option<&Native>) -> ExpHistogram {
        let mut out = histogram(self.schema);
        let growth = 2f64.powi(-i32::from(self.schema)).exp2();
        for (at, count) in self.buckets.iter().enumerate() {
            let value = if self.buckets.len() == 1 {
                self.sum / self.count as f64
            } else {
                growth.powf(f64::from(self.offset) + at as f64 - 0.5)
            };
            let bucket = value.log(growth).ceil() as i32;
            assert_eq!(
                bucket,
                self.offset + at as i32,
                "observation is outside its bucket"
            );
            observed(
                &mut out,
                value,
                count - previous.map_or(0, |p| p.buckets[at]),
            );
        }
        out
    }
}

fn labels(text: &str) -> (&str, Vec<(&str, &str)>) {
    let (name, rest) = text.split_once('{').unwrap_or((text, "}"));
    let body = rest.strip_suffix('}').expect("closed labels");
    let pairs = body.split(',').filter(|p| !p.is_empty()).map(|pair| {
        let (key, value) = pair.split_once('=').expect("label");
        (key, value.trim_matches('"'))
    });
    (name, pairs.collect())
}

fn load(selector: &str, values: &str) -> Series {
    let (name, pairs) = labels(selector);
    let mut out = series("tenant/a", false, name, 0).unwrap();
    for (key, value) in pairs {
        out.label(key, value).unwrap();
    }
    let mut at = 0;
    let mut previous = None;
    if values.starts_with("{{") {
        for text in values
            .trim_start_matches("{{")
            .trim_end_matches("}}")
            .split("}} {{")
        {
            let next = Native::parse(text);
            out.histogram(at, next.since(previous.as_ref())).unwrap();
            previous = Some(next);
            at += 10_000;
        }
        return out;
    }
    for text in values.split(' ') {
        if text == "stale" {
            out.end(at).unwrap();
        } else {
            let bits = text.parse::<f64>().unwrap().to_bits();
            if name == "requests" || name.ends_with("_bucket") {
                out.counter(at, bits, None).unwrap()
            } else {
                out.gauge(at, bits).unwrap()
            }
        }
        at += 10_000;
    }
    out
}

/// The answers in the fixture are Prometheus's, because `promtool test rules` replays the same file.
/// Any line this does not understand panics, so a case cannot be skipped silently.
#[test]
fn matches_prometheus_reference_vectors() {
    let quoted = |text: &str| {
        text.strip_prefix('\'')
            .unwrap()
            .strip_suffix('\'')
            .unwrap()
            .to_owned()
    };
    let mut input = Input::new(1, 2).unwrap();
    let mut pending = String::new();
    let mut cases: Vec<(String, u64, Vec<(String, f64)>)> = Vec::new();
    for line in include_str!("metrics_promql.yml").lines() {
        let line = line.trim_start().trim_start_matches("- ");
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once(':').expect("key");
        let value = value.trim();
        match key {
            "evaluation_interval" | "interval" => assert_eq!(value, "10s"),
            "tests" | "input_series" | "promql_expr_test" | "exp_samples" => assert_eq!(value, ""),
            "series" | "labels" => pending = quoted(value),
            "values" => input.add(load(&pending, &quoted(value))).unwrap(),
            "expr" => cases.push((quoted(value), 0, Vec::new())),
            "eval_time" => {
                cases.last_mut().unwrap().1 =
                    value.strip_suffix('s').unwrap().parse::<u64>().unwrap() * 1000
            }
            "value" => cases
                .last_mut()
                .unwrap()
                .2
                .push((pending.clone(), value.parse().unwrap())),
            _ => panic!("unknown fixture line {line}"),
        }
    }
    assert_eq!(cases.len(), 55);
    for (query, at, expected) in &cases {
        // Reading a histogram's count or sum is this crate's binding, not a query function.
        let call = |name: &str| query.strip_prefix(name).and_then(|q| q.strip_suffix(')'));
        let (inner, read): (&str, fn(&Answer, usize) -> Option<u64>) =
            if let Some(q) = call("histogram_count(") {
                (q, Answer::histogram_count)
            } else if let Some(q) = call("histogram_sum(") {
                (q, Answer::histogram_sum)
            } else {
                (query, Answer::number)
            };
        let got = Access::root()
            .instant(&parse(inner).unwrap(), &input, *at, 300_000)
            .unwrap_or_else(|e| panic!("{query}: {e:?}"));
        let expected = expected
            .iter()
            .filter(|(_, value)| !value.is_nan())
            .collect::<Vec<_>>();
        assert_eq!(got.len(), expected.len(), "{query}");
        // Interpolation inside a bucket differs, so quantiles agree within the bucket's width.
        let slack = if query.contains("classic_") {
            1.0 + 1e-15
        } else {
            match (
                query.starts_with("histogram_quantile("),
                query.contains("latency"),
            ) {
                (false, _) => 1.0 + 1e-15,
                (true, true) => 2.0,
                (true, false) => 2f64.powf(0.125),
            }
        };
        for (text, want) in expected {
            let (name, pairs) = labels(text);
            let mut full = pairs;
            full.push(("__name__", name));
            let row = (0..got.len())
                .find(|row| {
                    ["__name__", "job", "pod", "zone"].iter().all(|key| {
                        let want = full.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v);
                        got.label_at(*row, key) == Some(want)
                    })
                })
                .unwrap_or_else(|| panic!("{query}: no sample {text}"));
            let value = f64::from_bits(read(&got, row).unwrap());
            let near = value == *want || (value / want <= slack && want / value <= slack);
            assert!(
                near,
                "{query}: {text} is {value}, but Prometheus says {want}"
            );
        }
    }
}

#[test]
fn histogram_rate_is_per_second() {
    let mut input = Input::new(1, 2).unwrap();
    for (name, job) in [("latency", "a"), ("other", "b")] {
        let mut item = series("tenant/a", false, name, 0).unwrap();
        item.label("job", job).unwrap();
        for at in [10_000, 20_000, 30_000] {
            let mut h = histogram(3);
            observed(&mut h, 1.5, 4);
            item.histogram(at, h).unwrap();
        }
        input.add(item).unwrap();
    }
    let at = |query: &str| Access::root().instant(&parse(query).unwrap(), &input, 30_000, 30_000);
    let read = |query: &str| {
        let out = at(query).unwrap();
        (
            out.histogram_count(0).map(f64::from_bits),
            out.histogram_sum(0).map(f64::from_bits),
        )
    };
    assert_eq!(read("increase(latency[30s])"), (Some(12.0), Some(18.0)));
    assert_eq!(read("rate(latency[30s])"), (Some(0.4), Some(0.6)));
    assert_eq!(read("rate(latency[60s])"), (Some(0.2), Some(0.3)));
    assert_eq!(read("sum(rate(latency[30s]))"), (Some(0.4), Some(0.6)));
    assert_eq!(
        read("sum(rate(latency[30s]) or rate(other[30s]))"),
        (Some(0.8), Some(1.2))
    );
    // Counts over different windows have no exact integer sum, so it is refused.
    assert!(matches!(
        at("sum(rate(latency[30s]) or rate(other[60s]))"),
        Err(QueryError::Unsupported)
    ));
}

#[test]
fn overflow_outside_the_grant_is_never_reported() {
    const OVERFLOW_EXCLUDED: u8 = 2;
    let folded_name = |overflow_scope: &str, name: &str, access: &Access, query: &str| {
        let mut input = Input::new(1, 2).unwrap();
        let mut up = series("tenant/a", false, "up", 0).unwrap();
        up.label("job", "api").unwrap();
        up.gauge(30_000, 1.0_f64.to_bits()).unwrap();
        input.add(up).unwrap();
        let mut folded = series(overflow_scope, true, name, 0).unwrap();
        folded.gauge(30_000, 5.0_f64.to_bits()).unwrap();
        input.add(folded).unwrap();
        let out = access
            .instant(&parse(query).unwrap(), &input, 30_000, 30_000)
            .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out.number(0), Some(1.0_f64.to_bits()));
        out.flags()
    };
    let flags = |scope: &str, access: &Access, query: &str| folded_name(scope, "up", access, query);
    let tenant = Access::prefix("tenant/a", ScopeKind::Exact, "tenant/a").unwrap();
    let query = "up{job=\"api\"}";
    // Another tenant, the parent, a sibling with a shared text prefix, and the root.
    for scope in ["tenant/b", "tenant", "tenant/ab", ""] {
        assert_eq!(
            flags(scope, &tenant, query),
            0,
            "leaked overflow of {scope:?}"
        );
    }
    assert_eq!(flags("tenant/a", &tenant, query), OVERFLOW_EXCLUDED);

    // A wider grant sees overflow in the queried scope or above it, but not beside it.
    let wide = Access::prefix("tenant", ScopeKind::Exact, "tenant/a").unwrap();
    assert_eq!(flags("tenant/a", &wide, query), OVERFLOW_EXCLUDED);
    assert_eq!(flags("tenant", &wide, query), OVERFLOW_EXCLUDED);
    assert_eq!(flags("tenant/b", &wide, query), 0);
    assert_eq!(flags("", &wide, query), 0);
    assert_eq!(flags("", &Access::root(), query), OVERFLOW_EXCLUDED);

    // Overflow of a metric that was not queried says nothing about this one.
    assert_eq!(folded_name("tenant/a", "down", &tenant, query), 0);
    assert_eq!(
        folded_name(
            "tenant/a",
            "down",
            &tenant,
            "{__name__=~\"u.\",job=\"api\"}"
        ),
        0
    );
}

/// One of each kind of series, for queries that only have to end well.
fn varied_input() -> Input {
    let mut input = counter_input();
    for (name, job, pod, value) in [
        ("up", "api", "a", 2.0_f64),
        ("up", "api", "b", 1.0),
        ("limit", "api", "", 4.0),
    ] {
        let mut item = series("tenant/a", false, name, 0).unwrap();
        item.label("job", job).unwrap();
        if pod.is_empty() {
            item.label("zone", "west").unwrap();
        } else {
            item.label("pod", pod).unwrap();
        }
        for at in [10_000, 20_000, 30_000] {
            item.gauge(at, value.to_bits()).unwrap();
        }
        input.add(item).unwrap();
    }
    let mut latency = series("tenant/a", false, "latency", 0).unwrap();
    for at in [10_000, 20_000, 30_000] {
        let mut points = histogram(3);
        observed(&mut points, 1.5, 4);
        observed(&mut points, 9.0, 2);
        latency.histogram(at, points).unwrap();
    }
    input.add(latency).unwrap();
    for (le, count) in [("1", 1.0_f64), ("2", 2.0), ("+Inf", 3.0)] {
        let mut bucket = series("tenant/a", false, "classic_budget_bucket", 0).unwrap();
        bucket.label("le", le).unwrap();
        bucket.counter(30_000, count.to_bits(), Some(0)).unwrap();
        input.add(bucket).unwrap();
    }
    input
}

const QUERIES: &[&str] = &[
    "sum by (job) (rate(requests{job=\"api\"}[30s]))",
    "increase(requests{job!=\"x\"}[1m]) * 2 ^ 3 % 5",
    "irate(requests[30s]) or absent(up{pod=\"z\"})",
    "up{pod=~\"(a|b)+[0-9]*\", job=~\"ap.\"} / on(job) group_left(zone) limit",
    "topk by (job) (1, max_over_time(up{pod=~\"a|b\"}[30s]))",
    "avg(min_over_time(up[20s])) - count(avg_over_time(up[20s]))",
    "histogram_quantile(0.9, sum(rate(latency[30s])))",
    "histogram_quantile(0.5, classic_budget_bucket)",
    "sum(latency) unless up{pod!~\"a.*\"}",
    "-ln(up) + on() group_left() (exp(limit) * on() abs(log2(limit) - log10(limit)))",
    "{__name__=~\"up|limit\", job=\"api\"} and ignoring(pod, zone) limit",
];

/// Everything a caller can read from an answer.
fn rows(out: &Answer) -> Vec<String> {
    let mut rows = vec![format!("{} {}", out.flags(), out.is_scalar())];
    rows.extend((0..out.len()).map(|row| {
        let labels = ["__name__", "job", "pod", "zone"].map(|key| out.label_at(row, key));
        format!(
            "{:?} {labels:?} {:?} {:?} {:?}",
            out.timestamp(row),
            out.number(row),
            out.histogram_count(row),
            out.histogram_sum(row)
        )
    }));
    rows
}

#[test]
fn refused_allocations_fail_whole_and_leak_nothing() {
    let refused = |error: &QueryError| *error == QueryError::Allocation;
    let input = varied_input();
    let tenant = Access::prefix("tenant", ScopeKind::Recursive, "tenant/a").unwrap();
    alloc::sweep(
        "access",
        || (),
        || (),
        |_, _| Access::prefix("tenant", ScopeKind::Recursive, "tenant/a"),
        refused,
        |_, access| access.map(|it| it.lower(&parse("up").unwrap(), 0).is_ok()),
    );
    for pattern in ["(west|east)-[0-9]+x?", "a*b\\.[^c-e]"] {
        alloc::sweep(
            "compile",
            || (),
            || (),
            |_, _| compile(pattern),
            refused,
            |_, machine| machine.map(|it| is_match(&it, "west-42").unwrap()),
        );
    }
    alloc::sweep(
        "series",
        || (),
        || (),
        |_, _| {
            let mut item = series("tenant/a", false, "up", 0)?;
            item.label("job", "api")?;
            item.gauge(1, 0)?;
            let mut input = Input::new(1, 2).unwrap();
            input.add(item)?;
            Ok(input)
        },
        refused,
        |_, input: Option<Input>| input.is_some(),
    );
    for query in QUERIES {
        alloc::sweep(
            "parse",
            || (),
            || (),
            |_, _| parse(query),
            refused,
            |_, it| it.map(|it| (it.node_count(), it.depth())),
        );
        let expression = parse(query).unwrap();
        for access in [&tenant, &Access::root()] {
            alloc::sweep(
                "instant",
                || (),
                || (),
                |_, _| access.instant(&expression, &input, 30_000, 30_000),
                refused,
                |_, out| out.map(|it| rows(&it)),
            );
        }
        alloc::sweep(
            "range",
            || (),
            || (),
            |_, _| tenant.range(&expression, &input, 0, 60_000, 10_000, 30_000),
            refused,
            |_, out| out.map(|it| rows(&it)),
        );
    }
    let expression = parse("histogram_quantile(0.5, classic_budget_bucket)").unwrap();
    alloc::sweep(
        "classic_quantile",
        || (),
        || (),
        |_, _| Access::root().instant(&expression, &input, 30_000, 30_000),
        refused,
        |_, out| out.map(|it| rows(&it)),
    );
    let up = parse(QUERIES[3]).unwrap();
    alloc::sweep(
        "lower",
        || (),
        || (),
        |_, _| encode(&tenant.lower(&up, 0)?),
        refused,
        |_, bytes| bytes,
    );
}

#[test]
fn mutated_queries_stay_bounded() {
    let input = varied_input();
    let tenant = Access::prefix("tenant", ScopeKind::Recursive, "tenant/a").unwrap();
    let mut accepted = 0;
    fuzz::cases("promql queries", 3000, |rng| {
        let golden = *rng.pick(QUERIES);
        let text = fuzz::mutate_text(rng, golden);
        let Ok(expression) = PARSE_HEAP.check(text.len(), || parse(&text)) else {
            return;
        };
        assert!(expression.node_count() <= 64 && expression.depth() <= 32);
        let out = tenant.instant(&expression, &input, 30_000, 30_000);
        let again = tenant.instant(&expression, &input, 30_000, 30_000);
        match (out, again) {
            (Ok(a), Ok(b)) => {
                accepted += 1;
                assert_eq!(rows(&a), rows(&b), "{text}");
            }
            (Err(a), Err(b)) => assert!(a == b && a != QueryError::Allocation, "{text}: {a:?}"),
            _ => panic!("{text}: two different answers"),
        }
    });
    if std::env::var_os("METRICS_FUZZ_SEED").is_none() {
        assert!(accepted > 0, "no mutated query was evaluated");
    }
}

#[test]
fn classic_quantile_work_budget_is_bounded() {
    let mut input = Input::new(1, 2).unwrap();
    for group in 0..341 {
        let value = format!("{group:03}");
        for (le, count) in [("1", 1.0_f64), ("2", 2.0), ("+Inf", 3.0)] {
            let mut item = series("tenant/a", false, "budget_bucket", 0).unwrap();
            for label in 0..61 {
                item.label(&format!("label_{label:02}"), &"v".repeat(500))
                    .unwrap();
            }
            item.label("group", &value).unwrap();
            item.label("le", le).unwrap();
            item.gauge(0, count.to_bits()).unwrap();
            input.add(item).unwrap();
        }
    }
    let control = Access::root().instant(&parse("budget_bucket").unwrap(), &input, 0, 1);
    assert!(
        control.is_ok(),
        "the input scan should fit without classic quantile work"
    );
    let query = vec!["histogram_quantile(0.5, budget_bucket)"; 8].join(" + ");
    let result = Access::root().instant(&parse(&query).unwrap(), &input, 0, 1);
    assert!(matches!(result, Err(QueryError::Limit)));
}

/// A backtracking matcher over sets of end positions, written apart from the crate's machine.
enum Pattern {
    One(char),
    Any,
    Class(bool, char, char),
    Sequence(Vec<Pattern>),
    Either(Box<Pattern>, Box<Pattern>),
    Repeat(Box<Pattern>, char),
}

impl Pattern {
    fn random(rng: &mut fuzz::Rng, depth: u64) -> Pattern {
        let kind = rng.below(if depth == 0 { 4 } else { 8 });
        let inner = |rng: &mut fuzz::Rng| Box::new(Pattern::random(rng, depth.saturating_sub(1)));
        match kind {
            0 | 1 => Pattern::One(*rng.pick(&['a', 'b', '\u{e9}'])),
            2 => Pattern::Any,
            3 => Pattern::Class(rng.one_in(2), 'a', *rng.pick(&['a', 'b'])),
            4 => Pattern::Either(inner(rng), inner(rng)),
            5 => Pattern::Repeat(inner(rng), *rng.pick(&['*', '+', '?'])),
            _ => Pattern::Sequence((0..rng.below(4)).map(|_| *inner(rng)).collect()),
        }
    }

    fn text(&self) -> String {
        match self {
            Pattern::One(c) => c.to_string(),
            Pattern::Any => ".".into(),
            Pattern::Class(negate, lo, hi) => {
                format!("[{}{lo}-{hi}]", if *negate { "^" } else { "" })
            }
            Pattern::Sequence(parts) => parts.iter().map(Pattern::text).collect(),
            Pattern::Either(a, b) => format!("({}|{})", a.text(), b.text()),
            Pattern::Repeat(it, op) => format!("({}){op}", it.text()),
        }
    }

    /// Where a match that starts at any of `starts` can end.
    fn ends(&self, text: &[char], starts: u64) -> u64 {
        let step = |accepts: &dyn Fn(char) -> bool| {
            let hit = |at: &usize| starts >> at & 1 == 1 && accepts(text[*at]);
            (0..text.len())
                .filter(hit)
                .fold(0, |ends, at| ends | 2 << at)
        };
        match self {
            Pattern::One(c) => step(&|it| it == *c),
            Pattern::Any => step(&|_| true),
            Pattern::Class(negate, lo, hi) => step(&|it| (*lo..=*hi).contains(&it) != *negate),
            Pattern::Sequence(parts) => parts.iter().fold(starts, |at, it| it.ends(text, at)),
            Pattern::Either(a, b) => a.ends(text, starts) | b.ends(text, starts),
            Pattern::Repeat(it, '?') => starts | it.ends(text, starts),
            Pattern::Repeat(it, op) => {
                let mut all = if *op == '*' {
                    starts
                } else {
                    it.ends(text, starts)
                };
                for _ in 0..=text.len() {
                    all |= it.ends(text, all);
                }
                all
            }
        }
    }
}

#[test]
fn the_densest_queries_and_patterns_fit_the_heap_limits() {
    for count in [
        1, 2, 3, 4, 5, 8, 9, 15, 16, 17, 31, 32, 33, 64, 65, 129, 250,
    ] {
        // Whether it parses or not, as unclosed groups and too many of anything hold memory until they are refused.
        let query = |text: String, most: usize| {
            let read = PARSE_HEAP.check(text.len(), || parse(&text));
            assert!(read.is_ok() || count > most, "{text}");
        };
        let list = |item: &str, separator: &str| vec![item; count].join(separator);
        let keys: Vec<_> = (0..count).map(|at| format!("a{at:x}")).collect();
        query(format!("{}a", "-".repeat(count)), 31);
        query("(".repeat(count), 0);
        query(list("a", "+"), 32);
        query(list("a", "^"), 32);
        query(list("a", "^on(a)"), 32);
        query(format!("sum(a)by({})", keys.join(",")), 16);
        query(format!("a{{{}}}", list("a=\"\"", ",")), 32);
        query(format!("a{{{}}}", list("a=~\"a?\"", ",")), 32);
        query(format!("a{{a=~\"{}\"}}", "a?".repeat(count)), 129);
        for atom in ["a", "a?", "()", "(", "|", "(|", "[a]", "[a]?"] {
            let text = atom.repeat(count);
            let _ = REGEX_HEAP.check(text.len(), || compile(&text));
        }
    }
}

#[test]
fn regexes_match_like_an_independent_matcher() {
    let mut matched = [0u64; 2];
    fuzz::cases("promql regexes", 3000, |rng| {
        let pattern = Pattern::random(rng, 3);
        let source = pattern.text();
        let machine = REGEX_HEAP
            .check(source.len(), || compile(&source))
            .unwrap_or_else(|e| panic!("{source}: {e:?}"));
        for _ in 0..8 {
            let letters = (0..rng.below(7)).map(|_| *rng.pick(&['a', 'b', 'c', '\u{e9}']));
            let text: Vec<char> = letters.collect();
            let expected = pattern.ends(&text, 1) >> text.len() & 1 == 1;
            let value: String = text.iter().collect();
            assert_eq!(
                is_match(&machine, &value),
                Ok(expected),
                "{} on {value:?}",
                pattern.text()
            );
            matched[usize::from(expected)] += 1;
        }
    });
    if std::env::var_os("METRICS_FUZZ_SEED").is_none() {
        assert!(
            matched.iter().all(|it| *it > 0),
            "only one kind of answer: {matched:?}"
        );
    }
}

#[test]
fn remainders_are_exact() {
    let evaluate = |x: f64, y: f64| {
        let mut input = Input::new(1, 2).unwrap();
        for (name, value) in [("x", x), ("y", y)] {
            let mut item = series("tenant/a", false, name, 0).unwrap();
            item.gauge(0, value.to_bits()).unwrap();
            input.add(item).unwrap();
        }
        Access::root()
            .instant(&parse("x % y").unwrap(), &input, 0, 1)
            .unwrap()
    };
    fuzz::cases("promql remainders", 3000, |rng| {
        let draw = |rng: &mut fuzz::Rng| loop {
            let value = match rng.below(3) {
                0 => f64::from_bits(rng.next()),
                1 => rng.below(1000) as f64 / 10.0,
                _ => f64::from_bits(rng.wide()),
            };
            if value.is_finite() {
                return value;
            }
        };
        let (x, y) = (draw(rng), draw(rng));
        let out = evaluate(x, y);
        if y == 0.0 {
            assert_eq!(out.len(), 0, "{x:e} % {y:e}");
        } else {
            let got = f64::from_bits(out.number(0).unwrap());
            assert_eq!(got, x % y, "{x:e} % {y:e}");
            assert_eq!(got.is_sign_negative() && got != 0.0, x % y < 0.0);
        }
    });
    for (x, y) in [
        (f64::MAX, f64::from_bits(1)),
        (f64::MAX, f64::from_bits(3)),
        (5.3, 0.1),
    ] {
        assert_eq!(evaluate(x, y).number(0), Some((x % y).to_bits()));
    }
}

/// Adds a gauge with one sample at 0, or a counter with the samples given.
fn gauge(input: &mut Input, scope: &str, overflow: bool, name: &str, pod: &str, value: f64) {
    let mut item = series(scope, overflow, name, 0).unwrap();
    item.label("pod", pod).unwrap();
    item.gauge(0, value.to_bits()).unwrap();
    input.add(item).unwrap();
}

#[test]
fn scopes_with_equal_labels_stay_apart() {
    let mut input = Input::new(1, 2).unwrap();
    for (scope, overflow, value) in [
        ("tenant/a", false, 1.0),
        ("tenant/a", true, 2.0),
        ("tenant/b", false, 4.0),
        ("", true, 8.0),
    ] {
        gauge(&mut input, scope, overflow, "up", "x", value);
        gauge(&mut input, scope, overflow, "limit", "x", 2.0);
    }
    let at = |query: &str| {
        Access::root()
            .instant(&parse(query).unwrap(), &input, 0, 1)
            .unwrap()
    };
    for (query, factor) in [
        ("up", 1.0),
        ("up / limit", 0.5),
        ("-(-up)", 1.0),
        ("2 * up", 2.0),
    ] {
        let out = at(query);
        let rows: Vec<_> = (0..out.len())
            .map(|row| {
                let value = f64::from_bits(out.number(row).unwrap()) / factor;
                (
                    out.scope_at(row).unwrap(),
                    out.overflow_at(row).unwrap(),
                    value,
                )
            })
            .collect();
        let expected = [
            ("tenant/a", false, 1.0),
            ("tenant/a", true, 2.0),
            ("tenant/b", false, 4.0),
            ("", true, 8.0),
        ];
        assert_eq!(rows, expected, "{query}");
    }
    assert_eq!(at("sum(up)").number(0), Some(15.0_f64.to_bits()));
    assert_eq!(at("sum(up)").scope_at(0), Some(""));

    // The same series twice has no answer.
    gauge(&mut input, "tenant/b", false, "up", "x", 9.0);
    let twice = Access::root().instant(&parse("up").unwrap(), &input, 0, 1);
    assert!(matches!(twice, Err(QueryError::Invalid)));
}

#[test]
fn counter_starts_follow_the_ring() {
    let increase = |points: &[(u64, f64, Option<u64>)]| {
        let mut input = Input::new(1, 2).unwrap();
        let mut item = series("tenant/a", false, "requests", 0).unwrap();
        for (at, value, start) in points {
            item.counter(*at, value.to_bits(), *start).unwrap();
        }
        input.add(item).unwrap();
        let query = parse("irate(requests[1m])").unwrap();
        let out = Access::root().instant(&query, &input, 20_000, 1).unwrap();
        f64::from_bits(out.number(0).unwrap()) * 10.0
    };
    // A start that is first sent later, for a stream that was already running.
    assert_eq!(
        increase(&[(10_000, 1e9, None), (20_000, 1e9 + 10.0, Some(5))]),
        10.0
    );
    // One after the last sample is a restart, even if the value went up.
    assert_eq!(
        increase(&[(10_000, 5.0, None), (20_000, 30.0, Some(15_000))]),
        30.0
    );
    // A point without a start doesn't forget the known one.
    let gap = [
        (0, 1.0, Some(0)),
        (10_000, 5.0, None),
        (20_000, 25.0, Some(0)),
    ];
    assert_eq!(increase(&gap), 20.0);
    // A late point from before a restart is skipped.
    let late = [
        (0, 1.0, Some(0)),
        (10_000, 3.0, Some(5_000)),
        (15_000, 90.0, Some(0)),
        (20_000, 8.0, Some(5_000)),
    ];
    assert_eq!(increase(&late), 5.0);
}

#[test]
fn ranges_are_their_instants() {
    let input = varied_input();
    let access = Access::root();
    for text in QUERIES {
        let query = parse(text).unwrap();
        let range = access
            .range(&query, &input, 0, 60_000, 5_000, 15_000)
            .unwrap();
        let mut steps = vec![];
        for at in (0..=60_000).step_by(5_000) {
            let step = access.instant(&query, &input, at, 15_000).unwrap();
            steps.extend(rows(&step).split_off(1));
        }
        assert!(!steps.is_empty(), "{text}");
        assert_eq!(rows(&range).split_off(1), steps);
    }
}

#[test]
fn histogram_range_cache_is_bit_exact_for_varying_windows() {
    let mut input = Input::new(1, 2).unwrap();
    let mut item = series("tenant/a", false, "varying", 0).unwrap();
    for (step, scale) in [
        (0u64, 3i8),
        (10_000, 2),
        (20_000, 4),
        (30_000, 3),
        (40_000, 1),
    ] {
        let limit = BucketLimit::new(if step == 20_000 { 159 } else { 160 }).unwrap();
        let mut point = ExpHistogram::new(Scale::new(scale).unwrap(), limit);
        observed(&mut point, 1.5, 2);
        observed(&mut point, 3.0, 1);
        item.histogram(step, point).unwrap();
    }
    item.end(50_000).unwrap();
    input.add(item).unwrap();

    for text in [
        "rate(varying[30s])",
        "increase(varying[30s])",
        "histogram_quantile(0.9, rate(varying[30s]))",
        "sum(rate(varying[30s]))",
    ] {
        let query = parse(text).unwrap();
        let range = Access::root()
            .range(&query, &input, 0, 60_000, 10_000, 30_000)
            .unwrap_or_else(|error| panic!("{text}: {error:?}"));
        let mut expected = Vec::new();
        for at in (0..=60_000).step_by(10_000) {
            let instant = Access::root()
                .instant(&query, &input, at, 30_000)
                .unwrap_or_else(|error| panic!("{text} at {at}: {error:?}"));
            expected.extend(rows(&instant).split_off(1));
        }
        assert_eq!(rows(&range).split_off(1), expected, "{text}");
    }
}

#[test]
fn histogram_range_cache_combines_front_and_back_values() {
    let mut input = Input::new(1, 2).unwrap();
    let mut item = series("tenant/a", false, "shifting", 0).unwrap();
    for step in 0..24u64 {
        let mut point = histogram(3);
        let value = 1.5 + step as f64 * 0.25;
        observed(&mut point, value, 2);
        observed(&mut point, value * 2.0, 1);
        item.histogram(step * 10_000, point).unwrap();
    }
    input.add(item).unwrap();
    let query = parse("histogram_quantile(0.9, rate(shifting[50s]))").unwrap();
    let range = Access::root()
        .range(&query, &input, 0, 230_000, 10_000, 60_000)
        .unwrap();
    let mut expected = Vec::new();
    for at in (0..=230_000).step_by(10_000) {
        let instant = Access::root().instant(&query, &input, at, 60_000).unwrap();
        expected.extend(rows(&instant).split_off(1));
    }
    assert_eq!(rows(&range).split_off(1), expected);
}

#[test]
fn histogram_range_cache_falls_back_once_on_capacity_downscale() {
    let mut input = Input::new(1, 2).unwrap();
    let mut item = series("tenant/a", false, "drift", 0).unwrap();
    for step in 0..24u64 {
        let mut point = histogram(3);
        for bucket in 0..20 {
            let value = 2f64.powf((bucket as f64 + step as f64 * 16.0) / 8.0);
            observed(&mut point, value, 1);
        }
        item.histogram(step * 10_000, point).unwrap();
    }
    input.add(item).unwrap();
    let query = parse("histogram_quantile(0.9, rate(drift[100s]))").unwrap();
    let range = Access::root()
        .range(&query, &input, 0, 230_000, 10_000, 120_000)
        .unwrap();
    let mut expected = Vec::new();
    for at in (0..=230_000).step_by(10_000) {
        let instant = Access::root().instant(&query, &input, at, 120_000).unwrap();
        expected.extend(rows(&instant).split_off(1));
    }
    assert_eq!(rows(&range).split_off(1), expected);
}

#[test]
fn a_wrong_kind_never_hides_the_right_one() {
    let mut input = counter_input();
    let mut wrong = series("tenant/b", false, "requests", 0).unwrap();
    wrong.gauge(60_000, 1.0_f64.to_bits()).unwrap();
    input.add(wrong).unwrap();
    let query = parse("rate(requests[30s])").unwrap();
    let access = Access::root();
    // The counter has no points left here, but it is still a usable series.
    let late = access.instant(&query, &input, 65_000, 30_000).unwrap();
    assert_eq!((late.len(), late.flags()), (0, TYPE_MISMATCH_SKIPPED));
    let range = access
        .range(&query, &input, 0, 65_000, 5_000, 30_000)
        .unwrap();
    assert!(range.len() > 2);
    assert_eq!(range.flags(), TYPE_MISMATCH_SKIPPED);
    // An operator that finds only the wrong kind at some steps doesn't fail the others.
    let mut mixed = Input::new(1, 2).unwrap();
    let mut item = series("tenant/a", false, "size", 0).unwrap();
    let mut points = histogram(3);
    observed(&mut points, 1.5, 4);
    item.histogram(0, points).unwrap();
    mixed.add(item).unwrap();
    let mut item = series("tenant/b", false, "size", 0).unwrap();
    item.gauge(50_000, 1.0_f64.to_bits()).unwrap();
    mixed.add(item).unwrap();
    let query = parse("histogram_quantile(0.5, size)").unwrap();
    let out = access
        .range(&query, &mixed, 0, 50_000, 10_000, 10_000)
        .unwrap();
    assert_eq!((out.len(), out.flags()), (2, TYPE_MISMATCH_SKIPPED));
    assert!(matches!(
        access.range(&query, &mixed, 50_000, 60_000, 10_000, 10_000),
        Err(QueryError::TypeMismatch)
    ));
}

#[test]
fn ordinary_panels_fit_the_work_budget() {
    // An hour of 120 pods every 15 s is an ordinary panel, joined and grouped too.
    let mut input = Input::new(1, 2).unwrap();
    for (name, scale) in [("requests", 2.0), ("errors", 1.0)] {
        for pod in 0..120 {
            let mut item = series("tenant/a", false, name, 0).unwrap();
            item.label("job", "api").unwrap();
            item.label("pod", &pod.to_string()).unwrap();
            for step in 0..240u64 {
                let total = step as f64 * scale;
                item.counter(step * 15_000, total.to_bits(), Some(0))
                    .unwrap();
            }
            input.add(item).unwrap();
        }
    }
    let access = Access::root();
    for (query, rows) in [
        ("sum(rate(requests[5m]))", 1),
        ("rate(requests[5m])", 120),
        ("sum by(pod)(rate(requests[5m]))", 120),
        ("topk by(pod)(1, rate(requests[5m]))", 120),
        ("rate(errors[5m]) / rate(requests[5m])", 120),
        (
            "rate(errors[5m]) unless rate(requests[5m]) or rate(errors[5m])",
            120,
        ),
        (
            "rate(errors[5m]) / on(job) group_left() sum by(job)(rate(requests[5m]))",
            120,
        ),
    ] {
        let parsed = parse(query).unwrap();
        let out = access
            .range(&parsed, &input, 0, 3_600_000, 15_000, 300_000)
            .unwrap_or_else(|error| panic!("{query}: {error:?}"));
        // Every step but the first has two points in its window.
        assert_eq!(out.len(), rows * 240, "{query}");
    }

    // Native histograms use the same one-hour, 15-second panel shape. The
    // range evaluator reuses the five-minute windows instead of rebuilding
    // every histogram from all twenty points at every step.
    let mut histograms = Input::new(1, 2).unwrap();
    for pod in 0..120 {
        let mut item = series("tenant/a", false, "h", 0).unwrap();
        item.label("job", "api").unwrap();
        item.label("pod", &pod.to_string()).unwrap();
        for step in 0..240u64 {
            let mut points = histogram(3);
            for bucket in 0..60 {
                observed(&mut points, 2f64.powf(f64::from(bucket) / 8.0), 1);
            }
            item.histogram(step * 15_000, points).unwrap();
        }
        histograms.add(item).unwrap();
    }
    let query = parse("histogram_quantile(0.99, sum(rate(h[5m])))").unwrap();
    let out = access
        .range(&query, &histograms, 0, 3_600_000, 15_000, 300_000)
        .unwrap();
    assert_eq!(out.len(), 241);
}

#[test]
fn range_charges_only_emitted_rows_and_bounds_retained_label_copies() {
    let mut input = Input::new(1, 2).unwrap();
    for pod in 0..100 {
        let mut item = series("tenant", false, "hits", 0).unwrap();
        item.label("pod", &pod.to_string()).unwrap();
        for second in [0, 1] {
            item.counter(second * 1000, (second as f64).to_bits(), None)
                .unwrap();
        }
        input.add(item).unwrap();
    }
    let access = Access::root();
    let panel = |expr: &str| access.range(&parse(expr).unwrap(), &input, 1000, 2440, 1, 1000);
    let sums = panel("sum(rate(hits[3s]))").unwrap();
    assert_eq!(sums.len(), 1441);
    let (rates, peak) = alloc::peak(|| panel("rate(hits[3s])"));
    assert_eq!(rates.unwrap().len(), 144_100);
    assert!(peak < 64 << 20, "peak {peak}");
    // Even a direct selector runs out of matrix space before the step or work limits.
    let (too_many, peak) =
        alloc::peak(|| access.range(&parse("hits").unwrap(), &input, 1_000, 31_000, 1, 300_000));
    assert!(matches!(too_many, Err(QueryError::Limit)));
    assert!(peak < 64 << 20, "peak {peak}");

    let mut wide = series("tenant", false, "wide", 0).unwrap();
    for i in 0..64 {
        wide.label(&format!("k{i:0127}"), &"v".repeat(256)).unwrap();
    }
    wide.gauge(0, 0).unwrap();
    let mut input = Input::new(1, 2).unwrap();
    input.add(wide).unwrap();
    let query = parse("wide").unwrap();
    let (result, peak) = alloc::peak(|| access.range(&query, &input, 0, 10_000, 1, 300_000));
    assert_eq!(result.unwrap().len(), 10_001);
    // One wide identity, 16-byte points and 8-byte order entries, including geometric growth.
    assert!(peak < 1 << 20, "peak {peak}");

    // Only one scalar-sized row survives each step. The intermediate binary
    // operators still copy over a GiB of text if their work is left uncharged.
    let chain = parse(&format!("sum(wide{})", " + 1".repeat(30))).unwrap();
    assert!(matches!(
        access.range(&chain, &input, 0, 1500, 1, 300_000),
        Err(QueryError::Limit)
    ));
}

#[test]
fn full_label_copies_fit_without_rounding_each_set_up_to_32_pairs() {
    let mut input = Input::new(1, 2).unwrap();
    for pod in 0..25 {
        let mut item = series("tenant", false, "up", 0).unwrap();
        item.label("pod", &pod.to_string()).unwrap();
        for i in 0..17 {
            item.label(&format!("field_{i:02}"), "abcdefghijklmnop")
                .unwrap();
        }
        item.gauge(0, 0).unwrap();
        input.add(item).unwrap();
    }
    let out = Access::root()
        .range(&parse("up").unwrap(), &input, 0, 1440, 1, 300_000)
        .unwrap();
    assert_eq!(out.len(), 25 * 1441);
}

#[test]
fn wide_labels_run_out_of_work() {
    let access = Access::root();
    // The widest series that the wire takes, alike in all but the last label, run out of work soon.
    let mut input = Input::new(1, 2).unwrap();
    for pod in 0..1024 {
        let mut item = series("tenant/a", false, "up", 0).unwrap();
        for label in 0..63 {
            item.label(&format!("label_{label:02}"), &"v".repeat(500))
                .unwrap();
        }
        item.label("pod", &pod.to_string()).unwrap();
        item.gauge(0, 0).unwrap();
        input.add(item).unwrap();
    }
    let query = parse(&vec!["up"; 32].join(" or ")).unwrap();
    let out = access.instant(&query, &input, 0, 1);
    assert!(matches!(out, Err(QueryError::Limit)));
}

#[test]
fn costly_regexes_run_out_of_work() {
    let access = Access::root();
    // Costly regexes over many series run out of work instead of holding the evaluator.
    let mut input = Input::new(1, 2).unwrap();
    for pod in 0..1024 {
        let long = format!("{}{pod}", "a".repeat(500));
        gauge(&mut input, "tenant/a", false, "up", &long, 1.0);
    }
    let matcher = format!("pod=~\"{}.*\"", "(a?)".repeat(60));
    let query = parse(&format!("up{{{}}}", vec![matcher; 8].join(","))).unwrap();
    assert!(matches!(
        access.instant(&query, &input, 0, 1),
        Err(QueryError::Limit)
    ));
}

#[test]
fn histogram_merges_run_out_of_work() {
    let access = Access::root();
    // Full histograms whose merges have to try coarser scales.
    let mut input = Input::new(1, 2).unwrap();
    for pod in 0..64 {
        let mut item = series("tenant/a", false, "h", 0).unwrap();
        item.label("pod", &pod.to_string()).unwrap();
        for at in 0..64 {
            // Alternating capacities make the cache refuse this hostile
            // stream, so every shifting window pays the full merge cost.
            let limit = BucketLimit::new(if at % 2 == 0 { 160 } else { 159 }).unwrap();
            let mut points = ExpHistogram::new(Scale::new(3).unwrap(), limit);
            for bucket in 0..150 {
                let value = 2f64.powf(f64::from(bucket) / 8.0 + f64::from(at as u32 % 2) * 300.0);
                observed(&mut points, value, 1);
                observed(&mut points, -value, 1);
            }
            item.histogram(at as u64, points).unwrap();
        }
        input.add(item).unwrap();
    }
    let query = parse("sum(increase(h[1w]))").unwrap();
    assert!(access.instant(&query, &input, 60, 1).is_ok());
    // The window advances on every step, and the varying capacities disable
    // reuse. The bounded work budget must reject the hostile query.
    let out = access.range(&query, &input, 0, 63, 1, 1);
    assert!(matches!(out, Err(QueryError::Limit)));
}

#[test]
fn names_are_whatever_the_wire_accepts() {
    let mut input = Input::new(1, 2).unwrap();
    for name in ["moq.bytes", "moq-sessions active"] {
        gauge(&mut input, "tenant/a", false, name, "x", 3.0);
    }
    for query in [
        "moq.bytes",
        "{__name__=\"moq.bytes\"}",
        "{__name__=\"moq-sessions active\"}",
    ] {
        let out = Access::root()
            .instant(&parse(query).unwrap(), &input, 0, 1)
            .unwrap();
        assert_eq!(out.number(0), Some(3.0_f64.to_bits()), "{query}");
    }
    assert!(parse("moq-").is_err());

    // Rows that only their names told apart are refused once an operator drops the names.
    let query = parse("{__name__=~\"moq.*\"} + on(__name__) {__name__=~\"moq.*\"}").unwrap();
    let out = Access::root().instant(&query, &input, 0, 1);
    assert!(matches!(out, Err(QueryError::Invalid)));

    let mut unary_input = Input::new(1, 2).unwrap();
    gauge(&mut unary_input, "tenant/a", false, "up", "api", 2.0);
    gauge(&mut unary_input, "tenant/a", false, "limit", "api", 4.0);
    let out = Access::root().instant(
        &parse("abs({__name__=~\"up|limit\"})").unwrap(),
        &unary_input,
        0,
        1,
    );
    assert!(matches!(out, Err(QueryError::Invalid)));

    for name in ["read_bucket", "write_bucket"] {
        for (le, value) in [("1", 1.0_f64), ("+Inf", 2.0)] {
            let mut item = series("tenant/a", false, name, 0).unwrap();
            item.label("le", le).unwrap();
            item.gauge(0, value.to_bits()).unwrap();
            unary_input.add(item).unwrap();
        }
    }
    let out = Access::root().instant(
        &parse("histogram_quantile(0.5, {__name__=~\"read_bucket|write_bucket\"})").unwrap(),
        &unary_input,
        0,
        1,
    );
    assert!(matches!(out, Err(QueryError::Invalid)));
}

#[test]
fn one_zero_denominator_drops_one_sample() {
    let mut input = Input::new(1, 2).unwrap();
    for (pod, errors, total) in [("busy", 1.0, 2.0), ("idle", 0.0, 0.0)] {
        gauge(&mut input, "tenant/a", false, "errors", pod, errors);
        gauge(&mut input, "tenant/a", false, "total", pod, total);
    }
    let out = Access::root()
        .instant(&parse("errors / total").unwrap(), &input, 0, 1)
        .unwrap();
    assert_eq!((out.len(), out.label_at(0, "pod")), (1, Some("busy")));
    assert_eq!(out.number(0), Some(0.5_f64.to_bits()));
    assert_ne!(out.flags(), 0);

    // Functions drop just the sample without a finite answer too.
    let out = Access::root()
        .instant(&parse("ln(errors)").unwrap(), &input, 0, 1)
        .unwrap();
    assert_eq!((out.len(), out.label_at(0, "pod")), (1, Some("busy")));
    assert_ne!(out.flags(), 0);
}

#[test]
fn joins_and_sets_match_like_every_pair_would() {
    fuzz::cases("promql joins", 1500, |rng| {
        let mut input = Input::new(1, 2).unwrap();
        let mut sides = [vec![], vec![]];
        for (name, side) in ["left", "right"].iter().zip(&mut sides) {
            for _ in 0..rng.below(5) {
                let scope = *rng.pick(&["tenant/a", "tenant/b"]);
                let labels = [rng.below(3), rng.below(3)];
                if side.iter().any(|(s, l, _)| (*s, *l) == (scope, labels)) {
                    continue;
                }
                let mut item = series(scope, false, name, 0).unwrap();
                for (key, value) in ["job", "pod"].iter().zip(labels) {
                    if value > 0 {
                        item.label(key, &value.to_string()).unwrap();
                    }
                }
                let value = 1.0 + rng.below(9) as f64;
                item.gauge(0, value.to_bits()).unwrap();
                input.add(item).unwrap();
                side.push((scope, labels, value));
            }
        }
        let clause = rng.below(3);
        let matching = ["", "on(job)", "ignoring(pod)"][clause as usize];
        type Row = (&'static str, [u64; 2], f64);
        let pairs = |a: &Row, b: &Row| match clause {
            0 => (a.0, a.1) == (b.0, b.1),
            1 => a.1[0] == b.1[0],
            _ => (a.0, a.1[0]) == (b.0, b.1[0]),
        };
        let [left, right] = &sides;
        let answer = |op: &str| {
            let query = format!("left {op} right").replace("MATCH", matching);
            let out = Access::root().instant(&parse(&query).unwrap(), &input, 0, 1);
            out.map(|out| {
                (0..out.len())
                    .map(|at| f64::from_bits(out.number(at).unwrap()))
                    .collect::<Vec<_>>()
            })
        };
        let values = |rows: &[Row], keep: &dyn Fn(&Row) -> bool| -> Vec<f64> {
            rows.iter()
                .filter(|row| keep(row))
                .map(|row| row.2)
                .collect()
        };
        let in_right = |a: &Row| right.iter().any(|b| pairs(a, b));
        let in_left = |b: &Row| left.iter().any(|a| pairs(a, b));
        assert_eq!(answer("and MATCH"), Ok(values(left, &in_right)));
        assert_eq!(answer("unless MATCH"), Ok(values(left, &|a| !in_right(a))));
        let mut either = values(left, &|_| true);
        either.extend(values(right, &|b| !in_left(b)));
        assert_eq!(answer("or MATCH"), Ok(either));
        let partners = |a: &Row| right.iter().filter(|b| pairs(a, b)).count();
        let sums: Vec<f64> = left
            .iter()
            .flat_map(|a| right.iter().filter(|b| pairs(a, b)).map(|b| a.2 + b.2))
            .collect();
        let many_right = left.iter().any(|a| partners(a) > 1);
        let many_left = right
            .iter()
            .any(|b| left.iter().filter(|a| pairs(a, b)).count() > 1);
        let refused = Err(QueryError::Invalid);
        assert_eq!(
            answer("+ MATCH"),
            if many_right || many_left {
                refused
            } else {
                Ok(sums.clone())
            }
        );
        if clause > 0 {
            let refused = Err(QueryError::Invalid);
            assert_eq!(
                answer("+ MATCH group_left()"),
                if many_right { refused } else { Ok(sums) }
            );
        }
    });
}

/// The store only sees the plan, so a plan may never refuse a label that the query accepts.
#[test]
fn lowered_plans_refuse_nothing_that_matches() {
    let access = Access::prefix("tenant", ScopeKind::Recursive, "tenant").unwrap();
    let mut narrowed = 0;
    fuzz::cases("promql pushdown", 3000, |rng| {
        let word = |rng: &mut fuzz::Rng| -> String {
            (0..1 + rng.below(4))
                .map(|_| *rng.pick(&['a', 'b', '-']))
                .collect()
        };
        let mut pattern = String::new();
        for _ in 0..1 + rng.below(3) {
            pattern += &word(rng);
            pattern += *rng.pick(&["", ".", ".*", "|", ".+", "?"]);
        }
        let op = *rng.pick(&["=~", "!~", "=", "!="]);
        let text = format!("up{{pod{op}\"{pattern}\"}}");
        let Ok(query) = PARSE_HEAP.check(text.len(), || parse(&text)) else {
            return;
        };
        let plan = access.lower(&query, 0).unwrap();
        let value = if rng.one_in(3) {
            pattern.replace(".*", "ab").replace('.', "b")
        } else {
            word(rng)
        };
        let mut input = Input::new(1, 2).unwrap();
        let mut item = series("tenant/a", false, "up", 0).unwrap();
        item.label("pod", &value).unwrap();
        item.gauge(0, 0).unwrap();
        input.add(item).unwrap();
        let is_match = access.instant(&query, &input, 0, 1).unwrap().len() == 1;
        let is_sent = authorized_label_match(&plan, "pod", &value);
        assert!(is_sent || !is_match, "pod{op}{pattern:?} on {value:?}");
        narrowed += u64::from(!is_sent);
    });
    if std::env::var_os("METRICS_FUZZ_SEED").is_none() {
        assert!(narrowed > 0, "no plan ever refused a label");
    }
}

#[test]
fn seeded_ranges_keep_instant_order_rounding_and_quality() {
    assert!(Input::new(0, 0).is_none());
    fuzz::cases("range steps", 12, |rng| {
        let mut data = Input::new(rng.next(), rng.next() | 1).unwrap();
        let access = Access::root();
        for pod in 0..5 {
            let mut gauge = series("tenant/a", false, "load", 0).unwrap();
            let mut counter = series("tenant/a", false, "hits", 0).unwrap();
            let mut delta = series("tenant/a", false, "changes", 0).unwrap();
            for item in [&mut gauge, &mut counter, &mut delta] {
                item.label("pod", &pod.to_string()).unwrap();
                item.label("job", if pod % 2 == 0 { "api" } else { "db" })
                    .unwrap();
            }
            for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
                assert_eq!(gauge.gauge(0, value.to_bits()), Err(QueryError::Invalid));
            }
            let mut start = 0;
            let mut total = 0.0;
            for t in 1..=32 {
                let at = t * 1_000;
                if t >= 5 && rng.one_in(4) {
                    continue;
                }
                let value = match t {
                    1 => 1e16,
                    2 | 3 => 1.0,
                    4 => -1e16,
                    _ => *rng.pick(&[1.0, -1.0, -0.0, 1e16, -1e16, f64::MIN_POSITIVE]),
                };
                if pod != 0 && (13..17).contains(&t) {
                    gauge.counter(at, 1f64.to_bits(), None).unwrap();
                } else {
                    gauge.gauge(at, value.to_bits()).unwrap();
                }
                if rng.one_in(5) {
                    start = at;
                    total = 0.0;
                }
                total += value.abs();
                counter.counter(at, total.to_bits(), Some(start)).unwrap();
                delta
                    .increase(
                        at,
                        value.abs().to_bits(),
                        total.to_bits(),
                        (t % 7 != 0).then_some(at - 1000),
                    )
                    .unwrap();
                if t > 4 && rng.one_in(6) {
                    gauge.end(at).unwrap();
                    counter.end(at).unwrap();
                    delta.end(at).unwrap();
                }
            }
            data.add(gauge).unwrap();
            data.add(counter).unwrap();
            data.add(delta).unwrap();
        }
        for text in [
            "load",
            "avg_over_time(load[3s])",
            "max_over_time(load[5s])",
            "min_over_time(load[4s])",
            "sum by (job) (load)",
            "topk(3,load)",
            "rate(hits[6s])",
            "irate(hits[6s])",
            "increase(changes[3s])",
            "sum by (job) (rate(changes[5s]))",
            "hits / changes",
            "sum by (job) (hits / on(job,pod) changes)",
            "sum by (job) (load / on(job,pod) changes)",
            "topk by (job) (2,load)",
        ] {
            let expr = parse(text).unwrap();
            let mut expected = Vec::new();
            let mut flags = 0;
            for at in (1_000..=36_000).step_by(1_000) {
                let step = access.instant(&expr, &data, at, 1500).unwrap();
                flags |= step.flags();
                expected.extend(rows(&step).split_off(1));
            }
            let range = access
                .range(&expr, &data, 1_000, 36_000, 1_000, 1500)
                .unwrap();
            assert_eq!(range.flags(), flags, "{text}");
            assert_eq!(rows(&range).split_off(1), expected, "{text}");
        }
    });
}

#[test]
fn matrix_growth_refusal_keeps_mixed_lanes_and_sparse_order_atomic() {
    let mut input = Input::new(123, 456).unwrap();
    for i in 0..6 {
        let mut row = series("tenant/a", false, "changing", 0).unwrap();
        row.label("pod", &i.to_string()).unwrap();
        row.gauge(i, (i as f64).to_bits()).unwrap();
        row.histogram(6, histogram(1)).unwrap();
        row.end(8).unwrap();
        row.gauge(9, 5f64.to_bits()).unwrap();
        input.add(row).unwrap();
    }
    let access = Access::root();
    for text in ["changing", "sum by (pod)(changing)"] {
        let query = parse(text).unwrap();
        let mut expected = Vec::new();
        for now in 0..=10 {
            expected.extend(rows(&access.instant(&query, &input, now, 2).unwrap()).split_off(1));
        }
        let range = || access.range(&query, &input, 0, 10, 1, 2);
        assert_eq!(rows(&range().unwrap()).split_off(1), expected);
        alloc::sweep(
            "mixed matrix",
            || (),
            || (),
            |_, _| range(),
            |error| *error == QueryError::Allocation,
            |_, out| out.map(|it| rows(&it)),
        );
    }
}

#[test]
fn wide_index_stops_before_overlapping_arenas_exceed_the_byte_budget() {
    let mut input = Input::new(123, 456).unwrap();
    for i in (0..1024).rev() {
        let mut item = series("tenant", false, "wide", 0).unwrap();
        for j in 0..63 {
            item.label(&format!("k{j:0255}"), &"v".repeat(512)).unwrap();
        }
        item.label("pod", &format!("{i:04}")).unwrap();
        item.gauge(0, 0).unwrap();
        input.add(item).unwrap();
    }
    let expr = parse("sum(wide)").unwrap();
    let (result, peak) = alloc::peak(|| Access::root().instant(&expr, &input, 0, 1));
    assert!(matches!(result, Err(QueryError::Limit)));
    assert!(peak < 64 << 20, "peak {peak}");
}

#[test]
fn exact_windows_resume_after_breaks_without_exhausting_range_work() {
    const STEP: u64 = 15_000;
    let mut input = Input::new(11, 22).unwrap();
    // Every series has a break. Only windows crossing it need a direct fold.
    for id in 0..10_000 {
        let mut row = series("tenant", false, "hits", 0).unwrap();
        row.label("pod", &id.to_string()).unwrap();
        for t in 0..260 {
            let at = t * STEP;
            let start = if t >= 130 { 130 * STEP } else { 0 };
            let total = (t % 130 + 1) as f64;
            match id % 4 {
                0 => row.counter(at, total.to_bits(), Some(start)).unwrap(),
                1 => row
                    .increase(at, 1f64.to_bits(), total.to_bits(), at.checked_sub(STEP))
                    .unwrap(),
                2 if t == 130 => row.end(at).unwrap(),
                3 if t == 130 => row.counter(at, 130.5f64.to_bits(), None).unwrap(),
                _ => row.counter(at, ((t + 1) as f64).to_bits(), None).unwrap(),
            }
        }
        input.add(row).unwrap();
    }
    let access = Access::root();
    let query = parse("sum(rate(hits[5m]))").unwrap();
    let range = access
        .range(&query, &input, 20 * STEP, 259 * STEP, STEP, 300_000)
        .unwrap();
    assert_eq!(range.len(), 240);
    for t in [20, 129, 130, 131, 148, 149, 150, 259] {
        let step = access.instant(&query, &input, t * STEP, 300_000).unwrap();
        assert_eq!(range.number((t - 20) as usize), step.number(0), "{t}");
        assert_eq!(range.flags(), step.flags());
    }
}

#[test]
fn exact_windows_match_instants_at_the_integer_boundary() {
    let mut input = Input::new(11, 22).unwrap();
    let access = Access::root();
    for id in 0..5 {
        let mut lifetime = series("tenant", false, "hits", 0).unwrap();
        let mut delta = series("tenant", false, "changes", 0).unwrap();
        for row in [&mut lifetime, &mut delta] {
            row.label("pod", &id.to_string()).unwrap();
        }
        let mut total = [0.0, 1.0, 9_007_199_254_740_984.0, 1e16, 0.5][id];
        for t in 1..=8 {
            let at = t * 1000;
            let d: f64 = if t == 1 { total } else { 1.0 };
            if t != 1 {
                total += d;
            }
            lifetime.counter(at, total.to_bits(), Some(0)).unwrap();
            delta
                .increase(
                    at,
                    d.to_bits(),
                    total.to_bits(),
                    (t % 3 != 0).then_some(at - 1000),
                )
                .unwrap();
        }
        input.add(lifetime).unwrap();
        input.add(delta).unwrap();
    }
    for f in ["rate", "irate", "increase"] {
        for name in ["hits", "changes"] {
            let query = parse(&format!("{f}({name}[5s])")).unwrap();
            let mut expected = Vec::new();
            for at in (0..=14000).step_by(500) {
                expected.extend(rows(&access.instant(&query, &input, at, 1).unwrap()).split_off(1));
            }
            let range = access.range(&query, &input, 0, 14000, 500, 1).unwrap();
            assert_eq!(rows(&range).split_off(1), expected, "{f}({name})");
        }
    }
}

#[test]
fn topk_retains_earlier_ties_when_a_larger_sample_displaces_them() {
    let mut data = Input::new(1, 2).unwrap();
    for (i, x) in [2., 2., 4., 2., 5., 4., 0., -0.].into_iter().enumerate() {
        gauge(&mut data, "tenant/a", false, "up", &i.to_string(), x);
    }
    let access = Access::root();
    for text in ["topk(4,up)", "topk(4, up + 0)"] {
        let expr = parse(text).unwrap();
        let step = access.instant(&expr, &data, 0, 10).unwrap();
        let keys: Vec<_> = (0..step.len())
            .map(|i| step.label_at(i, "pod").unwrap())
            .collect();
        assert_eq!(keys, ["4", "2", "5", "0"]);
        let range = || access.range(&expr, &data, 0, 1, 1, 10);
        let result = range().unwrap();
        for i in 0..8 {
            assert_eq!(result.label_at(i, "pod").unwrap(), keys[i % 4]);
        }
        alloc::sweep(
            "ranked samples",
            || (),
            || (),
            |_, _| range(),
            |error| *error == QueryError::Allocation,
            |_, out| out.map(|it| rows(&it)),
        );
    }
}

#[test]
fn empty_series_pay_for_headers_and_repeated_selections() {
    let mut input = Input::new(1, 2).unwrap();
    for i in 0..16_384 {
        let mut item = series("tenant", false, "empty", 0).unwrap();
        item.label("pod", &i.to_string()).unwrap();
        input.add(item).unwrap();
    }
    assert_eq!(
        input.add(series("tenant", false, "more", 0).unwrap()),
        Err(QueryError::Limit)
    );
    let access = Access::root();
    let expr = parse(&vec!["empty"; 24].join(" + ")).unwrap();
    let (answer, peak) = alloc::peak(|| access.range(&expr, &input, 0, 240, 1, 1));
    assert!(matches!(answer, Err(QueryError::Limit)));
    assert!(peak < 64 << 20, "peak {peak}");
}

#[test]
fn concurrent_readers_bound_live_wide_vectors() {
    let mut input = Input::new(23, 42).unwrap();
    for i in 0..900 {
        let mut item = series("tenant", false, "wide", 0).unwrap();
        for j in 0..40 {
            item.label(&format!("k{j:0127}"), &"v".repeat(384)).unwrap();
        }
        item.label("pod", &i.to_string()).unwrap();
        item.gauge(1, 1f64.to_bits()).unwrap();
        input.add(item).unwrap();
    }
    let expr = parse("wide + (wide + (wide + (wide + wide)))").unwrap();
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let (answer, peak) = alloc::peak(|| Access::root().instant(&expr, &input, 1, 1));
                assert!(matches!(answer, Err(QueryError::Limit)));
                // One stack allowance plus one in-progress vector.
                assert!(peak < 128 << 20, "peak {peak}");
            });
        }
    });
}

#[test]
fn histogram_suffix_growth_is_bounded_even_for_one_bucket_inputs() {
    let mut input = Input::new(123, 456).unwrap();
    for pod in 0..300 {
        let mut row = series("tenant", false, "h", 0).unwrap();
        row.label("pod", &pod.to_string()).unwrap();
        for t in 0..129 {
            let mut h = histogram(3);
            observed(&mut h, 2f64.powf((t as f64 + 0.5) / 8.), 1);
            row.histogram(t * 1000, h).unwrap();
        }
        input.add(row).unwrap();
    }
    // The first slide builds 128 increasing suffixes per series, well
    // below the old 65,536-entry cap, but over the live bucket budget.
    let query = parse("sum(increase(h[128s]))").unwrap();
    let access = Access::root();
    let mut expected = Vec::new();
    for at in [127000, 128000] {
        let instant = access.instant(&query, &input, at, 1).unwrap();
        assert_eq!(instant.len(), 1);
        expected.extend(rows(&instant).split_off(1));
    }
    let (answer, peak) = alloc::peak(|| access.range(&query, &input, 127000, 128000, 1000, 1));
    assert_eq!(rows(&answer.unwrap()).split_off(1), expected);
    assert!(peak < 64 << 20, "peak {peak}");
}

#[test]
fn sliding_extrema_and_paired_joins_preserve_staleness_and_refuse_atomically() {
    let mut input = Input::new(1, 2).unwrap();
    for name in ["left", "right"] {
        for id in 0..2 {
            let mut series = series("tenant", false, name, 0).unwrap();
            series.label("pod", &id.to_string()).unwrap();
            for (i, x) in [0.0f64, -0.0, 0.0, 3.0, 0.0, -4.0, 2.0, 3.0, 2.0, 1.0]
                .into_iter()
                .enumerate()
            {
                if name == "right" && i > 4 {
                    continue;
                }
                series.gauge(i as u64 * 1000, x.to_bits()).unwrap();
                if i == 3 {
                    series.end(i as u64 * 1000).unwrap();
                }
            }
            input.add(series).unwrap();
        }
    }
    let access = Access::root();
    for text in [
        "min_over_time(left[3s])",
        "max_over_time(left[3s])",
        "sum(left / on(pod) right)",
    ] {
        let expr = parse(text).unwrap();
        let mut expected = Vec::new();
        let mut flags = 0;
        for at in (0..=12000).step_by(1000) {
            let step = access.instant(&expr, &input, at, 1100).unwrap();
            flags |= step.flags();
            expected.extend(rows(&step).split_off(1));
        }
        let range = || access.range(&expr, &input, 0, 12000, 1000, 1100);
        let answer = range().unwrap();
        assert_eq!(answer.flags(), flags, "{text}");
        assert_eq!(rows(&answer).split_off(1), expected, "{text}");
        alloc::sweep(
            "sliding inputs",
            || (),
            || (),
            |_, _| range(),
            |error| *error == QueryError::Allocation,
            |_, out| out.map(|it| rows(&it)),
        );
    }
}

#[test]
fn input_charges_wide_labels_before_the_series_limit() {
    let mut input = Input::new(1, 2).unwrap();
    let labels: Vec<_> = (0..63).map(|j| format!("k{j:0255}")).collect();
    let value = "v".repeat(512);
    let (admitted, peak) = alloc::peak(|| {
        for i in 0..16_384 {
            let mut row = series("tenant", false, "wide", 0).unwrap();
            for label in &labels {
                row.label(label, &value).unwrap();
            }
            row.label("pod", &i.to_string()).unwrap();
            match input.add(row) {
                Ok(()) => {}
                Err(QueryError::Limit) => return i,
                Err(other) => panic!("{other:?}"),
            }
        }
        panic!("wide rows never reached the input byte limit")
    });
    assert!(admitted > 1024 && admitted < 16_384);
    assert!(peak < 256 << 20, "peak {peak}");
    // A refused addition must not mutate the budget or the admitted series.
    input
        .add(series("tenant", false, "small", 0).unwrap())
        .unwrap();
}
