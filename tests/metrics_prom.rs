#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_prom::{
    Batch, CounterValue, Decoded, GaugeValue, Grant, PrincipalRole, PromError, RunId, TextFormat,
    decode_prw2, decode_text, encode_batch, openmetrics_case, prometheus_case, prw2_case,
};
use std::collections::BTreeSet;

const SCOPE: &str = "tenant/service";
const NOW_MS: u64 = 1_767_000_061_000;
const RUN_ID: u128 = 77;
const STALE_NAN: u64 = 0x7ff0_0000_0000_0002;
const OPENMETRICS: &str = include_str!("metrics_prom/openmetrics.txt");
const PROMETHEUS: &str = include_str!("metrics_prom/prometheus.txt");

// A histogram of two bytes (`0x1a 0`) is the densest, with a point of 136 while the points grow. A line of text takes
// at least four bytes, and its series a group of 128, an index of 4, four points of 24, its name and the scope.
// The first sample makes four slots of a batch (112), a group, an index and the widest point.
// The first point itself is already covered by its input bytes, leaving three spare point slots.
const REQUEST_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 3 * 136 / 2,
    fixed: 4 * (std::mem::size_of::<Batch>() + 128 + 4) + 3 * 136,
};

fn unhex(text: &str) -> Vec<u8> {
    let text = text.trim();
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hexadecimal"))
        .collect()
}

/// What Prometheus 3.16.0 sent for its first scrapes of an OpenMetrics target and of itself.
fn first_capture() -> Vec<u8> {
    unhex(include_str!("metrics_prom/prw2_first.hex"))
}

/// What it sent once that target was gone.
fn stale_capture() -> Vec<u8> {
    unhex(include_str!("metrics_prom/prw2_stale.hex"))
}

/// Who asks.
#[derive(Clone, Copy)]
struct Peer {
    grant: Option<&'static str>,
    role: PrincipalRole,
    max_batches: u32,
}

const TENANT: Peer = Peer {
    grant: Some("tenant"),
    role: PrincipalRole::Tenant,
    max_batches: 16,
};

impl Peer {
    fn grant(self) -> Grant {
        self.grant.map_or_else(Grant::root, |it| {
            Grant::parse(it).expect("a grant that is valid")
        })
    }

    fn text(self, text: &[u8], format: TextFormat) -> Result<Decoded, PromError> {
        let (grant, run) = (self.grant(), RunId::new(RUN_ID).unwrap());
        self.text_with(text, format, &grant, run)
    }

    fn text_with(
        self,
        text: &[u8],
        format: TextFormat,
        grant: &Grant,
        run: RunId,
    ) -> Result<Decoded, PromError> {
        decode_text(
            text,
            format,
            grant,
            self.role,
            SCOPE,
            run,
            5,
            NOW_MS,
            self.max_batches,
        )
    }

    fn prw2(self, data: &[u8]) -> Result<Decoded, PromError> {
        let (grant, run) = (self.grant(), RunId::new(RUN_ID).unwrap());
        self.prw2_with(data, &grant, run)
    }

    fn prw2_with(self, data: &[u8], grant: &Grant, run: RunId) -> Result<Decoded, PromError> {
        decode_prw2(data, grant, self.role, SCOPE, run, 5, self.max_batches)
    }
}

fn float(bits: u64) -> f64 {
    f64::from_bits(bits)
}

/// One line for each sample, in the order of the batch: scope, name, labels, kind, time, start and value.
fn samples(batch: &Batch) -> Vec<String> {
    (0..batch.sample_count())
        .map(|at| {
            let labels: Vec<_> = (0..batch.sample_label_count(at).unwrap())
                .map(|label| {
                    let key = batch.sample_label_key(at, label).unwrap();
                    format!("{key}={}", batch.sample_label_value(at, label).unwrap())
                })
                .collect();
            let value = if let Some(CounterValue::Float(it)) = batch.sample_counter(at) {
                format!("{:?}", float(it.bits()))
            } else if let Some(GaugeValue::Float(it)) = batch.sample_gauge(at) {
                format!("{:?}", float(it.bits()))
            } else if let Some(it) = batch.sample_histogram(at) {
                let run = |run: Option<metrics_prom::BucketRun>| {
                    run.map(|it| format!("{}:{}", it.offset, it.count)).unwrap()
                };
                let positive: Vec<_> = (0..it.positive_runs)
                    .map(|index| run(batch.sample_positive_run(at, index)))
                    .collect();
                let negative: Vec<_> = (0..it.negative_runs)
                    .map(|index| run(batch.sample_negative_run(at, index)))
                    .collect();
                assert!(it.min.is_none() && it.max.is_none());
                format!(
                    "scale={} zero={}<={:e} count={} sum={:?} +[{}] -[{}]",
                    it.scale,
                    it.zero_count,
                    float(it.zero_threshold.bits()),
                    it.count,
                    float(it.sum.bits()),
                    positive.join(" "),
                    negative.join(" ")
                )
            } else {
                "ended".into()
            };
            format!(
                "{} {}{{{}}} {:?} @{} {} {value}",
                batch.sample_scope(at).unwrap(),
                batch.sample_name(at).unwrap(),
                labels.join(","),
                batch.sample_series_kind(at).unwrap(),
                batch.sample_timestamp_ms(at).unwrap(),
                batch
                    .sample_start_ms(at)
                    .map_or("start=?".into(), |it| format!("start={it}")),
            )
        })
        .collect()
}

/// The samples of all batches. Each has to be a frame that decodes to the same.
fn dump(decoded: &Decoded) -> Vec<String> {
    let mut lines = vec![];
    for index in 0..decoded.batch_count() {
        let frame = encode_batch(decoded, index).expect("a batch that can be encoded");
        let batch = Batch::decode(&frame).expect("a frame that can be decoded");
        assert_eq!(batch.run_id(), RUN_ID);
        assert_eq!(batch.batch_id(), 5 + u64::from(index));
        assert!(batch.sample_count() > 0);
        assert!(batch.encode().unwrap() == frame);
        lines.extend(samples(&batch));
    }
    assert!(encode_batch(decoded, decoded.batch_count()).is_err());
    lines
}

/// The counts of what was left out, then the scopes that lack something with why.
fn losses(decoded: &Decoded) -> String {
    let it = decoded.drops();
    assert_eq!(
        it.invalid_value_dropped(),
        it.invalid_value + it.negative_counter
    );
    let scopes: Vec<_> = (0..decoded.quality_count())
        .map(|at| {
            let quality = decoded.quality(at).unwrap().bits();
            assert!(quality != 0);
            format!(" {}:{quality}", decoded.quality_scope(at).unwrap())
        })
        .collect();
    // Only a gauge without a value is left out without its scope lacking something.
    assert!(it.total() > 0 || scopes.is_empty());
    assert!(it.total() == it.invalid_value || !scopes.is_empty());
    format!(
        "invalid={} negative={} time={} unsupported={} labels={} starts={}{}",
        it.invalid_value,
        it.negative_counter,
        it.timestamp,
        it.unsupported,
        it.labels,
        decoded.starts_discarded(),
        scopes.concat()
    )
}

const NO_LOSS: &str = "invalid=0 negative=0 time=0 unsupported=0 labels=0 starts=0";

fn prometheus(text: &str) -> Decoded {
    TENANT
        .text(text.as_bytes(), TextFormat::Prometheus)
        .unwrap_or_else(|error| panic!("{error:?}: {text}"))
}

fn openmetrics(text: &str) -> Decoded {
    TENANT
        .text(text.as_bytes(), TextFormat::OpenMetrics)
        .unwrap_or_else(|error| panic!("{error:?}: {text}"))
}

fn refusal(text: &str, format: TextFormat) -> PromError {
    TENANT
        .text(text.as_bytes(), format)
        .err()
        .unwrap_or_else(|| panic!("accepted: {text}"))
}

#[test]
fn openmetrics_folds_created_and_keeps_times() {
    let decoded = openmetrics(OPENMETRICS);
    let counter = "CumulativeCounterFloat @1767000060500";
    let gauge = "GaugeFloat @1767000060500 start=?";
    assert_eq!(
        dump(&decoded),
        [
            format!(
                "{SCOPE} http_requests_total{{code=200,method=GET}} {counter} start=1767000000250 1027.0"
            ),
            format!(
                "{SCOPE} http_requests_total{{code=500,method=POST}} {counter} start=1767000001125 3.0"
            ),
            format!("{SCOPE} http_requests_total{{code=200,method=PUT}} {counter} start=? 9.0"),
            format!("{SCOPE} temperature_celsius{{room=a\\b \"c\"}} {gauge} -3.5"),
            format!(
                "{SCOPE} latency_seconds_bucket{{le=0.1,path=/}} {counter} start=1767000000000 4.0"
            ),
            format!(
                "{SCOPE} latency_seconds_bucket{{le=+Inf,path=/}} {counter} start=1767000000000 6.0"
            ),
            format!("{SCOPE} latency_seconds_count{{path=/}} {counter} start=1767000000000 6.0"),
            format!("{SCOPE} latency_seconds_sum{{path=/}} {counter} start=1767000000000 1.75"),
            format!("{SCOPE} size_bytes{{quantile=0.5}} {gauge} 12.0"),
            format!("{SCOPE} size_bytes_count{{}} {counter} start=1767000000000 6.0"),
            format!("{SCOPE} size_bytes_sum{{}} {counter} start=1767000000000 72.0"),
            format!("{SCOPE} build_info{{version=1.2.3}} {gauge} 1.0"),
            format!("{SCOPE} queue_length{{}} {gauge} 5.0"),
        ]
    );
    assert_eq!(losses(&decoded), NO_LOSS);
}

#[test]
fn prometheus_text_keeps_history_and_leaves_out_what_is_no_value() {
    let decoded = prometheus(PROMETHEUS);
    let counter = format!("CumulativeCounterFloat @{NOW_MS} start=?");
    let gauge = format!("GaugeFloat @{NOW_MS} start=?");
    let past = "CumulativeCounterFloat @15000";
    assert_eq!(
        dump(&decoded),
        [
            format!("{SCOPE} node_cpu_seconds_total{{cpu=0,mode=idle}} {counter} 1835410.2"),
            format!("{SCOPE} node_cpu_seconds_total{{cpu=0,mode=user}} {counter} 48210.17"),
            format!("{SCOPE} node_load1{{}} {gauge} 0.42"),
            format!("{SCOPE} rpc_duration_seconds_bucket{{le=0.05}} {counter} 24054.0"),
            format!("{SCOPE} rpc_duration_seconds_bucket{{le=+Inf}} {counter} 144320.0"),
            format!("{SCOPE} rpc_duration_seconds_sum{{}} {counter} 53423.0"),
            format!("{SCOPE} rpc_duration_seconds_count{{}} {counter} 144320.0"),
            format!("{SCOPE} backfilled_total{{site=eu}} {past}00000000 start=? 10.0"),
            format!("{SCOPE} backfilled_total{{site=eu}} {past}00060000 start=? 25.0"),
            format!("{SCOPE} backfilled_total{{site=eu}} {past}00120000 start=? 4.0"),
            format!("{SCOPE} odd_values{{case=fine}} {gauge} -0.0"),
            format!("{SCOPE} broken_total{{}} {counter} 2.0"),
            format!("{SCOPE} untyped_total{{}} {gauge} 7.0"),
            format!("{SCOPE} utf8.name{{utf8 label=é}} {gauge} 1.0"),
        ]
    );
    assert_eq!(
        losses(&decoded),
        "invalid=3 negative=1 time=0 unsupported=0 labels=0 starts=0 tenant/service:16"
    );
}

/// `_created` may come before or after, name either side of a restart, or make no sense.
#[test]
fn the_start_of_a_sample_is_the_last_one_before_it() {
    let decoded = openmetrics(
        "# TYPE a counter\n\
         a_total{x=\"1\"} 5 10\n\
         a_created{x=\"1\"} 1\n\
         a_total{x=\"1\"} 2 30\n\
         a_created{x=\"1\"} 20.0004\n\
         a_total{x=\"2\"} 1 10\n\
         a_created{x=\"2\"} 11\n\
         a_total{x=\"3\"} 1 10\n\
         a_created{x=\"3\"} 0\n\
         a_total{x=\"4\"} 1 10\n\
         a_created{x=\"4\"} NaN\n\
         a_total{moq_scope=\"tenant/other\",x=\"1\"} 1 10\n\
         # TYPE b gauge\n\
         b_created 5 10\n\
         # EOF\n",
    );
    let line = |scope, x, at, start, value| {
        format!(
            "{scope} a_total{{x={x}}} CumulativeCounterFloat @{at} start={start} {value:?}",
            value = f64::from(value)
        )
    };
    assert_eq!(
        dump(&decoded),
        [
            line(SCOPE, 1, 10000, "1000", 5),
            line(SCOPE, 1, 30000, "20000", 2),
            line(SCOPE, 2, 10000, "?", 1),
            line(SCOPE, 3, 10000, "?", 1),
            line(SCOPE, 4, 10000, "?", 1),
            line("tenant/other", 1, 10000, "?", 1),
            format!("{SCOPE} b_created{{}} GaugeFloat @10000 start=? 5.0"),
        ]
    );
    assert_eq!(losses(&decoded), NO_LOSS.replace("starts=0", "starts=3"));
}

#[test]
fn created_lines_outside_time_are_discarded() {
    let decoded = openmetrics(
        "# TYPE a counter\n\
         a_total{x=\"1\"} 2 10\n\
         a_created{x=\"1\"} 1e300\n\
         # EOF\n",
    );
    assert_eq!(
        dump(&decoded),
        [format!(
            "{SCOPE} a_total{{x=1}} CumulativeCounterFloat @10000 start=? 2.0"
        )]
    );
    assert_eq!(losses(&decoded), NO_LOSS.replace("starts=0", "starts=1"));
}

#[test]
fn malformed_text_refuses_the_whole_request() {
    use TextFormat::{OpenMetrics, Prometheus};
    for line in [
        "a",
        "a ",
        "a x",
        "a 1 x",
        "a 1 1.5",
        "a 1 2 3",
        "1a 1",
        "a-b 1",
        "a{ 1",
        "a{b} 1",
        "a{b=} 1",
        "a{b=\"c} 1",
        "a{b=\"c\\\"} 1",
        "a{b=\"c\" d=\"e\"} 1",
        "a{b=\"c\",,d=\"e\"} 1",
        "a{b:c=\"d\"} 1",
        "a{=\"d\"} 1",
        "a{\"\"=\"d\"} 1",
        "a{b=\"1\",b=\"2\"} 1",
        "a{b=\"\",b=\"\"} 1",
        "a{moq_scope=\"tenant\",moq_scope=\"tenant\"} 1",
        "a{moq_scope=\"tenant//b\"} 1",
        "a{moq_scope=\"tenant/..\"} 1",
        "a{__name__=\"b\"} 1",
        "a{\"b\"} 1",
        "{} 1",
        "{b=\"c\"} 1",
        "a 1 # {} 1",
        "a 1\r",
        "# TYPE a",
        "# TYPE \"\" counter",
        "# TYPE \"a\"counter",
        "# TYPE a nonsense",
        "# TYPE a counter gauge",
        "# TYPE 1 counter",
    ] {
        let text = format!("fine 1\n{line}\n");
        assert_eq!(refusal(&text, Prometheus), PromError::Invalid, "{line}");
    }
    assert!(matches!(
        TENANT.text(b"a{b=\"\xff\"} 1\n", Prometheus),
        Err(PromError::InvalidUtf8)
    ));
    assert_eq!(refusal("a 1\n", OpenMetrics), PromError::Truncated);
    assert_eq!(refusal("", OpenMetrics), PromError::Truncated);
    assert_eq!(refusal("# EOF\na 1\n", OpenMetrics), PromError::Invalid);
    assert_eq!(refusal("a 1 x\n# EOF\n", OpenMetrics), PromError::Invalid);
    assert_eq!(
        refusal("a{b=\"c\"}1\n# EOF\n", OpenMetrics),
        PromError::Invalid
    );
    for text in ["", "\n \t\n", "# nothing\n#\n# HELP a\n", "# EOF"] {
        assert_eq!(prometheus(text).batch_count(), 0, "{text:?}");
    }
    // Blanks may be anywhere between tokens, and the last line may lack its end.
    assert_eq!(
        dump(&prometheus("\ta { b = \"c\" , }\t1  \t 7 ")),
        [format!("{SCOPE} a{{b=c}} GaugeFloat @7 start=? 1.0")]
    );
}

#[test]
fn metric_and_type_names_need_a_separator() {
    use TextFormat::{OpenMetrics, Prometheus};
    for text in [
        "foo-1\n",
        "foo.5\n",
        "foo+1\n",
        "# TYPE \"a\"counter\na 1\n",
    ] {
        assert!(
            matches!(
                TENANT.text(text.as_bytes(), Prometheus),
                Err(PromError::Invalid)
            ),
            "{text:?}"
        );
    }
    assert!(matches!(
        TENANT.text(b"a{b=\"c\"}1\n# EOF\n", OpenMetrics),
        Err(PromError::Invalid)
    ));
}

#[test]
fn empty_labels_do_not_consume_the_label_limit() {
    let labels: String = (0..64).map(|it| format!("l{it}=\"x\",")).collect();
    let decoded = prometheus(&format!("many{{{labels}empty=\"\"}} 1\n"));
    assert_eq!(decoded.batch_count(), 1);
    let frame = encode_batch(&decoded, 0).unwrap();
    let batch = Batch::decode(&frame).unwrap();
    assert_eq!(batch.sample_label_count(0).unwrap(), 64);
}

#[test]
fn unstorable_samples_are_counted_by_reason() {
    let many: String = (0..65).map(|it| format!("l{it}=\"x\",")).collect();
    let decoded = prometheus(&format!(
        "early 1 -1\n\
         internal{{__address__=\"x\"}} 1\n\
         newline{{a=\"b\\nc\"}} 1\n\
         long{{a=\"{}\",moq_scope=\"tenant/long\"}} 1\n\
         many{{{many}}} 1\n\
         {}{{moq_scope=\"tenant/long\"}} 1\n\
         empty{{a=\"\",moq_scope=\"\"}} 1e999\n\
         empty{{a=\"\",moq_scope=\"\"}} 1\n",
        "v".repeat(257),
        "n".repeat(257),
    ));
    assert_eq!(
        dump(&decoded),
        [format!(
            "{SCOPE} empty{{}} GaugeFloat @{NOW_MS} start=? 1.0"
        )]
    );
    assert_eq!(
        losses(&decoded),
        "invalid=1 negative=0 time=1 unsupported=0 labels=5 starts=0 tenant/long:4 tenant/service:28"
    );
    let decoded = openmetrics("early 1 -0.5\nlate 1 1e300\nnever 1 NaN\n# EOF\n");
    assert_eq!(decoded.drops().timestamp, 3);
}

/// A summary may be named like its own counts, and has no quantiles while it is idle.
#[test]
fn quantiles_are_gauges_and_may_have_no_value() {
    let decoded = openmetrics(
        "# TYPE a_count summary\n\
         a_count{quantile=\"0.5\"} -3 1\n\
         a_count{quantile=\"0.9\"} NaN 1\n\
         a_count_count 2 1\n\
         a_count_sum NaN 1\n\
         a_count_created 5\n\
         # EOF\n",
    );
    assert_eq!(
        dump(&decoded),
        [
            format!("{SCOPE} a_count{{quantile=0.5}} GaugeFloat @1000 start=? -3.0"),
            format!("{SCOPE} a_count_count{{}} CumulativeCounterFloat @1000 start=? 2.0"),
        ]
    );
    // Only the count could have had the start, and only the sum lacks something.
    assert_eq!(
        losses(&decoded),
        "invalid=2 negative=0 time=0 unsupported=0 labels=0 starts=1 tenant/service:16"
    );

    let labels = [(NAME, "a_count"), ("quantile", "0.5")];
    let samples = [
        sample((-3f64).to_bits(), 1, 0),
        sample(f64::NAN.to_bits(), 2, 0),
    ]
    .concat();
    let decoded = TENANT.prw2(&Request::one(5, &labels, &samples)).unwrap();
    assert_eq!(
        dump(&decoded),
        [format!(
            "{SCOPE} a_count{{quantile=0.5}} GaugeFloat @1 start=? -3.0"
        )]
    );
    assert_eq!(losses(&decoded), NO_LOSS.replace("invalid=0", "invalid=1"));
}

/// Appends a varint's field.
fn put(out: &mut Vec<u8>, field: u64, value: u64) {
    out.extend(fuzz::varint(field << 3));
    out.extend(fuzz::varint(value));
}

fn put_fixed(out: &mut Vec<u8>, field: u64, bits: u64) {
    out.extend(fuzz::varint(field << 3 | 1));
    out.extend(bits.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    out.extend(fuzz::varint(field << 3 | 2));
    out.extend(fuzz::varint(bytes.len() as u64));
    out.extend(bytes);
}

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

/// A writer of Remote Write 2.0, apart from the crate.
#[derive(Default)]
struct Request {
    symbols: Vec<String>,
    series: Vec<u8>,
}

impl Request {
    fn symbol(&mut self, text: &str) -> u64 {
        if self.symbols.is_empty() {
            self.symbols.push(String::new());
        }
        let at = self.symbols.iter().position(|it| it == text);
        at.unwrap_or_else(|| {
            self.symbols.push(text.into());
            self.symbols.len() - 1
        }) as u64
    }

    /// Adds a series of samples or histograms that are written already.
    fn series(&mut self, metric: u64, labels: &[(&str, &str)], samples: &[u8]) {
        let mut references = vec![];
        for (key, value) in labels {
            references.extend(fuzz::varint(self.symbol(key)));
            references.extend(fuzz::varint(self.symbol(value)));
        }
        let mut series = vec![];
        put_bytes(&mut series, 1, &references);
        series.extend(samples);
        if metric > 0 {
            let mut metadata = vec![];
            put(&mut metadata, 1, metric);
            put_bytes(&mut series, 5, &metadata);
        }
        put_bytes(&mut self.series, 5, &series);
    }

    /// Puts the symbols last if asked, which protobuf allows.
    fn bytes(&self, symbols_last: bool) -> Vec<u8> {
        let mut symbols = vec![];
        for text in &self.symbols {
            put_bytes(&mut symbols, 4, text.as_bytes());
        }
        if symbols_last {
            [&self.series[..], &symbols].concat()
        } else {
            [&symbols[..], &self.series].concat()
        }
    }

    fn one(metric: u64, labels: &[(&str, &str)], samples: &[u8]) -> Vec<u8> {
        let mut request = Request::default();
        request.series(metric, labels, samples);
        request.bytes(false)
    }
}

fn sample(bits: u64, at: i64, start: i64) -> Vec<u8> {
    let mut sample = vec![];
    put_fixed(&mut sample, 1, bits);
    put(&mut sample, 2, at as u64);
    if start != 0 {
        put(&mut sample, 3, start as u64);
    }
    let mut out = vec![];
    put_bytes(&mut out, 2, &sample);
    out
}

/// A native histogram of integers. Each span is a gap, or the first bucket, and the counts from there.
struct Native {
    schema: i64,
    zero: u64,
    count: Option<u64>,
    sum: f64,
    positive: Vec<(i32, Vec<u64>)>,
    negative: Vec<(i32, Vec<u64>)>,
}

impl Native {
    fn new(schema: i64, positive: &[(i32, &[u64])], negative: &[(i32, &[u64])]) -> Native {
        let own = |side: &[(i32, &[u64])]| side.iter().map(|it| (it.0, it.1.to_vec())).collect();
        Native {
            schema,
            zero: 0,
            count: None,
            sum: 1.0,
            positive: own(positive),
            negative: own(negative),
        }
    }

    fn bytes(&self, extra: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let sides = [(8, &self.negative), (11, &self.positive)];
        let total = sides.iter().flat_map(|it| it.1).flat_map(|it| &it.1);
        let mut out = vec![];
        put(
            &mut out,
            1,
            self.count.unwrap_or(self.zero + total.sum::<u64>()),
        );
        put_fixed(&mut out, 3, self.sum.to_bits());
        put(&mut out, 4, zigzag(self.schema));
        put_fixed(&mut out, 5, 2f64.powi(-128).to_bits());
        put(&mut out, 6, self.zero);
        for (field, side) in sides {
            let mut deltas = vec![];
            let mut before = 0;
            for (offset, counts) in side {
                let mut span = vec![];
                put(&mut span, 1, zigzag(i64::from(*offset)));
                put(&mut span, 2, counts.len() as u64);
                put_bytes(&mut out, field, &span);
                for count in counts {
                    deltas.extend(fuzz::varint(zigzag(*count as i64 - before)));
                    before = *count as i64;
                }
            }
            put_bytes(&mut out, field + 1, &deltas);
        }
        put(&mut out, 15, 2000);
        put(&mut out, 17, 1000);
        extra(&mut out);
        let mut message = vec![];
        put_bytes(&mut message, 3, &out);
        message
    }
}

const NAME: &str = "__name__";

#[test]
fn a_capture_of_prometheus_reads_as_it_was_scraped() {
    let decoded = TENANT.prw2(&first_capture()).unwrap();
    let lines = dump(&decoded);
    // Every series of the app has the labels that Prometheus gave it, and the external label is the scope.
    let find = |name: &str| -> Vec<&String> {
        let found: Vec<_> = lines
            .iter()
            .filter(|it| it.starts_with(&format!("{SCOPE} {name}{{")))
            .collect();
        assert!(!found.is_empty(), "{name}");
        found
    };
    let app = "instance=127.0.0.1:19101,job=app";
    let requests = find("app_requests_total");
    assert_eq!(
        *requests[0],
        format!(
            "{SCOPE} app_requests_total{{code=200,{app},method=GET}} CumulativeCounterFloat @1798613836923 start=1767000000250 104.0"
        )
    );
    assert!(find("app_latency_seconds_bucket").len() >= 3);
    for name in [
        "app_latency_seconds_bucket",
        "app_latency_seconds_count",
        "app_latency_seconds_sum",
        "app_size_bytes_count",
    ] {
        for line in find(name) {
            assert!(line.contains(" CumulativeCounterFloat "), "{line}");
        }
    }
    for name in [
        "app_size_bytes",
        "app_temperature_celsius",
        "app_build_info",
    ] {
        for line in find(name) {
            assert!(line.contains(" GaugeFloat ") && line.contains(" start=? "));
        }
    }
    // Two requests took 3.48 ms together. They are in buckets -73 and -72 of schema 3, which end at 1.79 and 1.95 ms.
    let native = find("prometheus_http_request_duration_seconds");
    let labels = "handler=/metrics,instance=127.0.0.1:19103,job=prometheus";
    assert!(native.contains(&&format!(
        "{SCOPE} prometheus_http_request_duration_seconds{{{labels}}} CumulativeHistogram @1798613836624 \
         start=1798613833386 scale=3 zero=0<=2.938735877055719e-39 count=2 sum=0.003483744 +[-74:1 -73:1] -[]"
    )));
    // The app shows a NaN in each scrape, which isn't the one that ends a series.
    let drops = decoded.drops();
    assert!(drops.invalid_value > 0 && drops.total() == drops.invalid_value);
    assert!(lines.iter().all(|it| !it.contains("app_not_a_number")));
}

#[test]
fn a_capture_of_a_lost_target_ends_its_series() {
    let decoded = TENANT.prw2(&stale_capture()).unwrap();
    let ended: Vec<_> = dump(&decoded)
        .into_iter()
        .filter(|it| it.ends_with(" ended"))
        .collect();
    assert_eq!(ended.len(), 13);
    let kind = |name: &str| -> BTreeSet<_> {
        let of_name = ended.iter().filter(|it| it.contains(&format!(" {name}{{")));
        let kinds = of_name.map(|it| it.split("} ").nth(1).unwrap().split(' ').next().unwrap());
        kinds.map(String::from).collect()
    };
    let only = |kind: &str| BTreeSet::from([kind.to_string()]);
    assert_eq!(kind("app_requests_total"), only("CumulativeCounterFloat"));
    assert_eq!(
        kind("app_latency_seconds_bucket"),
        only("CumulativeCounterFloat")
    );
    assert_eq!(kind("app_temperature_celsius"), only("GaugeFloat"));
    assert_eq!(kind("app_size_bytes"), only("GaugeFloat"));
    // Its scrape gave no type.
    assert_eq!(kind("app_not_a_number"), only("UntypedEndOfSeries"));
}

/// vmagent 1.158.0 only sends version 1, which has other fields.
#[test]
fn remote_write_1_is_refused_by_name() {
    let capture = unhex(include_str!("metrics_prom/vmagent.hex"));
    assert!(matches!(TENANT.prw2(&capture), Err(PromError::Unsupported)));
}

#[test]
fn types_decide_what_floats_and_stale_markers_are() {
    let one = 1f64.to_bits();
    let counter = "CumulativeCounterFloat";
    let gauge = "GaugeFloat";
    for (metric, name, kind, ended) in [
        (0, "a_total", gauge, "UntypedEndOfSeries"),
        (1, "a", counter, counter),
        (2, "a_total", gauge, gauge),
        (3, "a_bucket", counter, counter),
        (3, "a_count", counter, counter),
        (3, "a_sum", counter, counter),
        (3, "a_created", gauge, gauge),
        (3, "a", gauge, "CumulativeHistogram"),
        (4, "a_bucket", gauge, gauge),
        (5, "a", gauge, gauge),
        (5, "a_sum", counter, counter),
        (6, "a_info", gauge, gauge),
        (7, "a", gauge, gauge),
        (99, "a", gauge, "UntypedEndOfSeries"),
    ] {
        let samples = [sample(one, 10, 5), sample(STALE_NAN, 20, 5)].concat();
        let request = Request::one(metric, &[(NAME, name)], &samples);
        let start = if kind == counter { "5" } else { "?" };
        assert_eq!(
            dump(&TENANT.prw2(&request).unwrap()),
            [
                format!("{SCOPE} {name}{{}} {kind} @10 start={start} 1.0"),
                format!("{SCOPE} {name}{{}} {ended} @20 start=? ended"),
            ],
            "{metric} {name}"
        );
    }
}

#[test]
fn bad_samples_leave_the_others_of_their_series() {
    let samples = [
        sample(f64::NAN.to_bits(), 1, 0),
        sample(f64::INFINITY.to_bits(), 2, 0),
        sample(f64::NEG_INFINITY.to_bits(), 3, 0),
        // One bit away from the marker.
        sample(STALE_NAN ^ 1, 4, 0),
        sample(STALE_NAN | 1 << 63, 5, 0),
        sample((-1f64).to_bits(), 6, 0),
        sample(2f64.to_bits(), -7, 0),
        sample((-0f64).to_bits(), 8, 0),
        sample(3f64.to_bits(), 9, 10),
        sample(4f64.to_bits(), 10, 10),
    ]
    .concat();
    let decoded = TENANT
        .prw2(&Request::one(1, &[(NAME, "a_total")], &samples))
        .unwrap();
    let line = |rest: &str| format!("{SCOPE} a_total{{}} CumulativeCounterFloat {rest}");
    assert_eq!(
        dump(&decoded),
        [
            line("@8 start=? 0.0"),
            line("@9 start=? 3.0"),
            line("@10 start=10 4.0"),
        ]
    );
    assert_eq!(
        losses(&decoded),
        "invalid=5 negative=1 time=1 unsupported=0 labels=0 starts=1 tenant/service:24"
    );
}

#[test]
fn native_histograms_keep_their_buckets() {
    let read = |native: &Native| {
        let bytes = native.bytes(|_| {});
        let decoded = TENANT
            .prw2(&Request::one(3, &[(NAME, "h")], &bytes))
            .unwrap();
        dump(&decoded).pop().unwrap_or_else(|| losses(&decoded))
    };
    // Bucket 0 is above 1/2 and at most 1, and ours that has 1 is -1.
    let mut native = Native::new(0, &[(0, &[3, 0, 5]), (2, &[1])], &[(-1, &[2])]);
    native.zero = 7;
    assert_eq!(
        read(&native),
        format!(
            "{SCOPE} h{{}} CumulativeHistogram @2000 start=1000 scale=0 zero=7<=2.938735877055719e-39 count=18 sum=1.0 \
             +[-1:3 1:5 4:1] -[-2:2]"
        )
    );
    for schema in -4..=8 {
        let line = read(&Native::new(schema, &[(1, &[1])], &[]));
        assert!(line.contains(&format!(" scale={schema} ")) && line.ends_with("+[0:1] -[]"));
    }

    // Every wrong total, order, range or edge drops the histogram and nothing else.
    let mut wrong = vec![];
    for count in [0, 2] {
        let mut native = Native::new(0, &[(0, &[1])], &[]);
        native.count = Some(count);
        wrong.push(native);
    }
    for sum in [f64::NAN, f64::INFINITY] {
        let mut native = Native::new(0, &[(0, &[1])], &[]);
        native.sum = sum;
        wrong.push(native);
    }
    wrong.push(Native::new(0, &[(0, &[1]), (-1, &[1])], &[]));
    wrong.push(Native::new(0, &[(1025, &[1])], &[]));
    wrong.push(Native::new(0, &[(-128, &[1])], &[]));
    wrong.push(Native::new(0, &[(i32::MIN, &[1])], &[]));
    wrong.push(Native::new(0, &[(i32::MAX, &[1, 1, 1])], &[]));
    for native in wrong {
        assert!(read(&native).starts_with("invalid=1 negative=0 time=0 unsupported=0"));
    }
    for schema in [-53, -5, 9, i64::MAX, i64::MIN] {
        let line = read(&Native::new(schema, &[(0, &[1])], &[]));
        assert!(line.starts_with("invalid=0 negative=0 time=0 unsupported=1"));
    }

    type Extra = fn(&mut Vec<u8>);
    let unsupported: [Extra; 6] = [
        |out| put_fixed(out, 2, 1f64.to_bits()),
        |out| put_fixed(out, 7, 0),
        |out| put_bytes(out, 10, &1f64.to_le_bytes()),
        |out| put_bytes(out, 13, &1f64.to_le_bytes()),
        |out| put(out, 14, 3),
        |out| put_bytes(out, 16, &1f64.to_le_bytes()),
    ];
    for extra in unsupported {
        let bytes = Native::new(0, &[(0, &[1])], &[]).bytes(extra);
        let decoded = TENANT
            .prw2(&Request::one(3, &[(NAME, "h")], &bytes))
            .unwrap();
        assert_eq!((decoded.batch_count(), decoded.drops().unsupported), (0, 1));
    }
    let gauge = Native::new(0, &[(0, &[1])], &[]).bytes(|_| {});
    let decoded = TENANT
        .prw2(&Request::one(4, &[(NAME, "h")], &gauge))
        .unwrap();
    assert_eq!(decoded.drops().unsupported, 1);

    let mut stale = Native::new(0, &[], &[]);
    stale.sum = f64::from_bits(STALE_NAN);
    assert_eq!(
        read(&stale),
        format!("{SCOPE} h{{}} CumulativeHistogram @2000 start=? ended")
    );
}

/// More buckets than the wire carries come to the same ones at the finest scale that fits, by exact edges.
#[test]
fn wide_histograms_halve_their_scale_until_they_fit() {
    for (schema, first, buckets) in [
        (8, -500, 160),
        (8, -500, 161),
        (8, -501, 319),
        (8, -501, 320),
        (8, -500, 320),
        (8, -9999, 20000),
        (0, -127, 1151),
    ] {
        let counts: Vec<u64> = (0..buckets).map(|it| 1 + it % 3).collect();
        let native = Native::new(schema, &[(first, &counts)], &[(3, &[2])]);
        let decoded = TENANT
            .prw2(&Request::one(3, &[(NAME, "h")], &native.bytes(|_| {})))
            .unwrap();
        let line = dump(&decoded).pop().unwrap_or_else(|| losses(&decoded));
        let joined = |shift: i64| {
            let mut joined = std::collections::BTreeMap::new();
            for (at, count) in counts.iter().enumerate() {
                let offset = i64::from(first) + at as i64 - 1;
                *joined.entry(offset.div_euclid(1 << shift)).or_insert(0) += count;
            }
            joined
        };
        let shift = (0..).find(|shift| joined(*shift).len() <= 160).unwrap();
        assert_eq!(shift > 0, buckets > 160);
        let runs: Vec<_> = joined(shift)
            .iter()
            .map(|(at, n)| format!("{at}:{n}"))
            .collect();
        let negative = 2i64.div_euclid(1 << shift);
        assert!(
            line.contains(&format!(" scale={} ", schema - shift)),
            "{line}"
        );
        assert!(line.ends_with(&format!("+[{}] -[{negative}:2]", runs.join(" "))));
    }
}

#[test]
fn short_fields_and_interleaved_metadata_preserve_sample_order() {
    let names = [(NAME, "load"), ("z", "last"), ("a", "first")];
    let first = sample(1f64.to_bits(), 1, 0);
    let second = sample(2f64.to_bits(), 2, 0);
    let two = [&first[..], &second].concat();
    let expected = dump(&TENANT.prw2(&Request::one(2, &names, &two)).unwrap());
    for field in [15, 16] {
        for len in [0, 1, 127, 128] {
            let mut body = first.clone();
            put_bytes(&mut body, 5, &[8, 1]);
            put_bytes(&mut body, field, &vec![0xff; len]);
            body.extend(&second);
            let request = Request::one(2, &names, &body);
            assert_eq!(dump(&TENANT.prw2(&request).unwrap()), expected);
        }
    }
    for (bad, error) in [
        (&[2, 0][..], PromError::Invalid),
        (&[122, 0x80, 0][..], PromError::Invalid),
        (&[122, 127, 0][..], PromError::Truncated),
    ] {
        let body = [&first[..], bad].concat();
        let request = Request::one(0, &names, &body);
        assert_eq!(TENANT.prw2(&request).err(), Some(error));
    }
}

#[test]
fn malformed_requests_are_refused_whole() {
    let one = sample(1f64.to_bits(), 1, 0);
    let good = Request::one(1, &[(NAME, "a_total")], &one);
    assert!(TENANT.prw2(&good).is_ok());
    assert_eq!(TENANT.prw2(&[]).unwrap().batch_count(), 0);

    let refused = |data: &[u8]| {
        REQUEST_HEAP
            .check(data.len(), || TENANT.prw2(data))
            .err()
            .expect("a refusal")
    };
    let mut both = one.clone();
    both.extend(Native::new(0, &[(0, &[1])], &[]).bytes(|_| {}));
    let requests = [
        Request::one(1, &[], &one),
        Request::one(1, &[(NAME, "")], &one),
        Request::one(1, &[(NAME, "a"), (NAME, "a")], &one),
        Request::one(1, &[(NAME, "a"), ("b", "1"), ("b", "2")], &one),
        Request::one(1, &[(NAME, "a"), ("", "1")], &one),
        Request::one(1, &[(NAME, "a"), ("moq_scope", "tenant//x")], &one),
        Request::one(3, &[(NAME, "a")], &both),
        // Without the empty first symbol, one label reference too many, one that is out of range.
        good[2..].to_vec(),
        [&good[..], &[0x2a, 3, 0x0a, 1, 1]].concat(),
        [&good[..], &[0x2a, 4, 0x0a, 2, 1, 99]].concat(),
        // A group, a field 0, an overlong varint, and the value of a sample as an integer.
        [&good[..], &[0x33]].concat(),
        [&good[..], &[0x00, 0]].concat(),
        [&good[..], &[0x30, 0x80, 0]].concat(),
        [&good[..], &[0x2a, 8, 0x0a, 2, 1, 2, 0x12, 2, 0x08, 1]].concat(),
    ];
    for (at, request) in requests.iter().enumerate() {
        assert_eq!(refused(request), PromError::Invalid, "{at}");
    }
    assert_eq!(refused(&[0x22, 0, 0x22, 1, 0xff]), PromError::InvalidUtf8);
    assert_eq!(refused(&good[..good.len() - 1]), PromError::Truncated);
    for field in 1..=3 {
        assert_eq!(refused(&[field << 3 | 2, 0]), PromError::Unsupported);
    }
    // Fields that this version doesn't know are passed over.
    let unknown = [&good[..], &[0x32, 1, 0, 0x38, 1, 0x3d, 1, 2, 3, 4]].concat();
    assert_eq!(
        dump(&TENANT.prw2(&unknown).unwrap()),
        dump(&TENANT.prw2(&good).unwrap())
    );
}

/// Who may write what is the same in both formats, whatever becomes of the sample.
#[test]
fn a_scope_or_name_that_the_peer_may_not_write_refuses_the_request() {
    let peer = |grant, role| Peer {
        grant,
        role,
        max_batches: 1,
    };
    let tenant = PrincipalRole::Tenant;
    let relay = PrincipalRole::Relay;
    let system = PrincipalRole::System;
    for (who, scope, name, allowed) in [
        (TENANT, "", "up", true),
        (TENANT, "tenant", "up", true),
        (TENANT, "tenant/other", "up", true),
        (TENANT, "other", "up", false),
        (TENANT, "tenants", "up", false),
        (TENANT, "tenant\\/x", "up", false),
        (TENANT, "", "moq", false),
        (TENANT, "", "moq.session.count", false),
        (TENANT, "", "moq_session_count", true),
        (peer(None, tenant), "anyone", "up", true),
        (peer(None, tenant), ".self", "up", false),
        (peer(None, tenant), ".self/node", "up", false),
        (peer(None, tenant), "a/.self", "up", true),
        (peer(None, tenant), "anyone", "moq.x", false),
        (peer(Some("tenant"), relay), "", "moq.x", true),
        (peer(Some("other"), relay), "", "moq.x", false),
        (peer(None, relay), ".self/node", "moq.x", false),
        (peer(None, system), ".self/node", "moq.x", true),
        (peer(Some("tenant"), system), ".self/node", "moq.x", false),
    ] {
        let case = format!("{:?} {:?} {scope} {name}", who.grant, who.role);
        let check = |form: &str, result: Result<Decoded, PromError>, stored: u32| match result {
            Ok(it) => {
                assert!(allowed, "{case} by {form}");
                assert_eq!(dump(&it).len() as u32, stored);
            }
            Err(error) => {
                assert!(!allowed, "{case} by {form}");
                assert_eq!(error, PromError::Unauthorized, "{case} by {form}");
            }
        };
        let escaped = scope.replace('\\', "\\\\");
        let labels = format!("{{\"{name}\",moq_scope=\"{escaped}\"}}");
        for (value, stored) in [("1", 2), ("NaN", 1), ("1 -5", 1)] {
            let text = format!("fine 1\n{labels} {value}\n")
                .replace("fine", "{\"fine\",moq_scope=\"SAFE\"}");
            // A line that this peer may write comes first, so that a refusal takes it along.
            let safe = if allowed {
                &escaped
            } else {
                who.grant.unwrap_or("anyone")
            };
            let text = text.replace("SAFE", safe);
            check(
                "text",
                who.text(text.as_bytes(), TextFormat::Prometheus),
                stored,
            );
        }
        let created = format!(
            "# TYPE \"{}\" counter\n{labels} 5\n# EOF\n",
            name.trim_end_matches("_created")
        );
        check(
            "type",
            who.text(created.as_bytes(), TextFormat::OpenMetrics),
            1,
        );

        let pairs = [(NAME, name), ("moq_scope", scope)];
        let one = sample(1f64.to_bits(), 1, 0);
        check("remote write", who.prw2(&Request::one(1, &pairs, &one)), 1);
        let bad = sample(f64::NAN.to_bits(), 1, 0);
        check(
            "a dropped sample",
            who.prw2(&Request::one(1, &pairs, &bad)),
            0,
        );
        check("no sample", who.prw2(&Request::one(1, &pairs, &[])), 0);
    }
    // A start is about a series too, even if nothing else is.
    let text = "# TYPE a counter\na_created{moq_scope=\"other\"} 5\n# EOF\n";
    assert_eq!(
        refusal(text, TextFormat::OpenMetrics),
        PromError::Unauthorized
    );
}

/// Requests over one limit of a batch go on in the next, and those over the caller's limit are refused.
#[test]
fn long_requests_split_into_batches_that_can_be_encoded() {
    let count = |text: &str| {
        let decoded = prometheus(text);
        (decoded.batch_count(), dump(&decoded).len())
    };
    let lines = |samples: usize, line: &dyn Fn(usize) -> String| -> String {
        (0..samples).map(line).collect()
    };
    let plain = |samples| lines(samples, &|at| format!("m{} {at}\n", at % 7));
    assert_eq!(count(&plain(1024)), (1, 1024));
    assert_eq!(count(&plain(1025)), (2, 1025));

    // More distinct strings than a dictionary holds, then more bytes than a batch does.
    let labels = |at: usize, value: &str| -> String {
        (0..16)
            .map(|it| format!("k{it}=\"{at}-{it}{value}\","))
            .collect()
    };
    let (batches, samples) = count(&lines(600, &|at| format!("m{{{}}} 1\n", labels(at, ""))));
    assert!(batches > 1 && samples == 600);
    let long = "v".repeat(240);
    let (batches, samples) = count(&lines(400, &|at| format!("m{{{}}} 1\n", labels(at, &long))));
    assert!(batches > 1 && samples == 400);
    // Series that only differ in one label share the rest, so they still fill a batch.
    let shared = labels(0, "");
    let text = lines(1024, &|at| format!("m{{{shared}n=\"{at}\"}} 1\n"));
    assert!(count(&text).0 <= 3);

    let narrow = Peer {
        max_batches: 1,
        ..TENANT
    };
    let format = TextFormat::Prometheus;
    assert!(narrow.text(plain(1024).as_bytes(), format).is_ok());
    assert!(matches!(
        narrow.text(plain(1025).as_bytes(), format),
        Err(PromError::Limit)
    ));
    let none = Peer {
        max_batches: 0,
        ..TENANT
    };
    assert!(matches!(none.text(b"a 1", format), Err(PromError::Limit)));
    let created = lines(1025, &|at| format!("a_created{{x=\"{at}\"}} 1\n"));
    let created = format!("# TYPE a counter\n{created}# EOF\n");
    assert!(matches!(
        narrow.text(created.as_bytes(), TextFormat::OpenMetrics),
        Err(PromError::Limit)
    ));
    let large = vec![b'\n'; 8 * 1024 * 1024 + 1];
    assert!(TENANT.text(&large[1..], format).is_ok());
    assert!(matches!(TENANT.text(&large, format), Err(PromError::Limit)));
    assert!(matches!(TENANT.prw2(&large), Err(PromError::Limit)));

    let scopes = |samples| {
        lines(samples, &|at| {
            format!("a{{moq_scope=\"tenant/{at}\"}} +Inf\n")
        })
    };
    assert_eq!(prometheus(&scopes(1024)).quality_count(), 1024);
    assert_eq!(refusal(&scopes(1025), format), PromError::Limit);
}

#[test]
fn dictionary_limits_count_text_across_groups_and_symbol_aliases() {
    // Eight keys, scope and name, then 4,086 distinct values. Prefixes,
    // escapes and repeated values exercise both edges of a trie branch.
    let one = Peer {
        max_batches: 1,
        ..TENANT
    };
    let mut text = String::new();
    let mut request = Request::default();
    let mut distinct = BTreeSet::from([SCOPE.to_owned(), "m".into()]);
    for i in 0..511 {
        let values: Vec<_> = (0..8)
            .map(|j| {
                let v = (8 * i + j).min(4085);
                (format!("k{j}"), format!("v\\{v}"))
            })
            .collect();
        let mut labels = vec![(NAME, "m")];
        let mut pairs = vec![];
        for (k, v) in &values {
            distinct.extend([k.clone(), v.clone()]);
            labels.push((k.as_str(), v.as_str()));
            pairs.push(format!("{k}={v:?}"));
        }
        text.push_str(&format!("m{{{}}} 0 1\n", pairs.join(",")));
        request.series(2, &labels, &sample(0, 1, 0));
    }
    assert_eq!(distinct.len(), 4096);
    let full = one.text(text.as_bytes(), TextFormat::Prometheus).unwrap();
    assert_eq!(full.batch_count(), 1);
    // An alternative symbol for the same value must not force a split.
    let alias = request.symbols.len() as u64;
    request.symbols.push("v\\0".into());
    let mut refs = vec![];
    for index in [
        request.symbol(NAME),
        request.symbol("m"),
        request.symbol("k0"),
        alias,
    ] {
        refs.extend(fuzz::varint(index));
    }
    let mut series = vec![];
    put_bytes(&mut series, 1, &refs);
    series.extend(sample(0, 1, 0));
    put_bytes(&mut request.series, 5, &series);
    text.push_str("m{k0=\"v\\\\0\"} 0 1\n");
    let full = one.text(text.as_bytes(), TextFormat::Prometheus).unwrap();
    let remote = TENANT.prw2(&request.bytes(true)).unwrap();
    assert_eq!(remote.batch_count(), 1);
    assert_eq!(
        encode_batch(&full, 0).unwrap(),
        encode_batch(&remote, 0).unwrap()
    );
    text.push_str("m{k0=\"extra\"} 0 1\n");
    request.series(2, &[(NAME, "m"), ("k0", "extra")], &sample(0, 1, 0));
    assert!(matches!(
        one.text(text.as_bytes(), TextFormat::Prometheus),
        Err(PromError::Limit)
    ));
    let split = prometheus(&text);
    assert_eq!(split.batch_count(), 2);
    assert_eq!(
        dump(&split),
        dump(&TENANT.prw2(&request.bytes(false)).unwrap())
    );
    assert_eq!(
        Batch::decode(&encode_batch(&split, 0).unwrap())
            .unwrap()
            .sample_count(),
        512
    );
}

fn dictionary_line(i: usize) -> String {
    let labels: Vec<_> = (0..8).map(|j| format!("k{j}=\"v{i}-{j}\"")).collect();
    format!("m{{{}}} 1\n", labels.join(","))
}

#[test]
fn refused_allocations_while_indexing_committed_groups() {
    // Each group contributes eight new values after the first ten common
    // strings. The 511th line forces the first exact count, then rollover.
    let prefix: String = (0..510).map(dictionary_line).collect();
    let full = format!("{prefix}{}", dictionary_line(510));
    let read = |input: &str| TENANT.text(input.as_bytes(), TextFormat::Prometheus);
    let allocations = |input| {
        let before = alloc::allocations();
        let result = read(input).unwrap();
        (result.batch_count(), alloc::allocations() - before)
    };
    let (first, start) = allocations(&prefix);
    let (last, end) = allocations(&full);
    assert_eq!((first, last), (1, 2));
    assert!(end > start);
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        for after in start..end {
            alloc::leaks_nothing(|| {
                let (result, refused) = alloc::refuse(after, refusal, || read(&full));
                assert!(refused > 0);
                assert!(matches!(result, Err(PromError::Allocation)));
            });
        }
    }
}

/// The last appended group can differ from the series currently receiving
/// points. Splitting that series at any sample must preserve all wire frames.
#[test]
fn repeated_series_keep_the_same_batch_charges() {
    let keys: Vec<_> = (0..10).map(|i| format!("key{i}")).collect();
    let labels = |name| {
        let mut pairs = vec![(NAME, name)];
        pairs.extend(keys.iter().map(|key| (key.as_str(), name)));
        pairs
    };
    let mut together = Request::default();
    let mut separate = Request::default();
    for name in ["a", "b"] {
        let point = sample(0, 0, 0);
        together.series(2, &labels(name), &point);
        separate.series(2, &labels(name), &point);
    }
    let mut repeated = vec![];
    for at in 1..=430 {
        let point = sample(1f64.to_bits(), at, 0);
        repeated.extend(&point);
        separate.series(2, &labels("a"), &point);
    }
    together.series(2, &labels("a"), &repeated);
    let request = together.bytes(true);
    let decoded = TENANT.prw2(&request).unwrap();
    // Packing is keyed by the active batch dictionary, so the interleaved a/b groups stay admitted together.
    assert_eq!(decoded.batch_count(), 1);
    assert_eq!(
        answer(Ok(decoded)),
        answer(TENANT.prw2(&separate.bytes(false)))
    );
    let one = Peer {
        max_batches: 1,
        ..TENANT
    };
    assert!(one.prw2(&request).is_ok());

    let compact_labels = |name| [(NAME, name)];
    let mut exact = Request::default();
    for name in ["a", "b"] {
        exact.series(2, &compact_labels(name), &sample(0, 0, 0));
    }
    let mut exact_points = Vec::new();
    for at in 1..=1022 {
        exact_points.extend(sample(1f64.to_bits(), at, 0));
    }
    exact.series(2, &compact_labels("a"), &exact_points);
    let exact_decoded = one.prw2(&exact.bytes(true)).unwrap();
    assert_eq!(exact_decoded.batch_count(), 1);
    assert_eq!(dump(&exact_decoded).len(), 1024);
    exact.series(2, &compact_labels("a"), &sample(1f64.to_bits(), 1023, 0));
    assert!(matches!(
        one.prw2(&exact.bytes(true)),
        Err(PromError::Limit)
    ));

    // Text interleaves the same two label sets and reaches the exact sample limit in one batch.
    let mut text = String::from("a 1\nb 1\n");
    for _ in 0..1022 {
        text.push_str("a 1\n");
    }
    let exact = one.text(text.as_bytes(), TextFormat::Prometheus).unwrap();
    assert_eq!(exact.batch_count(), 1);
    assert_eq!(dump(&exact).len(), 1024);
    text.push_str("a 1\n");
    assert!(matches!(
        one.text(text.as_bytes(), TextFormat::Prometheus),
        Err(PromError::Limit)
    ));
}

fn excessive_indexes() -> [Vec<u8>; 3] {
    // Two bytes per empty entry. Neither symbols nor spans require data to fill the index.
    let spans = |tag| {
        let hist = Native::new(0, &[], &[]).bytes(|out| out.extend([tag, 0].repeat(65_537)));
        Request::one(3, &[(NAME, "h")], &hist)
    };
    [
        [0x22, 0].repeat(TENANT.max_batches as usize * 4096 + 1),
        spans(0x42),
        spans(0x5a),
    ]
}

#[test]
fn empty_symbols_and_spans_cannot_amplify_the_request() {
    for input in excessive_indexes() {
        assert!(matches!(
            REQUEST_HEAP.check(input.len(), || TENANT.prw2(&input)),
            Err(PromError::Limit)
        ));
    }
    let one = Peer {
        max_batches: 1,
        ..TENANT
    };
    assert!(one.prw2(&[0x22, 0].repeat(4096)).is_ok());
    assert!(matches!(
        one.prw2(&[0x22, 0].repeat(4097)),
        Err(PromError::Limit)
    ));
    let unlimited = Peer {
        max_batches: u32::MAX,
        ..TENANT
    };
    assert!(matches!(
        unlimited.prw2(&[0x22, 0].repeat(8 * 1024 * 1024 / 16 + 1)),
        Err(PromError::Limit)
    ));
}

#[test]
fn the_densest_requests_fit_the_heap_limit() {
    let text = |input: String| {
        let read = || TENANT.text(input.as_bytes(), TextFormat::Prometheus);
        REQUEST_HEAP.check(input.len(), read).unwrap();
    };
    let prw2 = |input: Vec<u8>| {
        REQUEST_HEAP
            .check(input.len(), || TENANT.prw2(&input))
            .unwrap();
    };
    text("a 1".into());
    let hex = |count| (0..count).map(|at| format!("{at:x}"));
    for count in [1, 2, 3, 5, 9, 17, 33, 65, 129, 257, 513, 1024, 1025, 4097] {
        text("a 1\n".repeat(count));
        text(hex(count).map(|name| format!("a{name} 1\n")).collect());
        text(
            hex(count)
                .map(|it| format!("a{{b=\"{it}\"}} 1\n"))
                .collect(),
        );
        prw2([0x22, 0].repeat(count)); // Empty symbols.
        for (metric, sample) in [(2, 0x12), (3, 0x1a)] {
            prw2(Request::one(
                metric,
                &[(NAME, "a")],
                &[sample, 0].repeat(count),
            ));
            let mut series = Request::default();
            for name in hex(count) {
                series.series(metric, &[(NAME, &format!("a{name}"))], &[sample, 0]);
            }
            prw2(series.bytes(false));
        }
        if count <= 63 {
            let pairs: Vec<_> = hex(count).map(|it| format!("a{it}=\"b\"")).collect();
            text(format!("a{{{}}} 1", pairs.join(",")));
        }
        if count <= 129 {
            let native = Native::new(0, &[(0, &vec![1; count])], &[]).bytes(|_| {});
            prw2(Request::one(3, &[(NAME, "a")], &native));
        }
    }
}

#[test]
fn empty_label_keys_are_validated_once_per_series() {
    let keys: Vec<_> = (0..128).rev().map(|at| format!("k{at}")).collect();
    let measure = |count, empty| {
        let mut labels = vec![(NAME, "a")];
        if empty {
            labels.extend(keys.iter().map(|key| (&key[..], "")));
        }
        let input = Request::one(2, &labels, &sample(1f64.to_bits(), 1, 0).repeat(count));
        let before = alloc::allocations();
        let decoded = TENANT.prw2(&input).unwrap();
        let calls = alloc::allocations() - before;
        assert_eq!(dump(&decoded).len(), count);
        calls
    };
    // Empty values disappear. Only the one-time series validation may cost extra.
    assert_eq!(
        measure(128, true) - measure(1, true),
        measure(128, false) - measure(1, false)
    );
    let duplicate = Request::one(2, &[(NAME, "a"), ("z", ""), ("z", "v")], &[]);
    assert!(matches!(TENANT.prw2(&duplicate), Err(PromError::Invalid)));
}

/// A few bytes of references can't make more memory than the batches may have.
#[test]
fn repeated_symbols_are_bounded_by_the_batches() {
    let mut request = Request::default();
    let long = "x".repeat(250);
    let values: Vec<_> = (0..60).map(|at| format!("{at:02}{long}")).collect();
    let keys: Vec<_> = (0..60).map(|at| format!("k{at:02}")).collect();
    let mut labels = vec![(NAME, "a")];
    labels.extend(keys.iter().zip(&values).map(|(k, v)| (&k[..], &v[..])));
    let samples: Vec<_> = (0..200_000).flat_map(|_| [0x12, 0]).collect();
    request.series(2, &labels, &samples);
    let data = request.bytes(false);
    let before = alloc::live();
    assert!(matches!(TENANT.prw2(&data), Err(PromError::Limit)));
    assert_eq!(alloc::live(), before);

    // Series without samples store nothing, but their texts still have to be read.
    let mut request = Request::default();
    for _ in 0..10_000 {
        request.series(2, &labels, &[]);
    }
    assert!(matches!(
        TENANT.prw2(&request.bytes(false)),
        Err(PromError::Limit)
    ));
}

/// What is left out can't cost more than its own few bytes, so this has no labels made for each sample.
#[test]
fn dropped_samples_make_no_labels() {
    let mut request = Request::default();
    let labels: Vec<_> = (0..60).map(|at| format!("k{at:02}")).collect();
    let labels: Vec<_> = labels
        .iter()
        .map(|key| (&key[..], "x"))
        .chain([(NAME, "a")])
        .collect();
    let count = 100_000;
    request.series(2, &labels, &sample(f64::NAN.to_bits(), 1, 0).repeat(count));
    let data = request.bytes(false);
    let before = alloc::allocations();
    let decoded = TENANT.prw2(&data).unwrap();
    assert_eq!(decoded.drops().invalid_value, count as u64);
    assert!(alloc::allocations() - before < 1_000);
}

/// Random requests against a model of what they mean.
#[test]
fn seeded_requests_read_as_they_were_written() {
    fuzz::cases("remote write", 1500, |rng| {
        let mut request = Request::default();
        let mut expected = vec![];
        let mut dropped = 0;
        for at in 0..1 + rng.below(6) {
            let metric = rng.below(3);
            let name = format!("m{at}");
            let site = format!("s{}", rng.below(3));
            let scope = *rng.pick(&["tenant", "tenant/a", SCOPE]);
            let mut labels = vec![(NAME, &name[..]), ("site", &site), ("moq_scope", scope)];
            rng.shuffle(&mut labels);
            let mut samples = vec![];
            for step in 0..rng.below(4) {
                let bits = match rng.below(6) {
                    0 => STALE_NAN,
                    1 => rng.next(),
                    _ => (rng.wide() as f64 / 8.0).to_bits(),
                };
                let time = 1000 * (step + 1);
                let start = rng.below(2) * (time - rng.below(500));
                samples.extend(sample(bits, time as i64, start as i64));
                let is_counter = metric == 1;
                let kind = ["GaugeFloat", "CumulativeCounterFloat", "GaugeFloat"][metric as usize];
                let series = format!("{scope} {name}{{site={site}}}");
                let value = f64::from_bits(bits);
                if bits == STALE_NAN {
                    let kind = if metric == 0 {
                        "UntypedEndOfSeries"
                    } else {
                        kind
                    };
                    expected.push(format!("{series} {kind} @{time} start=? ended"));
                } else if !value.is_finite() || (is_counter && value < 0.0) {
                    dropped += 1;
                } else {
                    let start = if is_counter && start > 0 {
                        start.to_string()
                    } else {
                        "?".into()
                    };
                    let value = if is_counter { value + 0.0 } else { value };
                    expected.push(format!("{series} {kind} @{time} start={start} {value:?}"));
                }
            }
            request.series(metric, &labels, &samples);
        }
        let bytes = request.bytes(rng.one_in(2));
        let decoded = REQUEST_HEAP
            .check(bytes.len(), || TENANT.prw2(&bytes))
            .unwrap();
        let mut got = dump(&decoded);
        got.sort();
        expected.sort();
        assert_eq!(got, expected);
        assert_eq!(decoded.drops().invalid_value_dropped(), dropped);
    });
}

/// Rust's own reader of floats is the oracle for values, and for times in seconds.
#[test]
fn numbers_read_to_the_nearest() {
    fuzz::cases("numbers", 3000, |rng| {
        let value = f64::from_bits(rng.next());
        let millis = rng.below(1 << 41);
        if !value.is_finite() {
            return;
        }
        let time = match rng.below(3) {
            0 => format!("{}.{:03}", millis / 1000, millis % 1000),
            1 => format!("{:e}", millis as f64 / 1000.0),
            _ => format!("{}", millis as f64 / 1000.0),
        };
        let text = match rng.below(3) {
            0 => format!("{value:?}"),
            1 => format!("{value:e}"),
            _ => format!("{value}"),
        };
        let input = format!("a {text} {time}\n# EOF\n");
        let lines = dump(&REQUEST_HEAP.check(input.len(), || openmetrics(&input)));
        assert_eq!(
            lines,
            [format!(
                "{SCOPE} a{{}} GaugeFloat @{millis} start=? {value:?}"
            )]
        );
    });
}

fn is_refusal(error: &PromError) -> bool {
    *error == PromError::Allocation
}

/// Each allocation of a call is refused in turn, so the inputs are short and have one of everything.
fn sweep_text(name: &'static str, text: &str, format: TextFormat) {
    let grant = TENANT.grant();
    alloc::sweep(
        name,
        || (),
        || RunId::new(RUN_ID).unwrap(),
        |_, run| TENANT.text_with(text.as_bytes(), format, &grant, run),
        is_refusal,
        |_, decoded| decoded.map(|it| (dump(&it), losses(&it))),
    );
}

fn sweep_prw2(name: &'static str, data: &[u8]) {
    let grant = TENANT.grant();
    alloc::sweep(
        name,
        || (),
        || RunId::new(RUN_ID).unwrap(),
        |_, run| TENANT.prw2_with(data, &grant, run),
        is_refusal,
        |_, decoded| decoded.map(|it| (dump(&it), losses(&it))),
    );
}

#[test]
fn refused_allocations_in_openmetrics_leak_nothing() {
    sweep_text("openmetrics", OPENMETRICS, TextFormat::OpenMetrics);
}

#[test]
fn refused_allocations_in_prometheus_text_leak_nothing() {
    sweep_text("prometheus", PROMETHEUS, TextFormat::Prometheus);
}

#[test]
fn refused_allocations_in_remote_write_leak_nothing() {
    let mut request = Request::default();
    let labels = [(NAME, "a_total"), ("site", "x"), ("moq_scope", "tenant/a")];
    let samples = [
        1f64.to_bits(),
        STALE_NAN,
        f64::NAN.to_bits(),
        (-1f64).to_bits(),
    ];
    let samples: Vec<_> = samples.iter().flat_map(|it| sample(*it, 9, 5)).collect();
    for metric in [0, 1, 2] {
        request.series(metric, &labels, &samples);
    }
    request.series(3, &[(NAME, "h")], &{
        let mut fine = Native::new(3, &[(0, &[1, 2])], &[(0, &[1]), (3, &[4])]).bytes(|_| {});
        fine.extend(Native::new(99, &[], &[]).bytes(|_| {}));
        fine
    });
    let long = "v".repeat(257);
    request.series(1, &[(NAME, "a"), ("a", &long)], &samples);
    sweep_prw2("remote write", &request.bytes(false));
}

#[test]
fn refused_allocations_in_a_wide_histogram_leak_nothing() {
    let native = Native::new(3, &[(0, &[1; 161])], &[(0, &[1])]).bytes(|_| {});
    sweep_prw2(
        "a wide histogram",
        &Request::one(3, &[(NAME, "h"), ("a", "b")], &native),
    );
    let decoded = prometheus("a 1\n");
    alloc::sweep(
        "encode_batch",
        || (),
        || (),
        |_, _| encode_batch(&decoded, 0),
        is_refusal,
        |_, frame| frame,
    );
    // The scope of a grant is the one allocation whose refusal gives no reason.
    alloc::sweep(
        "Grant::parse",
        || (),
        || (),
        |_, _| Grant::parse("tenant").ok_or(()),
        |_| true,
        |_, grant| grant.is_some(),
    );
}

/// All that is said about a request, or its error. wasm32 has to say the same.
fn answer(result: Result<Decoded, PromError>) -> String {
    match result {
        Err(error) => {
            assert!(error != PromError::Allocation);
            format!("{error:?}")
        }
        Ok(decoded) => {
            dump(&decoded);
            let frames = (0..decoded.batch_count()).map(|at| {
                let frame = encode_batch(&decoded, at).unwrap();
                frame
                    .iter()
                    .map(|it| format!("{it:02x}"))
                    .collect::<String>()
            });
            format!(
                "{}|{}",
                losses(&decoded),
                frames.collect::<Vec<_>>().join(",")
            )
        }
    }
}

const QUESTIONS: [&str; 3] = ["openmetrics", "prometheus", "prw2"];

fn ask(question: &str, input: &[u8]) -> String {
    let (short, long) = REQUEST_HEAP.check(input.len(), || match question {
        "openmetrics" => (
            openmetrics_case(input),
            TENANT.text(input, TextFormat::OpenMetrics),
        ),
        "prometheus" => (
            prometheus_case(input),
            TENANT.text(input, TextFormat::Prometheus),
        ),
        _ => (prw2_case(input), TENANT.prw2(input)),
    });
    assert_eq!(short >= 0x100, long.is_ok());
    answer(long)
}

fn golden(question: &str) -> Vec<Vec<u8>> {
    match question {
        "openmetrics" => vec![OPENMETRICS.into()],
        "prometheus" => vec![PROMETHEUS.into()],
        _ => {
            let native = Native::new(2, &[(-3, &[1, 4]), (1, &[2])], &[(5, &[1])]);
            vec![
                first_capture(),
                stale_capture(),
                Request::one(3, &[(NAME, "h"), ("a", "b")], &native.bytes(|_| {})),
            ]
        }
    }
}

fn mutated(rng: &mut fuzz::Rng, mut send: impl FnMut(&'static str, &[u8], String)) {
    let question = *rng.pick(&QUESTIONS);
    let golden = golden(question);
    let input = rng.pick(&golden).clone();
    let input = fuzz::mutate(rng, &input);
    let said = ask(question, &input);
    send(question, &input, said);
}

#[test]
fn mutated_requests_fail_or_give_batches_that_encode() {
    let mut accepted = 0;
    fuzz::cases("request mutations", 3000, |rng| {
        mutated(rng, |_, _, said| accepted += u32::from(said.contains('|')));
    });
    assert!(accepted > 0 || std::env::var("METRICS_FUZZ_SEED").is_ok());
}

/// Write the same corpus on either revision to compare exact errors, losses and frames.
fn generated_requests(parity: &mut fuzz::Parity) {
    for seed in 0..fuzz::iterations(64) {
        let rng = &mut fuzz::Rng::new(seed);
        let mut request = Request::default();
        let mut text = String::from("# TYPE load counter\n");
        for i in 0..1 + rng.below(5) {
            let host = format!("host{i}");
            let mut labels = vec![(NAME, "load_total"), ("host", &host), ("empty", "")];
            let scope = *rng.pick(&["tenant", SCOPE, "tenant/a", ""]);
            if rng.one_in(2) {
                labels.push(("moq_scope", scope));
            }
            rng.shuffle(&mut labels);
            let mut samples = vec![];
            for at in 0..1 + rng.below(4) {
                let value = rng.below(500);
                samples.extend(sample((value as f64).to_bits(), 2000 + at as i64, 1000));
                text.push_str(&format!(
                    "load_total{{host=\"{host}\"}} {value} {}\n",
                    2000 + at
                ));
            }
            request.series(1, &labels, &samples);
            if rng.one_in(2) {
                let name = *rng.pick(&["\"load_created\"", "__name__=\"load_created\""]);
                text.push_str(&format!("{{host=\"{host}\",{name}}} 1\n"));
            }
        }
        let open = format!("{text}# EOF\n");
        for (question, input) in [
            ("prw2", request.bytes(rng.one_in(2))),
            ("prometheus", text.into_bytes()),
            ("openmetrics", open.into_bytes()),
        ] {
            let valid = ask(question, &input);
            assert!(valid.contains('|'), "{seed}: {question} {valid}");
            parity.add(question, &input, &valid);
            let end = rng.below(input.len() as u64) as usize;
            let damaged = fuzz::mutate(rng, &input);
            for bytes in [&input[..end], &damaged] {
                parity.add(question, bytes, &ask(question, bytes));
            }
        }
    }
}

#[test]
fn typed_series_syntax_precedes_refusals() {
    let input = "# TYPE load gauge\nload{moq_scope=\"outside\"} 1\nbad{";
    assert_eq!(refusal(input, TextFormat::Prometheus), PromError::Invalid);
    let input = "# TYPE load counter\nbad{\nload_created{moq_scope=\"outside\"} 1\n";
    assert_eq!(refusal(input, TextFormat::OpenMetrics), PromError::Invalid);
}

#[test]
fn records_answers_for_wasm32() {
    let mut parity = fuzz::Parity::new();
    generated_requests(&mut parity);
    let full: String = (0..511).map(dictionary_line).collect();
    parity.add(
        "prometheus",
        full.as_bytes(),
        &ask("prometheus", full.as_bytes()),
    );
    for question in QUESTIONS {
        for input in golden(question) {
            // The short one is cut at every byte, and the captures at some.
            let step = 1 + input.len() / 400;
            for end in (0..input.len()).step_by(step).chain([input.len()]) {
                parity.add(question, &input[..end], &ask(question, &input[..end]));
            }
        }
    }
    for input in excessive_indexes() {
        parity.add("prw2", &input, "Limit");
    }
    let vmagent = unhex(include_str!("metrics_prom/vmagent.hex"));
    parity.add("prw2", &vmagent, &ask("prw2", &vmagent));
    let rng = &mut fuzz::Rng::new(3);
    for _ in 0..fuzz::iterations(1000) {
        mutated(rng, |question, input, said| {
            parity.add(question, input, &said)
        });
    }
    parity.write();
}
