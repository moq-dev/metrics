#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use alloc::{leaks_nothing, live, sweep};
use fuzz::{Parity, Rng, varint};
use metrics_otlp::{
    Batch, BucketRun, CounterValue, Drops, Export, GaugeValue, OtlpError, Principal, PrincipalRole,
    RunId, SeriesKind, decode_json, decode_protobuf, otlp_case, tenant_case,
};
use std::fmt::Write;

const MAX_REQUEST_BYTES: usize = 4 << 20;
const MAX_POINTS: usize = 16 << 10;
const MAX_DECODED: i64 = 640 << 20;
const MAX_EXPANDED_SAMPLES: usize = 262_144;
// The bounds of a classic histogram are the densest, as each becomes a sample. In JSON one takes at least four bytes with
// its count. It holds a slot of 352 while the samples grow, 192 for its four labels and 48 for their text. Its text and
// cost take two slots of 24 each, its bound and count two of 8 each, and both are copied from JSON in 16 bytes.
// A histogram without bounds held 4,032 bytes, its two samples and the first batch among them.
// Labels shared by large batches have a separate budget test below.
const REQUEST_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: (3 * (352 + 16) + 192 + 48 + 2 * (24 + 24 + 8 + 8)) / 4,
    fixed: 4096,
};
const TIME: u64 = 1_700_000_060_000_000_000;
const START: u64 = 1_700_000_000_000_000_000;

/// A message of OTLP by its schema, for the two encodings. This shares no code with the crate.
#[derive(Clone, Debug)]
struct Node(Vec<(u32, &'static str, Value)>);

#[derive(Clone, Debug)]
enum Value {
    Message(Node),
    List(Vec<Node>),
    Text(String),
    Fixed(u64),
    Signed(i64),
    Double(f64),
    Bool(bool),
    Unsigned(u32),
    Zigzag(i32),
    Int(i64),
    Counts(Vec<u64>),
    FixedCounts(Vec<u64>),
    /// A protobuf packed repeated fixed64 field. JSON still writes the same array.
    PackedDoubles(Vec<f64>),
}
use Value::*;

/// How an encoder uses what the formats leave open.
struct Style<'a>(Option<&'a mut Rng>);

impl Style<'_> {
    fn one_in(&mut self, chances: u64) -> bool {
        self.0.as_mut().is_some_and(|rng| rng.one_in(chances))
    }

    fn fields(&mut self, node: &Node) -> Vec<(u32, &'static str, Value)> {
        let mut fields = node.0.clone();
        if let Some(rng) = &mut self.0 {
            rng.shuffle(&mut fields);
        }
        fields
    }
}

fn tagged(number: u32, wire: u32) -> Vec<u8> {
    varint(u64::from(number << 3 | wire))
}

fn delimited(number: u32, bytes: &[u8], style: &mut Style) -> Vec<u8> {
    let mut length = varint(bytes.len() as u64);
    if style.one_in(3) {
        // Like OpenTelemetry .NET.
        while length.len() < 4 {
            *length.last_mut().unwrap() |= 0x80;
            length.push(0);
        }
    }
    [&tagged(number, 2)[..], &length, bytes].concat()
}

fn protobuf(node: &Node, style: &mut Style) -> Vec<u8> {
    let mut out = vec![];
    for (number, _, value) in style.fields(node) {
        let mut scalar = |wire, bytes: Vec<u8>| out.extend([tagged(number, wire), bytes].concat());
        match value {
            Fixed(value) => scalar(1, value.to_le_bytes().to_vec()),
            Signed(value) => scalar(1, value.to_le_bytes().to_vec()),
            Double(value) => scalar(1, value.to_bits().to_le_bytes().to_vec()),
            Bool(value) => scalar(0, vec![value.into()]),
            Unsigned(value) => scalar(0, varint(value.into())),
            Zigzag(value) => scalar(0, varint(((value << 1) ^ (value >> 31)) as u32 as u64)),
            Int(value) => scalar(0, varint(value as u64)),
            Text(text) => out.extend(delimited(number, text.as_bytes(), style)),
            Message(node) => {
                let body = protobuf(&node, style);
                out.extend(delimited(number, &body, style));
            }
            List(nodes) => {
                for node in nodes {
                    let body = protobuf(&node, style);
                    out.extend(delimited(number, &body, style));
                }
            }
            Counts(counts) if style.one_in(3) => {
                for count in counts {
                    out.extend([tagged(number, 0), varint(count)].concat());
                }
            }
            Counts(counts) => {
                let body: Vec<u8> = counts.into_iter().flat_map(varint).collect();
                out.extend(delimited(number, &body, style));
            }
            FixedCounts(counts) if style.one_in(3) => {
                for count in counts {
                    out.extend([tagged(number, 1), count.to_le_bytes().to_vec()].concat());
                }
            }
            FixedCounts(counts) => {
                let body: Vec<u8> = counts
                    .into_iter()
                    .flat_map(|count| count.to_le_bytes())
                    .collect();
                out.extend(delimited(number, &body, style));
            }
            PackedDoubles(values) => {
                let body: Vec<u8> = values
                    .into_iter()
                    .flat_map(|value| value.to_bits().to_le_bytes())
                    .collect();
                out.extend(delimited(number, &body, style));
            }
        }
        if style.one_in(8) {
            // Fields of a later version, one of each wire type.
            out.extend([tagged(99, 0), vec![0xff, 1], tagged(98, 1), vec![7; 8]].concat());
            out.extend(
                [
                    tagged(97, 2),
                    vec![2, 0xff, 0xff],
                    tagged(96, 5),
                    vec![1; 4],
                ]
                .concat(),
            );
        }
    }
    out
}

fn quote(text: &str, style: &mut Style) -> String {
    let mut out = String::from("\"");
    for letter in text.chars() {
        if style.one_in(6) || letter == '"' || letter == '\\' || letter < ' ' {
            let mut units = [0; 2];
            for unit in letter.encode_utf16(&mut units) {
                write!(out, "\\u{unit:04X}").unwrap();
            }
        } else {
            out.push(letter);
        }
    }
    out + "\""
}

fn json(node: &Node, style: &mut Style) -> String {
    let mut parts = vec![];
    for (_, name, value) in style.fields(node) {
        let mut integer = |text: String, is_long: bool| {
            if is_long != style.one_in(3) {
                format!("\"{text}\"")
            } else {
                text
            }
        };
        let value = match value {
            Fixed(value) => integer(value.to_string(), true),
            Signed(value) | Int(value) => integer(value.to_string(), true),
            Unsigned(value) => integer(value.to_string(), false),
            Zigzag(value) => integer(value.to_string(), false),
            Double(value) if value.is_nan() => "\"NaN\"".into(),
            Double(value) if value.is_infinite() && value > 0.0 => "\"Infinity\"".into(),
            Double(value) if value.is_infinite() => "\"-Infinity\"".into(),
            Double(value) if style.one_in(2) => format!("{value:e}"),
            Double(value) => value.to_string(),
            Bool(value) => value.to_string(),
            Text(text) => quote(&text, style),
            Message(node) => json(&node, style),
            List(nodes) => {
                let nodes: Vec<_> = nodes.iter().map(|node| json(node, style)).collect();
                format!("[{}]", nodes.join(","))
            }
            Counts(counts) => {
                let mut texts = vec![];
                for count in counts {
                    let quotes = if style.one_in(2) { "\"" } else { "" };
                    texts.push(format!("{quotes}{count}{quotes}"));
                }
                format!("[ {} ]", texts.join(", "))
            }
            FixedCounts(counts) => {
                let mut texts = vec![];
                for count in counts {
                    let quotes = if style.one_in(2) { "\"" } else { "" };
                    texts.push(format!("{quotes}{count}{quotes}"));
                }
                format!("[ {} ]", texts.join(", "))
            }
            PackedDoubles(values) => {
                let values: Vec<_> = values
                    .into_iter()
                    .map(|value| {
                        if value.is_nan() {
                            "\"NaN\"".into()
                        } else if value.is_infinite() && value.is_sign_positive() {
                            "\"Infinity\"".into()
                        } else if value.is_infinite() {
                            "\"-Infinity\"".into()
                        } else {
                            value.to_string()
                        }
                    })
                    .collect();
                format!("[ {} ]", values.join(", "))
            }
        };
        let space = if style.one_in(4) { " \n\t\r" } else { "" };
        parts.push(format!(
            "{space}{}{space}:{space}{value}",
            quote(name, style)
        ));
        if style.one_in(8) {
            parts.push(r#""later":[{"a":[1.5e-3,null,true]},"\ud83d\ude00\n",{}]"#.into());
            parts.push(r#""later":null"#.into());
        }
    }
    format!("{{{}}}", parts.join(","))
}

fn pb(node: &Node) -> Vec<u8> {
    protobuf(node, &mut Style(None))
}

fn js(node: &Node) -> String {
    json(node, &mut Style(None))
}

fn text(value: &str) -> Value {
    Text(value.into())
}

fn any(value: Value) -> Node {
    Node(vec![match value {
        Text(_) => (1, "stringValue", value),
        Bool(_) => (2, "boolValue", value),
        Int(_) => (3, "intValue", value),
        Double(_) => (4, "doubleValue", value),
        _ => (5, "arrayValue", Message(Node(vec![]))),
    }])
}

fn attributes(pairs: &[(&str, Value)]) -> Value {
    let pair = |(key, value): &(&str, Value)| {
        Node(vec![
            (1, "key", text(key)),
            (2, "value", Message(any(value.clone()))),
        ])
    };
    List(pairs.iter().map(pair).collect())
}

fn number(value: Value, pairs: &[(&str, Value)]) -> Node {
    let mut fields = vec![
        (7, "attributes", attributes(pairs)),
        (2, "startTimeUnixNano", Fixed(START)),
        (3, "timeUnixNano", Fixed(TIME)),
    ];
    match value {
        Double(_) => fields.push((4, "asDouble", value)),
        Signed(_) => fields.push((6, "asInt", value)),
        _ => {}
    }
    Node(fields)
}

/// Replaces a field, or adds it.
fn with(mut node: Node, number: u32, name: &'static str, value: Value) -> Node {
    node.0.retain(|(it, _, _)| *it != number);
    node.0.push((number, name, value));
    node
}

fn without(mut node: Node, number: u32) -> Node {
    node.0.retain(|(it, _, _)| *it != number);
    node
}

fn metric(name: &str, number: u32, kind: &'static str, body: Node) -> Node {
    Node(vec![(1, "name", text(name)), (number, kind, Message(body))])
}

fn gauge(name: &str, points: Vec<Node>) -> Node {
    metric(
        name,
        5,
        "gauge",
        Node(vec![(1, "dataPoints", List(points))]),
    )
}

fn sum(name: &str, temporality: u32, is_monotonic: bool, points: Vec<Node>) -> Node {
    let body = Node(vec![
        (1, "dataPoints", List(points)),
        (2, "aggregationTemporality", Unsigned(temporality)),
        (3, "isMonotonic", Bool(is_monotonic)),
    ]);
    metric(name, 7, "sum", body)
}

fn exponential(name: &str, temporality: u32, points: Vec<Node>) -> Node {
    let body = Node(vec![
        (1, "dataPoints", List(points)),
        (2, "aggregationTemporality", Unsigned(temporality)),
    ]);
    metric(name, 10, "exponentialHistogram", body)
}

fn explicit(name: &str, temporality: u32, points: Vec<Node>) -> Node {
    let body = Node(vec![
        (1, "dataPoints", List(points)),
        (2, "aggregationTemporality", Unsigned(temporality)),
    ]);
    metric(name, 9, "histogram", body)
}

fn explicit_point(
    bounds: &[f64],
    bucket_counts: &[u64],
    count: u64,
    sum: Option<f64>,
    pairs: &[(&str, Value)],
) -> Node {
    let mut fields = vec![
        (9, "attributes", attributes(pairs)),
        (2, "startTimeUnixNano", Fixed(START)),
        (3, "timeUnixNano", Fixed(TIME)),
        (4, "count", Fixed(count)),
        (6, "bucketCounts", FixedCounts(bucket_counts.to_vec())),
        (7, "explicitBounds", PackedDoubles(bounds.to_vec())),
    ];
    if let Some(sum) = sum {
        fields.push((5, "sum", Double(sum)));
    }
    Node(fields)
}

fn malformed_explicit_request(field: u32, wire: u32, value: &[u8]) -> Vec<u8> {
    let mut point = Vec::new();
    fixed(&mut point, 2, START);
    fixed(&mut point, 3, TIME);
    fixed(&mut point, 4, 1);
    point.extend(tagged(field, wire));
    if wire == 2 {
        point.extend(varint(value.len() as u64));
    }
    point.extend(value);
    scalar(&mut point, 10, 1);
    let mut histogram = Vec::new();
    histogram.extend(delimited(1, &point, &mut Style(None)));
    histogram.extend(tagged(2, 0));
    histogram.push(1);
    let metric = [
        delimited(1, b"bad", &mut Style(None)),
        delimited(9, &histogram, &mut Style(None)),
    ]
    .concat();
    let scope_metrics = [
        delimited(
            1,
            &delimited(1, b"meter", &mut Style(None)),
            &mut Style(None),
        ),
        delimited(
            2,
            &delimited(1, &metric, &mut Style(None)),
            &mut Style(None),
        ),
    ]
    .concat();
    let resource_metrics = delimited(2, &scope_metrics, &mut Style(None));
    delimited(1, &resource_metrics, &mut Style(None))
}

fn fixed(out: &mut Vec<u8>, field: u32, bits: u64) {
    out.extend(tagged(field, 1));
    out.extend(bits.to_le_bytes());
}

fn scalar(out: &mut Vec<u8>, field: u32, value: u64) {
    out.extend(tagged(field, 0));
    out.extend(varint(value));
}

fn buckets(offset: i32, counts: &[u64]) -> Value {
    Message(Node(vec![
        (1, "offset", Zigzag(offset)),
        (2, "bucketCounts", Counts(counts.to_vec())),
    ]))
}

/// Observations of -3, 0, 1.5, 3 and 6 at scale 0.
fn histogram_point() -> Node {
    Node(vec![
        (1, "attributes", attributes(&[("route", text("/cart"))])),
        (2, "startTimeUnixNano", Fixed(START)),
        (3, "timeUnixNano", Fixed(TIME)),
        (4, "count", Fixed(5)),
        (5, "sum", Double(7.5)),
        (6, "scale", Zigzag(0)),
        (7, "zeroCount", Fixed(1)),
        (8, "positive", buckets(-1, &[0, 1, 1, 1, 0])),
        (9, "negative", buckets(1, &[1])),
        (12, "min", Double(-3.0)),
        (13, "max", Double(6.0)),
        (14, "zeroThreshold", Double(0.25)),
    ])
}

fn resource_metrics(resource: &[(&str, Value)], metrics: Vec<Node>) -> Node {
    let scope = Node(vec![(1, "name", text("meter")), (2, "version", text("2"))]);
    let scope_metrics = Node(vec![
        (1, "scope", Message(scope)),
        (2, "metrics", List(metrics)),
    ]);
    Node(vec![
        (
            1,
            "resource",
            Message(Node(vec![(1, "attributes", attributes(resource))])),
        ),
        (2, "scopeMetrics", List(vec![scope_metrics])),
    ])
}

fn request(resources: Vec<Node>) -> Node {
    Node(vec![(1, "resourceMetrics", List(resources))])
}

fn simple(metrics: Vec<Node>) -> Node {
    request(vec![resource_metrics(&[], metrics)])
}

fn tenant() -> Principal {
    Principal::scoped("tenant", PrincipalRole::Tenant, "tenant/app").unwrap()
}

fn run() -> RunId {
    RunId::new(1).unwrap()
}

fn exports() -> Vec<(&'static str, Vec<u8>)> {
    let lines = include_str!("metrics_otlp_exports.txt").lines();
    let lines = lines.filter(|line| !line.starts_with('#'));
    let parse = |line: &'static str| {
        let (name, hex) = line.split_once(' ').unwrap();
        let byte = |at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap();
        (name, (0..hex.len()).step_by(2).map(byte).collect())
    };
    lines.map(parse).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").unwrap();
        out
    })
}

fn counts(drops: Drops) -> [u32; 7] {
    [
        drops.invalid_value,
        drops.negative_counter,
        drops.timestamp,
        drops.metadata,
        drops.kind,
        drops.histogram,
        drops.budget,
    ]
}

fn name(error: OtlpError) -> &'static str {
    match error {
        OtlpError::Malformed => "Malformed",
        OtlpError::Limit => "Limit",
        OtlpError::InvalidScope => "InvalidScope",
        OtlpError::Unauthorized => "Unauthorized",
        OtlpError::Allocation => "Allocation",
    }
}

/// All that an export says, as the wasm32 suite writes it too. Each batch has to survive its own frame.
fn dump(result: Result<Export, OtlpError>) -> String {
    let export = match result {
        Ok(export) => export,
        Err(error) => return name(error).into(),
    };
    let list = |drops| counts(drops).map(|it| it.to_string()).join(",");
    let mut out = format!(
        "{} {} {} {} {}",
        export.point_count(),
        list(export.drops()),
        export.bounds_dropped(),
        export.attributes_omitted(),
        export.sums_omitted()
    );
    for index in 0..export.scope_count() {
        let quality = export.scope_quality(index).unwrap().bits();
        let drops = list(export.scope_drops(index).unwrap());
        write!(out, "\n{} {quality} {drops}", export.scope(index).unwrap()).unwrap();
    }
    for index in 0..export.batch_count() {
        let frame = export.encode_batch(index);
        let frame = frame.unwrap_or_else(|_| panic!("no frame"));
        assert!(read_frame(&frame).encode().is_ok_and(|it| it == frame));
        write!(out, "\n{}", hex(&frame)).unwrap();
    }
    assert!(export.encode_batch(export.batch_count()).is_err());
    let partial = export
        .protobuf_response()
        .unwrap_or_else(|_| panic!("response"));
    write!(
        out,
        "\n{}\n{}",
        hex(&partial),
        export
            .json_response()
            .unwrap_or_else(|_| panic!("response"))
    )
    .unwrap();
    out
}

fn read_frame(frame: &[u8]) -> Batch {
    Batch::decode(frame).unwrap_or_else(|_| panic!("unreadable frame"))
}

/// The batches as whoever gets their frames sees them.
fn batches(export: &Export) -> Vec<Batch> {
    let read = |index| match export.encode_batch(index) {
        Ok(frame) => read_frame(&frame),
        Err(_) => panic!("batch {index} has no frame"),
    };
    (0..export.batch_count()).map(read).collect()
}

fn accepted(result: Result<Export, OtlpError>) -> Export {
    result.unwrap_or_else(|error| panic!("{}", name(error)))
}

/// Decodes both encodings, which have to agree, and gives one.
fn decode_as(node: &Node, principal: &Principal) -> Result<Export, OtlpError> {
    let binary = decode_protobuf(&pb(node), principal, run(), 7);
    let text = js(node);
    let expected = dump(decode_protobuf(&pb(node), principal, run(), 7));
    assert_eq!(
        dump(decode_json(text.as_bytes(), principal, run(), 7)),
        expected,
        "{text}"
    );
    binary
}

fn decode(node: &Node) -> Export {
    accepted(decode_as(node, &tenant()))
}

fn refusal(node: &Node, principal: &Principal) -> &'static str {
    match decode_as(node, principal) {
        Ok(_) => "accepted",
        Err(error) => name(error),
    }
}

fn refusal_bytes(data: &[u8], principal: &Principal) -> &'static str {
    match decode_protobuf(data, principal, run(), 7) {
        Ok(_) => "accepted",
        Err(error) => name(error),
    }
}

#[derive(Debug, PartialEq, Clone)]
enum Sample {
    Integer(u64),
    Float(f64),
    Level(i64),
    LevelFloat(f64),
    Histogram(Shape),
    End,
}

#[derive(Debug, PartialEq, Clone)]
struct Shape {
    scale: i8,
    threshold: f64,
    zeros: u64,
    count: u64,
    sum: f64,
    bounds: Option<(f64, f64)>,
    positive: Vec<(i32, u64)>,
    negative: Vec<(i32, u64)>,
}

#[derive(Debug, PartialEq, Clone)]
struct Row {
    scope: String,
    name: String,
    labels: Vec<(String, String)>,
    kind: String,
    time_ms: u64,
    start_ms: Option<u64>,
    value: Sample,
}

impl Row {
    fn label(&self, key: &str) -> Option<&str> {
        let pair = self.labels.iter().find(|(it, _)| it == key);
        pair.map(|(_, value)| value.as_str())
    }
}

fn rows(export: &Export) -> Vec<Row> {
    let mut rows = vec![];
    for batch in &batches(export) {
        for at in 0..batch.sample_count() {
            let runs = |count: u32, run: &dyn Fn(u32) -> Option<BucketRun>| {
                let run = |index| run(index).map(|it| (it.offset, it.count)).unwrap();
                (0..count).map(run).collect::<Vec<_>>()
            };
            let kind = match batch.sample_series_kind(at).unwrap() {
                SeriesKind::DeltaCounterInt { window_ms } => format!("delta int {window_ms}"),
                SeriesKind::DeltaCounterFloat { window_ms } => format!("delta float {window_ms}"),
                SeriesKind::DeltaHistogram { window_ms } => format!("delta histogram {window_ms}"),
                SeriesKind::CumulativeCounterInt => "cumulative int".into(),
                SeriesKind::CumulativeCounterFloat => "cumulative float".into(),
                SeriesKind::CumulativeHistogram => "cumulative histogram".into(),
                SeriesKind::GaugeInt => "gauge int".into(),
                SeriesKind::GaugeFloat => "gauge float".into(),
                SeriesKind::UntypedEndOfSeries => "end".into(),
            };
            let value = if let Some(it) = batch.sample_histogram(at) {
                Sample::Histogram(Shape {
                    scale: it.scale,
                    threshold: it.zero_threshold.get(),
                    zeros: it.zero_count,
                    count: it.count,
                    sum: it.sum.get(),
                    bounds: it.min.map(|min| (min.get(), it.max.unwrap().get())),
                    positive: runs(it.positive_runs, &|run| batch.sample_positive_run(at, run)),
                    negative: runs(it.negative_runs, &|run| batch.sample_negative_run(at, run)),
                })
            } else {
                match (batch.sample_counter(at), batch.sample_gauge(at)) {
                    (Some(CounterValue::Integer(it)), _) => Sample::Integer(it),
                    (Some(CounterValue::Float(it)), _) => Sample::Float(it.get()),
                    (_, Some(GaugeValue::Integer(it))) => Sample::Level(it),
                    (_, Some(GaugeValue::Float(it))) => Sample::LevelFloat(it.get()),
                    _ => Sample::End,
                }
            };
            let label = |index| {
                let key = batch.sample_label_key(at, index).unwrap();
                (
                    key.into(),
                    batch.sample_label_value(at, index).unwrap().into(),
                )
            };
            rows.push(Row {
                scope: batch.sample_scope(at).unwrap().into(),
                name: batch.sample_name(at).unwrap().into(),
                labels: (0..batch.sample_label_count(at).unwrap())
                    .map(label)
                    .collect(),
                kind,
                time_ms: batch.sample_timestamp_ms(at).unwrap(),
                start_ms: batch.sample_start_ms(at),
                value,
            });
        }
    }
    rows
}

fn only(node: Node) -> Row {
    let export = decode(&simple(vec![node]));
    assert_eq!(export.rejected_data_points(), 0);
    let mut rows = rows(&export);
    assert_eq!(rows.len(), 1);
    rows.remove(0)
}

/// What becomes of one metric that has nothing but bad points.
fn dropped(node: Node) -> [u32; 7] {
    let export = decode(&simple(vec![node]));
    assert_eq!(export.batch_count(), 0);
    assert_eq!(
        export.rejected_data_points(),
        u64::from(export.point_count())
    );
    counts(export.drops())
}

const INVALID_VALUE: [u32; 7] = [1, 0, 0, 0, 0, 0, 0];
const NEGATIVE_COUNTER: [u32; 7] = [0, 1, 0, 0, 0, 0, 0];
const TIMESTAMP: [u32; 7] = [0, 0, 1, 0, 0, 0, 0];
const METADATA: [u32; 7] = [0, 0, 0, 1, 0, 0, 0];
const KIND: [u32; 7] = [0, 0, 0, 0, 1, 0, 0];
const HISTOGRAM: [u32; 7] = [0, 0, 0, 0, 0, 1, 0];

#[test]
fn exporters_of_opentelemetry_are_understood() {
    let exports = exports();
    assert_eq!(exports.len(), 8);
    for (exporter, body) in exports {
        let decoder = if exporter.ends_with("json") {
            decode_json
        } else {
            decode_protobuf
        };
        let export = accepted(decoder(&body, &tenant(), run(), 7));
        let is_js = exporter.starts_with("js");
        let is_delta = exporter.contains("delta");
        assert_eq!(counts(export.drops()), [0, 0, 0, 0, 0, 0, 0], "{exporter}");
        assert_eq!(
            export.attributes_omitted(),
            exporter.starts_with("python").into()
        );
        assert_eq!(export.bounds_dropped(), 0, "{exporter}");

        let rows = rows(&export);
        assert_eq!(rows.len(), if is_js { 24 } else { 6 }, "{exporter}");
        for row in &rows {
            assert_eq!(row.scope, "tenant/app/shop/checkout", "{exporter}");
            assert_eq!(row.label("service.instance.id"), Some("one"));
            assert_eq!(row.label("otel.scope.name"), Some("shop.meter"));
            assert_eq!(row.label("otel.scope.version"), Some("1.2.0"));
        }
        let find = |name: &str, key: &str, value: &str| {
            let is_it = |row: &&Row| row.name == name && row.label(key) == Some(value);
            rows.iter()
                .find(is_it)
                .unwrap_or_else(|| panic!("{exporter} has no {name}"))
        };
        let get = find("orders", "method", "GET");
        assert_eq!(get.label("status"), Some("200"));
        let number = |value: u64| Sample::Float(value as f64);
        assert_eq!(get.value, number(3), "{exporter}");
        assert_eq!(find("orders", "method", "PUT").value, number(2));
        if is_js {
            assert_eq!(
                (get.label("cached"), get.label("ratio")),
                (Some("true"), Some("0.5"))
            );
        }
        assert_eq!(
            get.kind.starts_with("delta"),
            is_delta,
            "{exporter}: {}",
            get.kind
        );
        assert_eq!(get.start_ms.is_none(), is_delta);
        assert_eq!(
            find("revenue", "currency", "eur").value,
            Sample::Float(12.5)
        );
        assert_eq!(find("load", "cpu", "0").value, Sample::LevelFloat(0.75));
        let queue = rows.iter().find(|row| row.name == "queue").unwrap();
        assert!(matches!(queue.value, Sample::LevelFloat(-2.0)));

        let latency = find("latency", "route", "/cart");
        assert_eq!(latency.kind.starts_with("delta histogram"), is_delta);
        let Sample::Histogram(it) = &latency.value else {
            panic!("{exporter}: {latency:?}")
        };
        assert_eq!(
            (it.count, it.zeros, it.sum, it.bounds.unwrap_or((0.0, 8.0))),
            (6, 1, 20.75, (0.0, 8.0))
        );
        let weights: Vec<u64> = it.positive.iter().map(|run| run.1).collect();
        assert_eq!(
            (weights, it.negative.len()),
            (vec![1, 1, 1, 2], 0),
            "{exporter}"
        );
    }
}

#[test]
fn mixed_integer_and_float_counters_share_one_normalized_series() {
    let point = |value| number(value, &[("source", text("mixed"))]);
    let export = decode(&simple(vec![
        sum(
            "requests",
            2,
            true,
            vec![point(Signed(10)), point(Double(12.5))],
        ),
        gauge("load", vec![point(Signed(0)), point(Double(0.5))]),
    ]));
    let rows = rows(&export);
    assert_eq!(rows.len(), 4);
    let counters: Vec<_> = rows.iter().filter(|row| row.name == "requests").collect();
    assert!(counters.iter().all(|row| row.kind == "cumulative float"));
    assert_eq!(
        counters
            .iter()
            .map(|row| row.value.clone())
            .collect::<Vec<_>>(),
        vec![Sample::Float(10.0), Sample::Float(12.5)]
    );
    let gauges: Vec<_> = rows.iter().filter(|row| row.name == "load").collect();
    assert!(gauges.iter().all(|row| row.kind == "gauge float"));
    assert_eq!(
        gauges
            .iter()
            .map(|row| row.value.clone())
            .collect::<Vec<_>>(),
        vec![Sample::LevelFloat(0.0), Sample::LevelFloat(0.5)]
    );
}

#[test]
fn numbers_normalize_to_float_and_preserve_temporality() {
    let point = |value| number(value, &[("a", text("b"))]);
    let row = only(sum("hits", 1, true, vec![point(Signed(7))]));
    assert_eq!(
        (row.kind.as_str(), row.start_ms, row.value),
        ("delta float 60000", None, Sample::Float(7.0))
    );
    assert_eq!(
        (row.scope.as_str(), row.name.as_str(), row.time_ms),
        ("tenant/app", "hits", TIME / 1_000_000)
    );
    let labels = [
        ("a", "b"),
        ("otel.scope.name", "meter"),
        ("otel.scope.version", "2"),
    ];
    assert_eq!(
        row.labels,
        labels.map(|(key, value)| (key.to_string(), value.to_string()))
    );

    let row = only(sum("hits", 2, true, vec![point(Double(0.1))]));
    let start = Some(START / 1_000_000);
    assert_eq!(
        (row.kind.as_str(), row.start_ms, row.value),
        ("cumulative float", start, Sample::Float(0.1))
    );
    let unknown = without(point(Signed(i64::MAX)), 2);
    let row = only(sum("hits", 2, true, vec![unknown.clone()]));
    assert_eq!(
        (row.start_ms, row.value),
        (None, Sample::Float(i64::MAX as f64))
    );
    let zero = with(unknown, 2, "startTimeUnixNano", Fixed(0));
    assert_eq!(only(sum("hits", 2, true, vec![zero])).start_ms, None);

    // Negative zero is no negative counter.
    let Sample::Float(zero) = only(sum("hits", 1, true, vec![point(Double(-0.0))])).value else {
        panic!()
    };
    assert_eq!(zero.to_bits(), 0);

    // An up-down counter is a level, also when it is negative.
    let row = only(sum("queue", 2, false, vec![point(Signed(-7))]));
    assert_eq!(
        (row.kind.as_str(), row.start_ms, row.value),
        ("gauge float", None, Sample::LevelFloat(-7.0))
    );
    let row = only(gauge("load", vec![without(point(Double(-2.5)), 2)]));
    assert_eq!(
        (row.kind.as_str(), row.start_ms, row.value),
        ("gauge float", None, Sample::LevelFloat(-2.5))
    );
    assert_eq!(
        only(gauge("load", vec![point(Signed(i64::MIN))])).value,
        Sample::LevelFloat(i64::MIN as f64)
    );

    // Below a millisecond the wire still needs a window.
    let short = with(point(Signed(1)), 2, "startTimeUnixNano", Fixed(TIME - 1));
    assert_eq!(
        only(sum("hits", 1, true, vec![short])).kind,
        "delta float 1"
    );
    // Windows that meet in time meet in the wire too, wherever in a millisecond they do.
    let middle = START + 30_000_999_999;
    let first = with(point(Signed(1)), 3, "timeUnixNano", Fixed(middle));
    let second = with(point(Signed(1)), 2, "startTimeUnixNano", Fixed(middle));
    assert_eq!(
        only(sum("hits", 1, true, vec![first])).kind,
        "delta float 30000"
    );
    assert_eq!(
        only(sum("hits", 1, true, vec![second])).kind,
        "delta float 30000"
    );

    let ended = with(without(point(Signed(1)), 6), 8, "flags", Unsigned(1));
    for node in [
        gauge("load", vec![ended.clone()]),
        sum("hits", 1, true, vec![ended]),
    ] {
        let row = only(node);
        assert_eq!((row.kind.as_str(), row.value), ("end", Sample::End));
    }
}

#[test]
fn checking_exponential_bounds_never_copies_the_runs() {
    let who = tenant();
    let measure = |point, dropped| {
        let body = pb(&simple(vec![exponential("latency", 2, vec![point])]));
        let before = alloc::allocations();
        let export = accepted(decode_protobuf(&body, &who, run(), 7));
        let calls = alloc::allocations() - before;
        assert_eq!(export.point_count(), 1);
        assert_eq!(export.rejected_data_points(), 0);
        assert_eq!(export.bounds_dropped(), dropped);
        calls
    };
    let point = histogram_point();
    let unbounded = measure(without(without(point.clone(), 12), 13), 0);
    assert_eq!(measure(point.clone(), 0), unbounded);
    assert_eq!(measure(with(point, 13, "max", Double(3.0)), 1), unbounded);
}

#[test]
fn exponential_histograms_keep_their_buckets() {
    let expected = Shape {
        scale: 0,
        threshold: 0.25,
        zeros: 1,
        count: 5,
        sum: 7.5,
        bounds: Some((-3.0, 6.0)),
        positive: vec![(0, 1), (1, 1), (2, 1)],
        negative: vec![(1, 1)],
    };
    let read = |point: Node| {
        let export = decode(&simple(vec![exponential("latency", 1, vec![point])]));
        assert_eq!(export.rejected_data_points(), 0);
        let row = rows(&export).remove(0);
        assert_eq!(row.kind, "delta histogram 60000");
        let Sample::Histogram(shape) = row.value else {
            panic!()
        };
        (shape, export.bounds_dropped())
    };
    let point = histogram_point();
    assert_eq!(read(point.clone()), (expected.clone(), 0));
    let row = only(exponential("latency", 2, vec![point.clone()]));
    assert_eq!(
        (row.kind.as_str(), row.start_ms),
        ("cumulative histogram", Some(START / 1_000_000))
    );
    assert_eq!(row.value, Sample::Histogram(expected.clone()));

    // A value just above 4 that a logarithm put into the bucket up to 4, and other bounds that can't be.
    let unbounded = Shape {
        bounds: None,
        ..expected
    };
    let rounded = f64::from_bits(4f64.to_bits() - 1);
    for (min, max) in [
        (-3.0, rounded),
        (-2.0, 6.0),
        (6.0, -3.0),
        (-3.0, f64::INFINITY),
        (f64::NAN, 6.0),
    ] {
        let point = with(
            with(point.clone(), 12, "min", Double(min)),
            13,
            "max",
            Double(max),
        );
        assert_eq!(read(point), (unbounded.clone(), 1), "{min} {max}");
    }
    assert_eq!(read(without(point.clone(), 12)), (unbounded.clone(), 1));
    assert_eq!(read(without(point.clone(), 13)), (unbounded.clone(), 1));
    assert_eq!(
        read(without(without(point.clone(), 12), 13)),
        (unbounded, 0)
    );

    // The extremes of what a sketch has.
    let wide = |count: usize, scale| {
        let node = with(point.clone(), 4, "count", Fixed(count as u64 + 2));
        let node = with(node, 8, "positive", buckets(-80, &vec![1; count]));
        with(without(without(node, 12), 13), 6, "scale", Zigzag(scale))
    };
    let node = without(wide(160, 20), 14);
    let node = with(node, 9, "negative", buckets(1, &[1]));
    let (shape, _) = read(node);
    assert_eq!(
        (shape.positive.len(), shape.positive[159], shape.scale),
        (160, (79, 1), 20)
    );
    let empty = Node(point.0[..3].to_vec());
    let (shape, corrected) = read(empty.clone());
    assert_eq!(
        (shape.count, shape.sum, shape.bounds, corrected),
        (0, 0.0, None, 0)
    );
    // Python starts with these before it sees a value.
    let empty = with(empty, 12, "min", Double(f64::INFINITY));
    assert_eq!(read(with(empty, 13, "max", Double(f64::NEG_INFINITY))).1, 1);

    let gone = |point| dropped(exponential("latency", 1, vec![point]));
    assert_eq!(gone(wide(161, 0)), HISTOGRAM);
    assert_eq!(gone(wide(3, 21)), HISTOGRAM);
    assert_eq!(gone(wide(3, -5)), HISTOGRAM);
    assert_eq!(gone(without(point.clone(), 5)), HISTOGRAM);
    assert_eq!(gone(with(point.clone(), 4, "count", Fixed(6))), HISTOGRAM);
    assert_eq!(
        gone(with(point.clone(), 7, "zeroCount", Fixed(u64::MAX))),
        HISTOGRAM
    );
    assert_eq!(
        gone(with(point.clone(), 14, "zeroThreshold", Double(3.0))),
        HISTOGRAM
    );
    assert_eq!(
        gone(with(
            point.clone(),
            8,
            "positive",
            buckets(i32::MAX, &[1, 1, 1])
        )),
        HISTOGRAM
    );
    for sum in [f64::NAN, f64::INFINITY] {
        assert_eq!(
            gone(with(point.clone(), 5, "sum", Double(sum))),
            INVALID_VALUE
        );
    }
    for threshold in [-1.0, f64::NAN] {
        assert_eq!(
            gone(with(point.clone(), 14, "zeroThreshold", Double(threshold))),
            INVALID_VALUE
        );
    }
}

#[test]
fn explicit_histograms_expand_to_classic_counters() {
    let bounds = [-2.0, 0.0, 5.0];
    let point = explicit_point(
        &bounds,
        &[1, 2, 1, 1],
        5,
        Some(6.0),
        &[("route", text("/cart"))],
    );
    for (temporality, expected_kind, expected_start) in [
        (1, "delta float 60000", None),
        (2, "cumulative float", Some(START / 1_000_000)),
    ] {
        let export = decode(&simple(vec![explicit(
            "latency",
            temporality,
            vec![point.clone()],
        )]));
        assert_eq!(export.rejected_data_points(), 0);
        assert_eq!(export.sums_omitted(), 0);
        let rows = rows(&export);
        assert_eq!(rows.len(), 6);
        let bucket = |le: &str| {
            rows.iter()
                .find(|row| row.name == "latency_bucket" && row.label("le") == Some(le))
                .unwrap_or_else(|| panic!("missing bucket {le}"))
        };
        for (le, value) in [("-2", 1.0), ("0", 3.0), ("5", 4.0), ("+Inf", 5.0)] {
            let row = bucket(le);
            assert_eq!(
                (row.kind.as_str(), row.start_ms, row.value.clone()),
                (expected_kind, expected_start, Sample::Float(value))
            );
            assert_eq!(row.label("route"), Some("/cart"));
        }
        let count = rows.iter().find(|row| row.name == "latency_count").unwrap();
        let sum = rows.iter().find(|row| row.name == "latency_sum").unwrap();
        assert_eq!(
            (count.value.clone(), sum.value.clone()),
            (Sample::Float(5.0), Sample::Float(6.0))
        );
    }
}

#[test]
fn explicit_histogram_edges_drop_only_bad_points() {
    let valid_bounds = [-2.0, 0.0];
    let valid_counts = [1, 1, 0];
    let valid = || explicit_point(&valid_bounds, &valid_counts, 2, Some(1.0), &[]);

    let negative = decode(&simple(vec![explicit(
        "negative",
        1,
        vec![explicit_point(
            &valid_bounds,
            &valid_counts,
            2,
            Some(-1.0),
            &[],
        )],
    )]));
    assert_eq!(negative.rejected_data_points(), 0);
    assert_eq!(negative.sums_omitted(), 1);
    assert_eq!(negative.scope_quality(0).unwrap().bits(), 16);
    assert_eq!(
        rows(&negative)
            .iter()
            .filter(|row| row.name == "negative_sum")
            .count(),
        0
    );
    assert_eq!(
        rows(&negative)
            .iter()
            .filter(|row| row.name == "negative_bucket")
            .count(),
        3
    );

    let ended = with(valid(), 10, "flags", Unsigned(1));
    let export = decode(&simple(vec![explicit("ended", 1, vec![ended.clone()])]));
    assert_eq!(export.rejected_data_points(), 0);
    assert_eq!(rows(&export).len(), 5);
    assert!(rows(&export).iter().all(|row| row.value == Sample::End));
    let empty_ended = with(
        with(
            explicit_point(&[], &[], 0, None, &[]),
            10,
            "flags",
            Unsigned(1),
        ),
        2,
        "startTimeUnixNano",
        Fixed(START),
    );
    let export = decode(&simple(vec![explicit("empty", 1, vec![empty_ended])]));
    assert_eq!(export.rejected_data_points(), 0);
    assert_eq!(
        rows(&export)
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["empty_count", "empty_sum"]
    );

    let one_infinity = decode(&simple(vec![explicit(
        "zero",
        1,
        vec![explicit_point(&[], &[0], 0, Some(0.0), &[])],
    )]));
    assert_eq!(one_infinity.rejected_data_points(), 0);
    assert!(
        rows(&one_infinity)
            .iter()
            .any(|row| row.name == "zero_bucket" && row.label("le") == Some("+Inf"))
    );

    for point in [
        without(ended.clone(), 2),
        without(ended.clone(), 6),
        with(ended.clone(), 5, "sum", Double(f64::NAN)),
        with(ended.clone(), 4, "count", Fixed(u64::MAX)),
    ] {
        let export = decode(&simple(vec![explicit("inconsistent_end", 1, vec![point])]));
        assert_eq!(export.rejected_data_points(), 0);
        assert!(rows(&export).iter().all(|row| row.value == Sample::End));
    }

    let bad = |point| dropped(explicit("bad", 1, vec![point]));
    assert_eq!(
        bad(explicit_point(&[1.0], &[1], 1, Some(1.0), &[])),
        HISTOGRAM
    );
    let empty = decode(&simple(vec![explicit(
        "empty_histogram",
        1,
        vec![explicit_point(&[], &[], 0, Some(0.0), &[])],
    )]));
    assert_eq!(empty.rejected_data_points(), 0);
    assert_eq!(
        bad(explicit_point(&[1.0, 1.0], &[0, 0, 0], 0, Some(0.0), &[])),
        HISTOGRAM
    );
    assert_eq!(
        bad(explicit_point(&[f64::NAN], &[0, 0], 0, Some(0.0), &[])),
        HISTOGRAM
    );
    assert_eq!(
        bad(explicit_point(
            &[1.0],
            &[u64::MAX, u64::MAX],
            u64::MAX,
            Some(0.0),
            &[]
        )),
        HISTOGRAM
    );
    assert_eq!(
        bad(explicit_point(&[1.0], &[1, 0], 1, Some(f64::NAN), &[])),
        INVALID_VALUE
    );
    assert_eq!(
        bad(explicit_point(
            &[1.0],
            &[0, 1],
            1,
            Some(1.0),
            &[("le", text("existing"))]
        )),
        METADATA
    );

    let wide: Vec<_> = (0..161).map(|index| index as f64).collect();
    let counts = vec![0; 162];
    assert_eq!(
        bad(explicit_point(&wide, &counts, 0, Some(0.0), &[])),
        HISTOGRAM
    );
    let name = "x".repeat(250);
    assert_eq!(dropped(explicit(&name, 1, vec![valid()])), METADATA);

    let keys: Vec<_> = (0..62).map(|index| format!("k{index}")).collect();
    let labels: Vec<_> = keys.iter().map(|key| (key.as_str(), text("v"))).collect();
    assert_eq!(
        bad(explicit_point(&[1.0], &[0, 1], 1, Some(1.0), &labels)),
        METADATA
    );
}

#[test]
fn quoted_json_numbers_need_no_extra_allocations() {
    let who = tenant();
    let measure = |value: &str| {
        let points = vec![format!(r#"{{"timeUnixNano":5000000,"asInt":{value}}}"#); 128].join(",");
        let body = r#"{"resourceMetrics":[{"scopeMetrics":[{"metrics":[{"name":"g","gauge":{"dataPoints":[POINTS]}}]}]}]}"#.replace("POINTS", &points);
        let before = alloc::allocations();
        let export = accepted(decode_json(body.as_bytes(), &who, run(), 7));
        let calls = alloc::allocations() - before;
        assert_eq!(export.point_count(), 128);
        assert_eq!(export.rejected_data_points(), 0);
        calls
    };
    let plain = measure("123");
    assert_eq!(measure(r#""123""#), plain);
    assert_eq!(measure(r#""1\u00323""#), plain);
}

#[test]
fn explicit_histogram_budgets_are_cumulative_and_keep_siblings() {
    let bounds: Vec<_> = (0..15).map(|index| index as f64).collect();
    let point = explicit_point(&bounds, &[0; 16], 0, Some(0.0), &[]);
    let points = vec![point; (MAX_EXPANDED_SAMPLES as usize / 18) + 2];
    let export = accepted(decode_json(
        js(&request(vec![resource_metrics(
            &[],
            vec![
                explicit("wide", 1, points),
                sum("unsupported", 0, true, vec![number(Signed(1), &[])]),
                gauge(
                    "sibling",
                    vec![number(Signed(1), &[]); (MAX_EXPANDED_SAMPLES % 18 + 1) as usize],
                ),
            ],
        )]))
        .as_bytes(),
        &tenant(),
        run(),
        7,
    ));
    // The unsupported shape consumes an input point but none of the remaining output slots.
    assert_eq!(counts(export.drops()), [0, 0, 0, 0, 1, 2, 1]);
    assert_eq!(
        counts(export.scope_drops(0).unwrap()),
        counts(export.drops())
    );
    assert_eq!(export.rejected_data_points(), 4);
    assert!(
        export
            .json_response()
            .unwrap()
            .contains("kind=1, histogram=2, budget=1")
    );
    assert_eq!(
        rows(&export)
            .iter()
            .filter(|row| row.name == "sibling")
            .count(),
        (MAX_EXPANDED_SAMPLES % 18) as usize
    );
}

#[test]
fn reused_gauges_pay_for_names_before_the_histogram_budget() {
    // Ten full gauge batches, then two samples per explicit point. Each
    // batch stores a single copy of each group, but each point still pays
    // for all metadata work. The input and expansion limits have slack.
    let keys: Vec<_> = (0..60).map(|i| format!("{i:0128}")).collect();
    let resource: Vec<_> = keys
        .iter()
        .map(|k| (k.as_str(), text(&"v".repeat(256))))
        .collect();
    let gauges = 10 * 1024;
    let histograms = 5 * 1024;
    let node = request(vec![resource_metrics(
        &resource,
        vec![
            gauge(&"g".repeat(256), vec![number(Signed(1), &[]); gauges]),
            explicit(
                "h",
                2,
                vec![explicit_point(&[], &[], 0, Some(0.), &[]); histograms],
            ),
        ],
    )]);
    let export = accepted(decode_protobuf(&pb(&node), &tenant(), run(), 7));
    let labels = 60 * (80 + 128 + 256)
        + 80
        + "otel.scope.name".len()
        + 5
        + 80
        + "otel.scope.version".len()
        + 1;
    let header = 128 + 40 + "tenant/app".len() + labels;
    let sample = 336 + 32 + "tenant/app".len() + labels;
    let ordinary = 10 * header + gauges * (sample + 256 + 40 + 256);
    let classic = 4 * 40
        + "h_bucket".len()
        + "h_count".len()
        + "h_sum".len()
        + "le".len()
        + 2 * sample
        + "h_count".len()
        + "h_sum".len();
    let accepted = (0..=histograms)
        .rev()
        .find(|&n| ordinary + n * classic + n.div_ceil(512) * header <= 512 << 20)
        .unwrap();
    assert!(accepted > 0 && accepted < histograms);
    assert_eq!(export.drops().histogram as usize, histograms - accepted);
    assert_eq!(
        export.rejected_data_points() as usize,
        histograms - accepted
    );
}

#[test]
fn explicit_histogram_decoded_budget_drops_points_and_keeps_siblings() {
    let bounds: Vec<_> = (0..160).map(|index| index as f64).collect();
    let counts = vec![0; 161];
    let keys: Vec<_> = (0..3)
        .map(|index| format!("point-label-{index:02}"))
        .collect();
    let resource_keys: Vec<_> = (0..10)
        .map(|index| format!("resource-label-{index:02}"))
        .collect();
    let value = "v".repeat(256);
    let labels: Vec<_> = keys
        .iter()
        .map(|key| (key.as_str(), text(&value)))
        .collect();
    let point = explicit_point(&bounds, &counts, 0, Some(0.0), &labels);
    let resources: Vec<_> = resource_keys
        .iter()
        .map(|key| (key.as_str(), text(&value)))
        .collect();
    let points = vec![point; 1_000];
    let trailing = vec![number(Signed(1), &[]); 4_000];
    let export = accepted(decode_protobuf(
        &pb(&request(vec![resource_metrics(
            &resources,
            vec![explicit("decoded", 1, points), gauge("sibling", trailing)],
        )])),
        &tenant(),
        run(),
        7,
    ));
    assert!(export.drops().histogram > 0);
    assert_eq!(
        rows(&export)
            .iter()
            .filter(|row| row.name == "sibling")
            .count(),
        4_000
    );
}

#[test]
fn explicit_histogram_collector_batch_splits_into_wire_rooms() {
    let bounds: Vec<_> = (0..15).map(|index| index as f64).collect();
    let resource = [
        ("service.name", text("collector")),
        ("service.instance.id", text("collector-1")),
        ("telemetry.sdk.name", text("opentelemetry")),
        ("telemetry.sdk.language", text("rust")),
        ("telemetry.sdk.version", text("1.0")),
        ("k8s.namespace.name", text("default")),
        ("k8s.pod.name", text("collector-1")),
        ("k8s.container.name", text("collector")),
        ("k8s.node.name", text("node-1")),
        ("host.name", text("node-1")),
        ("cloud.provider", text("azure")),
        ("cloud.region", text("westus")),
        ("cloud.platform", text("azure_vm")),
        ("deployment.environment.name", text("production")),
    ];
    let point = explicit_point(
        &bounds,
        &[0; 16],
        0,
        Some(0.0),
        &[
            ("http.request.method", text("GET")),
            ("http.route", text("/api")),
            ("http.response.status_code", Int(200)),
        ],
    );
    let points = vec![point; 8_192];
    let export = accepted(decode_protobuf(
        &pb(&request(vec![resource_metrics(
            &resource,
            vec![explicit("latency", 1, points)],
        )])),
        &tenant(),
        run(),
        7,
    ));
    assert_eq!(export.rejected_data_points(), 0);
    let samples: usize = batches(&export)
        .iter()
        .map(|batch| batch.sample_count() as usize)
        .sum();
    assert_eq!(samples, 8_192 * 18);
    assert!(export.batch_count() >= 144);
}

#[test]
fn explicit_histogram_shared_costs_fit_one_batch() {
    let bounds: Vec<_> = (0..160).map(|index| index as f64).collect();
    let counts = vec![0; 161];
    let labels: Vec<_> = (0..12)
        .map(|index| (format!("point-label-{index:02}"), text("v")))
        .collect();
    let pairs: Vec<_> = labels
        .iter()
        .map(|(key, value)| (key.as_str(), value.clone()))
        .collect();
    let point = explicit_point(&bounds, &counts, 0, Some(0.0), &pairs);
    let export = accepted(decode_protobuf(
        &pb(&request(vec![resource_metrics(
            &[],
            vec![explicit("latency", 1, vec![point])],
        )])),
        &tenant(),
        run(),
        7,
    ));
    assert_eq!(export.rejected_data_points(), 0);
    assert_eq!(export.batch_count(), 1);
    assert_eq!(batches(&export)[0].sample_count(), 163);
}

#[test]
fn bad_points_are_dropped_and_counted_one_by_one() {
    let point = |value| number(value, &[]);
    let hits = |temporality, point| sum("hits", temporality, true, vec![point]);
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(dropped(hits(1, point(Double(value)))), INVALID_VALUE);
        assert_eq!(
            dropped(gauge("load", vec![point(Double(value))])),
            INVALID_VALUE
        );
    }
    assert_eq!(
        dropped(gauge("load", vec![without(point(Signed(1)), 6)])),
        INVALID_VALUE
    );
    assert_eq!(dropped(hits(2, point(Signed(-1)))), NEGATIVE_COUNTER);
    assert_eq!(dropped(hits(1, point(Double(-0.5)))), NEGATIVE_COUNTER);

    let one = point(Signed(1));
    assert_eq!(
        dropped(gauge("load", vec![without(one.clone(), 3)])),
        TIMESTAMP
    );
    assert_eq!(dropped(hits(1, without(one.clone(), 2))), TIMESTAMP);
    for temporality in [1, 2] {
        let from = |start| {
            let point = with(one.clone(), 2, "startTimeUnixNano", Fixed(start));
            hits(temporality, point)
        };
        assert_eq!(dropped(from(TIME + 1)), TIMESTAMP);
        // As the JavaScript SDK has it for the first value of an observable counter.
        assert_eq!(
            only(from(TIME)).value,
            only(hits(temporality, one.clone())).value
        );
    }

    for temporality in [0, 3] {
        assert_eq!(dropped(hits(temporality, one.clone())), KIND);
        assert_eq!(
            dropped(exponential("latency", temporality, vec![histogram_point()])),
            KIND
        );
    }
    assert_eq!(dropped(sum("queue", 1, false, vec![one.clone()])), KIND);
    let body = Node(vec![(1, "dataPoints", List(vec![Node(vec![])]))]);
    assert_eq!(
        dropped(metric("classic", 9, "histogram", body.clone())),
        KIND
    );
    assert_eq!(dropped(metric("quantiles", 11, "summary", body)), KIND);

    let long = "x".repeat(257);
    for name in ["", "line\nfeed", &long] {
        assert_eq!(dropped(gauge(name, vec![one.clone()])), METADATA);
    }
    let labeled = |pairs: &[(&str, Value)]| dropped(gauge("load", vec![number(Signed(1), pairs)]));
    assert_eq!(labeled(&[("a", text(&long))]), METADATA);
    assert_eq!(labeled(&[(&long, text("a"))]), METADATA);
    assert_eq!(labeled(&[("", text("a"))]), METADATA);
    assert_eq!(labeled(&[("__name__", text("a"))]), METADATA);
    assert_eq!(labeled(&[("a", text("1")), ("a", text("2"))]), METADATA);
    assert_eq!(labeled(&[("a", Counts(vec![]))]), METADATA);
    let keys: Vec<_> = (0..63).map(|index| format!("k{index}")).collect();
    let many: Vec<_> = keys.iter().map(|key| (key.as_str(), text("v"))).collect();
    // The library has two more.
    assert_eq!(labeled(&many), METADATA);
    assert_eq!(
        only(gauge("load", vec![number(Signed(1), &many[1..])]))
            .labels
            .len(),
        64
    );

    // Good points next to bad ones stay.
    let export = decode(&request(vec![
        resource_metrics(
            &[("service.name", text("a"))],
            vec![
                gauge(
                    "load",
                    vec![
                        point(Double(f64::NAN)),
                        point(Double(1.0)),
                        point(Double(f64::INFINITY)),
                    ],
                ),
                sum("hits", 1, true, vec![point(Signed(-1)), point(Signed(2))]),
            ],
        ),
        resource_metrics(
            &[("service.name", text("b"))],
            vec![gauge("load", vec![point(Double(3.0))])],
        ),
        resource_metrics(
            &[("service.name", text("a"))],
            vec![sum("hits", 0, true, vec![point(Signed(1))])],
        ),
    ]));
    assert_eq!(rows(&export).len(), 3);
    assert_eq!(
        (export.point_count(), export.rejected_data_points()),
        (7, 4)
    );
    assert_eq!(export.invalid_value_dropped(), 3);
    assert_eq!(counts(export.drops()), [2, 1, 0, 0, 1, 0, 0]);
    // What was lost belongs to the scope that lost it.
    assert_eq!(export.scope_count(), 2);
    let scope = |index| {
        let drops = counts(export.scope_drops(index).unwrap());
        (
            export.scope(index).unwrap(),
            export.scope_quality(index).unwrap().bits(),
            drops,
        )
    };
    assert_eq!(scope(0), ("tenant/app/a", 16, [2, 1, 0, 0, 1, 0, 0]));
    assert_eq!(scope(1), ("tenant/app/b", 0, [0; 7]));
    assert!(export.scope(2).is_none());

    let message = "invalid_value=2, negative_counter=1, kind=1";
    let json =
        format!(r#"{{"partialSuccess":{{"rejectedDataPoints":"4","errorMessage":"{message}"}}}}"#);
    assert!(export.json_response().is_ok_and(|it| it == json));
    let inner = [&[8, 4, 0x12, message.len() as u8], message.as_bytes()].concat();
    let binary = [&[0x0a, inner.len() as u8], &inner[..]].concat();
    assert!(export.protobuf_response().is_ok_and(|it| it == binary));
    let export = decode(&simple(vec![gauge("load", vec![one])]));
    assert!(export.json_response().is_ok_and(|it| it == "{}"));
    assert!(export.protobuf_response().is_ok_and(|it| it.is_empty()));
}

#[test]
fn a_foreign_scope_or_reserved_name_refuses_the_whole_request() {
    let good = || gauge("load", vec![number(Signed(1), &[])]);
    let at = |scope: &str| {
        let first = resource_metrics(&[], vec![good()]);
        request(vec![
            first,
            resource_metrics(&[("metrics.scope", text(scope))], vec![good()]),
        ])
    };
    let role = |role| Principal::scoped("tenant", role, "tenant/app").unwrap();
    let root = |role| Principal::root(role, "tenant/app").unwrap();

    let export = decode(&at("tenant/other"));
    assert_eq!(
        rows(&export)
            .iter()
            .map(|row| row.scope.as_str())
            .collect::<Vec<_>>(),
        ["tenant/app", "tenant/other"]
    );
    for scope in ["other", "tenant2", "tenan", ".self", ".self/disk"] {
        assert_eq!(refusal(&at(scope), &tenant()), "Unauthorized", "{scope}");
        assert_eq!(
            refusal(&at(scope), &role(PrincipalRole::System)),
            "Unauthorized",
            "{scope}"
        );
    }
    let long = "x".repeat(4097);
    for scope in [
        "",
        "/",
        "tenant/",
        "tenant/../other",
        "tenant/.metrics",
        "tenant/a\nb",
        "tenant/*",
        &long,
    ] {
        assert_eq!(
            refusal(&at(scope), &root(PrincipalRole::System)),
            "InvalidScope",
            "{scope}"
        );
    }
    let list = request(vec![resource_metrics(
        &[("metrics.scope", Counts(vec![]))],
        vec![],
    )]);
    assert_eq!(refusal(&list, &tenant()), "InvalidScope");
    for role in [PrincipalRole::Tenant, PrincipalRole::Relay] {
        assert_eq!(refusal(&at(".self/disk"), &root(role)), "Unauthorized");
        assert_eq!(refusal(&at("other"), &root(role)), "accepted");
    }
    assert_eq!(
        refusal(&at(".self/disk"), &root(PrincipalRole::System)),
        "accepted"
    );

    for name in ["moq", "moq.relay.bytes"] {
        // Even one without points is an attempt.
        for points in [vec![], vec![number(Signed(1), &[])]] {
            let node = simple(vec![good(), gauge(name, points)]);
            assert_eq!(refusal(&node, &tenant()), "Unauthorized", "{name}");
            assert_eq!(refusal(&node, &role(PrincipalRole::Relay)), "accepted");
            assert_eq!(refusal(&node, &role(PrincipalRole::System)), "accepted");
        }
    }
    assert_eq!(
        refusal(&simple(vec![gauge("moqtail", vec![])]), &tenant()),
        "accepted"
    );

    // The base is part of the grant, too.
    assert!(matches!(
        Principal::scoped("tenant", PrincipalRole::Tenant, "other"),
        Err(OtlpError::Unauthorized)
    ));
    assert!(matches!(
        Principal::scoped("tenant/app", PrincipalRole::System, "tenant"),
        Err(OtlpError::Unauthorized)
    ));
    assert!(matches!(
        Principal::root(PrincipalRole::Relay, ".self"),
        Err(OtlpError::Unauthorized)
    ));
    assert!(Principal::root(PrincipalRole::System, ".self").is_ok());
    assert!(matches!(
        Principal::root(PrincipalRole::System, "a//b"),
        Err(OtlpError::InvalidScope)
    ));
    assert!(matches!(
        Principal::scoped("a//b", PrincipalRole::Tenant, "tenant"),
        Err(OtlpError::InvalidScope)
    ));
}

#[test]
fn resources_become_a_scope_and_labels() {
    let point = |pairs: &[(&str, Value)]| gauge("load", vec![number(Signed(1), pairs)]);
    let read = |resource: &[(&str, Value)], pairs: &[(&str, Value)]| {
        let export = decode(&request(vec![resource_metrics(
            resource,
            vec![point(pairs)],
        )]));
        (rows(&export).remove(0), export.attributes_omitted())
    };
    let (row, omitted) = read(
        &[
            ("service.namespace", text("a/b")),
            ("service.name", text("back\\slash")),
            ("host", text("one")),
            ("empty", text("")),
            ("args", Counts(vec![])),
            ("command", text(&"x".repeat(300))),
            ("__internal", text("x")),
            ("control", text("a\u{7}")),
        ],
        &[("host", text("two")), ("none", text(""))],
    );
    assert_eq!(
        (row.scope.as_str(), omitted),
        (r"tenant/app/a\/b/back\\slash", 4)
    );
    // The key that both have doesn't hide which resource it is.
    assert_eq!(
        (row.label("host"), row.label("resource.host")),
        (Some("two"), Some("one"))
    );
    assert_eq!(row.labels.len(), 4);

    // A scope of its own leaves the service as labels.
    let service = [
        ("service.name", text("api")),
        ("metrics.scope", text("tenant/x")),
        ("service.namespace", text("shop")),
    ];
    let (row, _) = read(&service, &[]);
    assert_eq!(row.scope, "tenant/x");
    assert_eq!(
        (row.label("service.name"), row.label("service.namespace")),
        (Some("api"), Some("shop"))
    );
    assert_eq!(row.label("metrics.scope"), None);

    let refused = |resource: &[(&str, Value)]| {
        let node = request(vec![resource_metrics(resource, vec![point(&[])])]);
        refusal(&node, &tenant())
    };
    for name in [
        "..",
        "*",
        ".metrics",
        "a\nb",
        &"x".repeat(4000),
        &"x".repeat(5000),
    ] {
        assert_eq!(refused(&[("service.name", text(name))]), "InvalidScope");
    }
    assert_eq!(refused(&[("service.name", Counts(vec![]))]), "InvalidScope");
    for key in ["service.name", "metrics.scope", "host"] {
        assert_eq!(
            refused(&[(key, text("tenant/a")), (key, text("tenant/b"))]),
            "Malformed",
            "{key}"
        );
    }
    let keys: Vec<_> = (0..65).map(|index| format!("k{index}")).collect();
    let many: Vec<_> = keys.iter().map(|key| (key.as_str(), text("v"))).collect();
    // The surplus is left out, which costs the next resource nothing.
    let crowd = resource_metrics(&many, vec![point(&[])]);
    let next = resource_metrics(&[("host", text("one"))], vec![point(&[])]);
    let export = decode(&request(vec![crowd, next]));
    assert_eq!(export.attributes_omitted(), 1);
    assert!(
        rows(&export)
            .iter()
            .any(|row| row.label("host") == Some("one"))
    );

    // Instrumentation scopes can have attributes, too.
    let library = Node(vec![(
        3,
        "attributes",
        attributes(&[("team", text("core")), ("name", Int(-5))]),
    )]);
    let scope_metrics = Node(vec![
        (1, "scope", Message(library)),
        (2, "metrics", List(vec![point(&[])])),
    ]);
    let export = decode(&request(vec![Node(vec![(
        2,
        "scopeMetrics",
        List(vec![scope_metrics]),
    )])]));
    let row = rows(&export).remove(0);
    let labels: Vec<_> = row
        .labels
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        labels,
        [("otel.scope.name", "-5"), ("otel.scope.team", "core")]
    );
}

#[test]
fn reused_groups_require_exact_merged_labels() {
    let resource = [("host", text("server"))];
    let first = number(Signed(1), &[("region", text("west"))]);
    let second = number(Signed(2), &[("host", text("server"))]);
    let export = decode(&request(vec![resource_metrics(
        &resource,
        vec![gauge("load", vec![first, second])],
    )]));
    assert_eq!(export.rejected_data_points(), 0);
    let output = rows(&export);
    assert_eq!(output.len(), 2);
    assert_eq!(output[0].label("region"), Some("west"));
    assert_eq!(output[0].label("host"), Some("server"));
    assert_eq!(output[0].label("resource.host"), None);
    assert_eq!(output[1].label("host"), Some("server"));
    assert_eq!(output[1].label("resource.host"), Some("server"));
    assert_eq!(output[1].label("region"), None);

    let duplicate = number(
        Signed(2),
        &[("region", text("west")), ("region", text("west"))],
    );
    let export = decode(&request(vec![resource_metrics(
        &[],
        vec![gauge(
            "load",
            vec![number(Signed(1), &[("region", text("west"))]), duplicate],
        )],
    )]));
    assert_eq!(export.drops().metadata, 1);
    assert_eq!(rows(&export).len(), 1);
}

#[test]
fn instrumentation_scope_attributes_cannot_replace_explicit_identity() {
    let point = gauge("load", vec![number(Signed(1), &[])]);
    let scope = Node(vec![
        (1, "name", text("meter")),
        (2, "version", text("2")),
        (
            3,
            "attributes",
            attributes(&[
                ("", text("ignored")),
                ("name", text("attribute-name")),
                ("version", text("attribute-version")),
                ("team", text("core")),
            ]),
        ),
    ]);
    let scope_metrics = Node(vec![
        (1, "scope", Message(scope)),
        (2, "metrics", List(vec![point])),
    ]);
    let export = decode(&request(vec![Node(vec![(
        2,
        "scopeMetrics",
        List(vec![scope_metrics]),
    )])]));
    let labels = rows(&export).remove(0).labels;
    assert!(
        labels
            .iter()
            .any(|(key, value)| key == "otel.scope.name" && value == "meter")
    );
    assert!(
        labels
            .iter()
            .any(|(key, value)| key == "otel.scope.version" && value == "2")
    );
    assert!(
        labels
            .iter()
            .any(|(key, value)| key == "otel.scope.team" && value == "core")
    );
    assert!(!labels.iter().any(|(key, _)| key == "otel.scope."));
}

#[test]
fn attribute_values_are_the_shortest_text_that_reads_back() {
    let shown = |value| {
        let row = only(gauge("load", vec![number(Signed(1), &[("v", value)])]));
        row.label("v").unwrap().to_string()
    };
    for (value, expected) in [
        (Bool(true), "true"),
        (Bool(false), "false"),
        (Int(0), "0"),
        (Int(i64::MIN), "-9223372036854775808"),
        (Int(i64::MAX), "9223372036854775807"),
        (Double(0.0), "0"),
        (Double(-0.0), "0"),
        (Double(100.0), "100"),
        (Double(-0.5), "-0.5"),
        (Double(0.00002), "0.00002"),
        (Double(1.005), "1.005"),
        (Double(9_007_199_254_740_992.0), "9007199254740992"),
        (Double(1e16), "1e16"),
        (Double(1e-30), "1e-30"),
        (Double(f64::NAN), "NaN"),
        (Double(f64::NEG_INFINITY), "-Infinity"),
        (Text("héllo 😀".into()), "héllo 😀"),
    ] {
        assert_eq!(shown(value.clone()), expected, "{value:?}");
    }
    fuzz::cases("attribute floats", 300, |rng| {
        let near = (rng.wide() as f64) / 10f64.powi(rng.below(25) as i32);
        for value in [near, -near, f64::from_bits(rng.next())] {
            if value.is_finite() {
                let shown = shown(Double(value));
                assert_eq!(shown.parse::<f64>().unwrap(), value, "{shown}");
                let digits = shown.split('e').next().unwrap().replace(['.', '-'], "");
                let digits = digits.trim_matches('0');
                let fewest = format!("{value:e}");
                let fewest = fewest.split('e').next().unwrap().replace(['.', '-'], "");
                assert_eq!(digits, fewest.trim_matches('0'), "{value:?}");
            }
        }
    });
}

/// A request with all kinds of points, good and bad.
fn arbitrary(rng: &mut Rng) -> Node {
    let resources = (0..1 + rng.below(3)).map(|_| {
        let mut pairs = vec![];
        for (key, chances) in [
            ("service.name", 2),
            ("host", 2),
            ("metrics.scope", 8),
            ("list", 5),
        ] {
            if rng.one_in(chances) {
                let value = match key {
                    "metrics.scope" => text(*rng.pick(&["tenant/x", "tenant", "tenant/a\\/b"])),
                    "list" => Counts(vec![]),
                    _ => text(*rng.pick(&["a", "b/c", "ü\"\\", ""])),
                };
                pairs.push((key, value));
            }
        }
        let metrics = (0..rng.below(5)).map(|_| arbitrary_metric(rng)).collect();
        resource_metrics(&pairs, metrics)
    });
    request(resources.collect())
}

fn arbitrary_metric(rng: &mut Rng) -> Node {
    let name = *rng.pick(&["a", "b.c", "long name", "bad\n", "é"]);
    let temporality = rng.below(4) as u32;
    let kind = rng.below(6);
    let points = (0..rng.below(4)).map(|_| {
        if kind == 4 {
            return arbitrary_histogram(rng);
        }
        if kind == 5 {
            return arbitrary_explicit_histogram(rng);
        }
        let value = match rng.below(4) {
            0 => Signed(rng.wide() as i64),
            1 => Signed(-(rng.below(9) as i64)),
            2 => Double(rng.below(1000) as f64 / 8.0),
            _ => Double(f64::from_bits(rng.next())),
        };
        let mut pairs = vec![];
        for key in ["host", "x", "y"] {
            if rng.one_in(2) {
                let value = match rng.below(5) {
                    0 => Int(rng.next() as i64),
                    1 => Bool(rng.one_in(2)),
                    2 => Double(rng.below(100) as f64 / 7.0),
                    3 => text(""),
                    _ => text("v"),
                };
                pairs.push((key, value));
            }
        }
        let mut point = number(value, &pairs);
        if rng.one_in(4) {
            let time = START + rng.below(3) * 500_000;
            point = with(point, 3, "timeUnixNano", Fixed(time));
        }
        if rng.one_in(6) {
            point = without(point, 2);
        }
        if rng.one_in(10) {
            point = with(point, 8, "flags", Unsigned(rng.below(4) as u32));
        }
        point
    });
    let points = points.collect();
    match kind {
        0 => gauge(name, points),
        4 => exponential(name, temporality, points),
        5 => explicit(name, temporality, points),
        _ => sum(name, temporality, kind != 1, points),
    }
}

fn arbitrary_explicit_histogram(rng: &mut Rng) -> Node {
    let length = rng.below(6);
    let bounds: Vec<_> = (0..length)
        .map(|index| index as f64 + rng.below(3) as f64 / 4.0)
        .collect();
    let counts: Vec<_> = (0..length + 1).map(|_| rng.below(4) as u64).collect();
    let count = counts.iter().sum();
    let sum = if rng.one_in(4) {
        -(rng.below(16) as f64) / 4.0
    } else {
        rng.below(32) as f64 / 4.0
    };
    let mut point = explicit_point(&bounds, &counts, count, Some(sum), &[]);
    if rng.one_in(8) {
        point = with(point, 10, "flags", Unsigned(1));
    }
    if rng.one_in(12) {
        point = without(point, 7);
    }
    point
}

fn arbitrary_histogram(rng: &mut Rng) -> Node {
    let mut side = || (0..rng.below(6)).map(|_| rng.below(3)).collect::<Vec<_>>();
    let (positive, negative) = (side(), side());
    let zeros = rng.below(3);
    let count = zeros + positive.iter().chain(&negative).sum::<u64>() + u64::from(rng.one_in(8));
    let mut point = Node(vec![
        (1, "attributes", attributes(&[])),
        (2, "startTimeUnixNano", Fixed(START)),
        (3, "timeUnixNano", Fixed(TIME)),
        (4, "count", Fixed(count)),
        (6, "scale", Zigzag(rng.below(28) as i32 - 6)),
        (7, "zeroCount", Fixed(zeros)),
        (8, "positive", buckets(rng.below(9) as i32 - 4, &positive)),
        (9, "negative", buckets(rng.below(9) as i32 - 4, &negative)),
    ]);
    for (number, name, chances) in [
        (5, "sum", 6),
        (12, "min", 2),
        (13, "max", 2),
        (14, "zeroThreshold", 2),
    ] {
        if !rng.one_in(chances) {
            let value = if count == 0 {
                0.0
            } else {
                rng.below(64) as f64 / 8.0 - 2.0
            };
            point = with(point, number, name, Double(value));
        }
    }
    point
}

#[test]
fn both_encodings_mean_the_same_however_they_are_written() {
    let mut seen = [0u64; 4];
    fuzz::cases("encodings", 1500, |rng| {
        let node = arbitrary(rng);
        let expected = decode_as(&node, &tenant());
        if let Ok(export) = &expected {
            seen[0] += export.point_count() as u64;
            seen[1] += export.rejected_data_points();
            seen[2] += export.bounds_dropped() as u64;
            seen[3] += rows(export)
                .iter()
                .filter(|row| matches!(row.value, Sample::Histogram(_)))
                .count() as u64;
        }
        // Descriptors and attributes may follow the points that use them.
        let shuffled = protobuf(&node, &mut Style(Some(rng)));
        let expected = dump(expected);
        let read = || decode_protobuf(&shuffled, &tenant(), run(), 7);
        let got_pb = dump(REQUEST_HEAP.check(shuffled.len(), read));
        assert_eq!(got_pb, expected);
        let written = json(&node, &mut Style(Some(rng)));
        let read = || decode_json(written.as_bytes(), &tenant(), run(), 7);
        let got_json = dump(REQUEST_HEAP.check(written.len(), read));
        assert_eq!(got_json, expected, "{written}");
    });
    if std::env::var("METRICS_FUZZ_SEED").is_err() {
        assert!(seen.iter().all(|count| *count > 0), "{seen:?}");
    }
}

#[test]
fn ambiguous_protobuf_is_refused() {
    let read = |bytes: &[u8]| {
        REQUEST_HEAP
            .check(bytes.len(), || decode_protobuf(bytes, &tenant(), run(), 7))
            .map(|_| ())
            .map_err(name)
    };
    let point = pb(&number(Signed(1), &[]));
    let plain = &mut Style(None);
    let mut wrap = |metric: &[u8]| {
        let scope = delimited(2, metric, plain);
        delimited(1, &delimited(2, &scope, plain), plain)
    };
    let body = delimited(5, &delimited(1, &point, &mut Style(None)), &mut Style(None));
    let title = delimited(1, b"load", &mut Style(None));
    assert!(read(&wrap(&[&title[..], &body].concat())) == Ok(()));
    for metric in [
        [&title[..], &title, &body].concat(),
        [&title[..], &body, &body].concat(),
        // A gauge and a sum, a name as a number, and a name that isn't text.
        [&title[..], &body, &[0x3a, 0]].concat(),
        [&[8, 1], &body[..]].concat(),
        [&[0x0a, 1, 0xff], &body[..]].concat(),
    ] {
        assert!(read(&wrap(&metric)) == Err("Malformed"), "{}", hex(&metric));
    }
    // An integer and a float at once.
    let both = delimited(
        1,
        &[&point[..], &[0x21, 0, 0, 0, 0, 0, 0, 0, 0]].concat(),
        &mut Style(None),
    );
    let metric = [&title[..], &delimited(5, &both, &mut Style(None))].concat();
    assert!(read(&wrap(&metric)) == Err("Malformed"));
    // A group, field 0, a field number that is too large, varints that are, and lengths past the end.
    let cases: [&[u8]; 9] = [
        &[0x0b, 0x0c],
        &[0x00, 0x00],
        &[0x80, 0x80, 0x80, 0x80, 0x10, 0x00],
        &[
            0x10, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02,
        ],
        &[
            0x10, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00,
        ],
        &[0x0a, 0x01],
        &[
            0x0a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01,
        ],
        &[0x11, 0, 0, 0],
        &[0x15, 0, 0],
    ];
    for bytes in cases {
        assert!(read(bytes) == Err("Malformed"), "{}", hex(bytes));
    }
    assert!(read(&[]) == Ok(()));
    // Redundant groups are fine up to the ten bytes that a varint may have.
    let padded = [
        0x10, 0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00,
    ];
    assert!(read(&padded) == Ok(()));

    for (exporter, body) in exports()
        .into_iter()
        .filter(|(name, _)| !name.ends_with("json"))
    {
        for cut in 1..body.len() {
            assert!(
                read(&body[..cut]) == Err("Malformed"),
                "{exporter} cut at {cut}"
            );
        }
    }
}

#[test]
fn json_is_read_strictly() {
    let read = |text: &str| match decode_json(text.as_bytes(), &tenant(), run(), 7) {
        Ok(export) => format!("{}", export.point_count()),
        Err(error) => name(error).into(),
    };
    for text in [
        "{}",
        " \t\r\n{ } \n",
        r#"{"resourceMetrics":[]}"#,
        r#"{"resourceMetrics":null}"#,
        r#"{"resource_metrics":7}"#,
        r#"{"x":[],"x":{},"y":[[[]],{"":""}],"z":"\"\\\/\b\f\n\r\t\u0000"}"#,
        r#"{"x":[0,-0,1.5,-1e9,1E+2,0.1e-2]}"#,
        r#"{"resourceMetrics":[{"resource":null,"scopeMetrics":[{"metrics":[{}]}]}]}"#,
    ] {
        assert_eq!(read(text), "0", "{text}");
    }
    for text in [
        "",
        " ",
        "[]",
        "null",
        "7",
        "\"\"",
        "{",
        "}",
        "{]",
        "{}}",
        "{}{}",
        "{} x",
        "{,}",
        r#"{"x"}"#,
        r#"{"x":}"#,
        r#"{"x":1,}"#,
        r#"{"x":1 "y":2}"#,
        r#"{"x":[1,]}"#,
        r#"{"x":[,1]}"#,
        r#"{"x":[1}"#,
        r#"{"x":{"y":1]}"#,
        r#"{x:1}"#,
        r#"{"x":01}"#,
        r#"{"x":+1}"#,
        r#"{"x":.5}"#,
        r#"{"x":5.}"#,
        r#"{"x":-}"#,
        r#"{"x":1e}"#,
        r#"{"x":NaN}"#,
        r#"{"x":nul}"#,
        r#"{"x":True}"#,
        r#"{"x":'a'}"#,
        r#"{"x":"a}"#,
        r#"{"x":"\x"}"#,
        r#"{"x":"\u12g4"}"#,
        r#"{"x":"\u12"}"#,
        r#"{"x":"\ud800"}"#,
        r#"{"x":"\ud800\u0041"}"#,
        r#"{"x":"\udc00"}"#,
        "{\"x\":\"\n\"}",
        r#"{"resourceMetrics":{}}"#,
        r#"{"resourceMetrics":[[]]}"#,
        r#"{"resourceMetrics":[null]}"#,
        r#"{"resourceMetrics":[1]}"#,
        r#"{"resourceMetrics":"a"}"#,
        // The same key twice, once in disguise.
        r#"{"resourceMetrics":[],"resourceMetrics":[]}"#,
        r#"{"resourceMetrics":[],"\u0072esourceMetrics":[]}"#,
        r#"{"resourceMetrics":[{"resource":[]}]}"#,
    ] {
        assert_eq!(read(text), "Malformed", "{text}");
    }
    assert!(decode_json(b"{\"x\":\"\xff\"}", &tenant(), run(), 7).is_err());

    let point = |fields: &str| {
        read(&format!(
            r#"{{"resourceMetrics":[{{"scopeMetrics":[{{"metrics":[{{"name":"a","gauge":{{"dataPoints":[{{{fields}}}]}}}}]}}]}}]}}"#
        ))
    };
    for fields in [
        r#""timeUnixNano":"18446744073709551615","asInt":"-9223372036854775808""#,
        r#""timeUnixNano":1,"asDouble":"1.5e3""#,
        r#""timeUnixNano":1,"asDouble":1e400"#,
        r#""timeUnixNano":1,"asInt":null"#,
    ] {
        assert_eq!(point(fields), "1", "{fields}");
    }
    for fields in [
        r#""timeUnixNano":"18446744073709551616""#,
        r#""timeUnixNano":-1"#,
        r#""timeUnixNano":"+1""#,
        r#""timeUnixNano":" 1""#,
        r#""timeUnixNano":"""#,
        r#""timeUnixNano":1.5"#,
        r#""timeUnixNano":true"#,
        r#""asInt":"9223372036854775808""#,
        r#""asDouble":"inf""#,
        r#""asDouble":"nan""#,
        r#""asDouble":"1 ""#,
        r#""asDouble":".5""#,
        r#""asDouble":"""#,
        r#""flags":4294967296"#,
        r#""asInt":1,"asDouble":1"#,
        r#""attributes":[{"key":7}]"#,
        r#""attributes":[{"key":"a","value":{"boolValue":"true"}}]"#,
        r#""attributes":[{"key":"a","value":{"stringValue":7}}]"#,
        r#""attributes":[{"key":"a","value":{"bytesValue":7}}]"#,
    ] {
        assert_eq!(point(fields), "Malformed", "{fields}");
    }

    for (exporter, body) in exports()
        .into_iter()
        .filter(|(name, _)| name.ends_with("json"))
    {
        for cut in 0..body.len() {
            let result = REQUEST_HEAP.check(cut, || decode_json(&body[..cut], &tenant(), run(), 7));
            assert!(
                matches!(result, Err(OtlpError::Malformed)),
                "{exporter} cut at {cut}"
            );
        }
    }
}

#[test]
fn json_unescapes_numeric_strings_before_parsing() {
    let body = r#"{"resourceMetrics":[{"scopeMetrics":[{"metrics":[{"name":"g","gauge":{"dataPoints":[{"timeUnixNano":"\u0031\u0030\u0030\u0030\u0030\u0030\u0030\u0030\u0030","asDouble":"\u0031\u0030"}]}}]}]}]}"#;
    let export = decode_json(body.as_bytes(), &tenant(), run(), 7)
        .expect("escaped numeric strings are valid OTLP JSON");
    assert_eq!(export.point_count(), 1);
    assert_eq!(rows(&export)[0].value, Sample::LevelFloat(10.0));
}

#[test]
fn packed_explicit_histogram_fields_need_complete_doubles() {
    for field in [6, 7] {
        let body = malformed_explicit_request(field, 2, &[0; 7]);
        assert_eq!(
            refusal_bytes(&body, &tenant()),
            "Malformed",
            "field {field}"
        );
    }
}

#[test]
fn explicit_histogram_sum_duplicates_are_malformed_even_after_nan() {
    let mut body = Vec::new();
    fixed(&mut body, 2, START);
    fixed(&mut body, 3, TIME);
    fixed(&mut body, 4, 1);
    fixed(&mut body, 5, f64::NAN.to_bits());
    fixed(&mut body, 5, 0.0f64.to_bits());
    fixed(&mut body, 6, 1);
    scalar(&mut body, 10, 0);
    let mut histogram = delimited(1, &body, &mut Style(None));
    histogram.extend(tagged(2, 0));
    histogram.push(1);
    let metric = [
        delimited(1, b"bad", &mut Style(None)),
        delimited(9, &histogram, &mut Style(None)),
    ]
    .concat();
    let scope_metrics = delimited(
        2,
        &delimited(1, &metric, &mut Style(None)),
        &mut Style(None),
    );
    let resource_metrics = delimited(2, &scope_metrics, &mut Style(None));
    let request = delimited(1, &resource_metrics, &mut Style(None));
    assert_eq!(refusal_bytes(&request, &tenant()), "Malformed");
}

#[test]
fn numbers_in_json_are_the_nearest_floats() {
    fuzz::cases("json floats", 2000, |rng| {
        let value = f64::from_bits(rng.next());
        if !value.is_finite() {
            return;
        }
        let texts = [
            format!("{value}"),
            format!("{value:e}"),
            format!("{value:.25e}"),
        ];
        let text = rng.pick(&texts).clone();
        let body = format!(
            r#"{{"resourceMetrics":[{{"scopeMetrics":[{{"metrics":[{{"name":"a","gauge":{{"dataPoints":[{{"timeUnixNano":1,"asDouble":{text}}}]}}}}]}}]}}]}}"#
        );
        let export = accepted(decode_json(body.as_bytes(), &tenant(), run(), 7));
        let Sample::LevelFloat(read) = rows(&export)[0].value else {
            panic!()
        };
        assert_eq!(
            read.to_bits(),
            text.parse::<f64>().unwrap().to_bits(),
            "{text}"
        );
    });
}

#[test]
fn requests_have_budgets() {
    let read = |bytes: &[u8]| decode_protobuf(bytes, &tenant(), run(), 7).map_err(name);
    let is_limit = |bytes: &[u8]| matches!(read(bytes), Err("Limit"));

    // The payload, of a field that is skipped.
    let filler = |size: usize| [&[0x12][..], &varint(size as u64), &vec![0; size]].concat();
    assert!(read(&filler(MAX_REQUEST_BYTES - 5)).is_ok());
    assert_eq!(filler(MAX_REQUEST_BYTES - 5).len(), MAX_REQUEST_BYTES);
    assert!(is_limit(&filler(MAX_REQUEST_BYTES - 4)));
    let spaces = |size: usize| [&b"{}"[..], &vec![b' '; size - 2]].concat();
    assert!(decode_json(&spaces(MAX_REQUEST_BYTES), &tenant(), run(), 7).is_ok());
    assert!(matches!(
        decode_json(&spaces(MAX_REQUEST_BYTES + 1), &tenant(), run(), 7),
        Err(OtlpError::Limit)
    ));

    // Nesting, where no schema bounds it.
    let nested = |depth: usize| format!("{{\"x\":{}{}}}", "[".repeat(depth), "]".repeat(depth));
    let deep = |depth| {
        decode_json(nested(depth).as_bytes(), &tenant(), run(), 7)
            .map(|_| ())
            .map_err(name)
    };
    assert!(deep(63) == Ok(()));
    assert!(deep(64) == Err("Limit"));
    assert!(deep(1_000_000) == Err("Limit"));

    // Points, also if all of them are dropped.
    let point = pb(&without(number(Signed(1), &[]), 2));
    for (point, dropped) in [(&point[..], 0), (&[][..], MAX_POINTS)] {
        let body = |count: usize| {
            let style = &mut Style(None);
            let points = delimited(1, point, style).repeat(count);
            let metric = [delimited(1, b"load", style), delimited(5, &points, style)].concat();
            let scope = delimited(2, &metric, style);
            delimited(1, &delimited(2, &scope, style), style)
        };
        let export = read(&body(MAX_POINTS)).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            (export.rejected_data_points(), export.batch_count()),
            (dropped as u64, if dropped == 0 { 16 } else { 0 })
        );
        for (index, batch) in (0..).zip(batches(&export)) {
            assert_eq!((batch.run_id(), batch.batch_id()), (1, 7 + index));
            assert_eq!((batch.sample_count(), batch.group_count()), (1024, 1));
        }
        assert!(is_limit(&body(MAX_POINTS + 1)));
    }
    assert!(read(&[0x0a, 0].repeat(1024)).is_ok());
    assert!(is_limit(&[0x0a, 0].repeat(1025)));

    // Batch IDs don't wrap into those of the past.
    let one = pb(&simple(vec![gauge("a", vec![number(Signed(1), &[])])]));
    assert!(matches!(
        decode_protobuf(&one, &tenant(), run(), u64::MAX),
        Err(OtlpError::Limit)
    ));
    assert!(decode_protobuf(&one, &tenant(), run(), u64::MAX - 1).is_ok());
}

/// Independently size 164 or 200 single-point groups. Each resource byte
/// occurs in the dictionary and in every group. Each padding byte of the
/// first metric occurs twice. These coprime strides reach either side by
/// one byte without ever approaching the frame or entry limit.
#[test]
fn typed_groups_roll_over_one_byte_past_the_decoded_limit() {
    let limit = 2 << 20;
    let scope = "tenant/app";
    let shared = [("otel.scope.name", "meter"), ("otel.scope.version", "2")];
    let keys: Vec<_> = (0..48).map(|i| format!("r{i:02}")).collect();
    let entry = |s: &str| 40 + s.len();
    let pair = |key: &str, value: &str| 48 + 32 + key.len() + value.len();
    let common = 132
        + 24
        + 24
        + 16
        + scope.len()
        + 16
        + shared.iter().map(|(k, v)| pair(k, v)).sum::<usize>();
    let context = 128
        + entry(scope)
        + shared
            .iter()
            .map(|(k, v)| entry(k) + entry(v))
            .sum::<usize>();
    for classic in [false, true] {
        let n = if classic { 164 } else { 200 };
        let mut fixed = context + n * common + 40 + 24; // first gauge, excluding name bytes
        if classic {
            let names = ["h_bucket", "h_count", "h_sum"];
            fixed += names.iter().map(|k| entry(k)).sum::<usize>() + entry("le");
            fixed += 163 * 40 + 161 * names[0].len() + names[1].len() + names[2].len();
            for le in (0..160).map(|i| i.to_string()).chain(["+Inf".to_owned()]) {
                fixed += entry(&le) + pair("le", &le);
            }
        } else {
            fixed += (n - 1) * (40 + 24 + 2 * 4); // each gauge name has four bytes
        }
        fixed += keys
            .iter()
            .map(|key| entry(key) + 40 + n * pair(key, ""))
            .sum::<usize>();
        for target in [limit - 1, limit, limit + 1] {
            let (pad, values) = (1..=256)
                .find_map(|pad| {
                    let remaining = target - fixed - 2 * pad;
                    remaining
                        .is_multiple_of(n + 1)
                        .then_some((pad, remaining / (n + 1)))
                })
                .unwrap();
            let resource: Vec<_> = keys
                .iter()
                .enumerate()
                .map(|(i, k)| {
                    let len = values / keys.len() + usize::from(i < values % keys.len());
                    assert!((1..=256).contains(&len));
                    (k.as_str(), text(&"x".repeat(len)))
                })
                .collect();
            let point = number(Signed(1), &[]);
            let mut metrics = vec![gauge(&"p".repeat(pad), vec![point.clone()])];
            if classic {
                let bounds: Vec<_> = (0..160).map(f64::from).collect();
                metrics.push(explicit(
                    "h",
                    2,
                    vec![explicit_point(&bounds, &[0; 161], 0, Some(0.), &[])],
                ));
            } else {
                metrics.extend((1..n).map(|i| gauge(&format!("g{i:03}"), vec![point.clone()])));
            }
            let export = accepted(decode_protobuf(
                &pb(&request(vec![resource_metrics(&resource, metrics)])),
                &tenant(),
                run(),
                7,
            ));
            assert_eq!(export.rejected_data_points(), 0);
            let output = batches(&export);
            let expected = if target > limit {
                vec![n - 1, 1]
            } else {
                vec![n]
            };
            assert_eq!(
                output
                    .iter()
                    .map(|b| b.sample_count() as usize)
                    .collect::<Vec<_>>(),
                expected,
                "classic={classic} {target}"
            );
        }
    }
}

#[test]
fn explicit_reuse_tracks_bounds_labels_kinds_and_batch_splits() {
    let point =
        |bound, host, sum| explicit_point(&[bound], &[1, 2], 3, sum, &[("host", text(host))]);
    let mut points = vec![point(1.0, "a", Some(2.0)); 255];
    points.push(point(2.0, "b", None));
    points.extend([
        point(2.0, "b", Some(3.0)),
        point(2.0, "b", Some(4.0)),
        point(3.0, "b", Some(5.0)),
        point(3.0, "c", Some(6.0)),
    ]);
    points.push(with(point(3.0, "c", Some(6.0)), 10, "flags", Unsigned(1)));
    let export = decode(&request(vec![resource_metrics(
        &[("host", text("resource"))],
        vec![explicit("h", 2, points)],
    )]));
    assert_eq!(export.rejected_data_points(), 0);
    let batches = batches(&export);
    assert_eq!(
        batches.iter().map(Batch::sample_count).collect::<Vec<_>>(),
        [1024, 19]
    );
    let output = rows(&export);
    assert_eq!(
        output.iter().filter(|r| r.label("le") == Some("1")).count(),
        255
    );
    assert_eq!(
        output.iter().filter(|r| r.label("le") == Some("2")).count(),
        3
    );
    assert_eq!(
        output.iter().filter(|r| r.label("le") == Some("3")).count(),
        3
    );
    assert_eq!(
        output
            .iter()
            .filter(|r| r.label("host") == Some("c"))
            .count(),
        8
    );
    assert!(
        output
            .iter()
            .all(|r| r.label("resource.host") == Some("resource"))
    );
}

/// Every string is new, so the dictionary shares nothing and the estimate of a sample's size is as tight as it gets.
#[test]
fn batches_are_split_where_a_frame_is_full() {
    let mut unique = 0u64;
    let mut fresh = |length: usize| {
        unique += 1;
        format!("{unique:0length$}")
    };
    for (labels, length, runs) in [
        (0, 8, 0),
        (0, 8, 160),
        (1, 120, 0),
        (20, 8, 0),
        (60, 120, 0),
        (60, 120, 160),
    ] {
        let mut metrics = vec![];
        for _ in 0..5000 / (labels + 1) {
            let pairs: Vec<_> = (0..labels)
                .map(|_| (fresh(length), text(&fresh(length * 2))))
                .collect();
            let pairs: Vec<_> = pairs
                .iter()
                .map(|(key, value)| (key.as_str(), value.clone()))
                .collect();
            let name = fresh(length);
            metrics.push(if runs == 0 {
                gauge(&name, vec![number(Signed(i64::MIN), &pairs)])
            } else {
                // Counts and gaps that take the most bytes.
                let mut counts = vec![0; 160 * 70];
                counts.iter_mut().step_by(70).for_each(|it| *it = 1 << 55);
                let node = with(histogram_point(), 8, "positive", buckets(-5600, &counts));
                let node = with(node, 9, "negative", buckets(-5600, &counts));
                let node = with(
                    with(node, 4, "count", Fixed(320 << 55)),
                    7,
                    "zeroCount",
                    Fixed(0),
                );
                let node = with(
                    without(without(without(node, 12), 13), 14),
                    6,
                    "scale",
                    Zigzag(8),
                );
                exponential(
                    &name,
                    1,
                    vec![with(node, 1, "attributes", attributes(&pairs))],
                )
            });
        }
        // A histogram is 25 kB in protobuf, so only some of them fit into a request.
        let metrics = &metrics[..metrics.len().min(if runs == 0 { 2000 } else { 150 })];
        let node = simple(metrics.to_vec());
        let export = accepted(decode_protobuf(&pb(&node), &tenant(), run(), 7));
        assert_eq!(export.rejected_data_points(), 0);
        let batches = batches(&export);
        assert!(
            batches.len() > 1 || labels == 0 && runs != 0,
            "{labels} {length} {runs}"
        );
        assert_eq!(
            batches
                .iter()
                .map(|it| it.sample_count() as usize)
                .sum::<usize>(),
            metrics.len()
        );
    }
}

/// The labels of a resource cost a request nothing, but every point has a copy.
#[test]
fn memory_is_bounded_however_much_points_share() {
    let keys: Vec<_> = (0..60).map(|index| format!("{index:0128}")).collect();
    let value = "v".repeat(256);
    let pairs: Vec<_> = keys
        .iter()
        .map(|key| (key.as_str(), text(&value)))
        .collect();
    let request = |points: usize| {
        let point = without(number(Signed(1), &[]), 2);
        pb(&request(vec![resource_metrics(
            &pairs,
            vec![gauge("load", vec![point; points])],
        )]))
    };
    let body = request(MAX_POINTS);
    assert!(body.len() < 512 << 10);
    leaks_nothing(|| assert!(matches!(decode_protobuf(&body, &tenant(), run(), 7), Ok(_))));

    let mut accepted = 0;
    for points in [500, 1000, 1500, 2000] {
        let body = request(points);
        let before = live();
        if let Ok(_export) = decode_protobuf(&body, &tenant(), run(), 7) {
            let held = live() - before;
            // Twice as much allows for the slack of growing strings.
            assert!(held < 2 * MAX_DECODED, "{held}");
            accepted = points;
        }
    }
    assert!(accepted >= 1500);
}

#[test]
fn a_full_batch_of_the_collector_fits() {
    // The larger one has short keys, or its body would be over the limit.
    for (points, key, value) in [
        (MAX_POINTS / 2, "attribute.", "value-"),
        (MAX_POINTS, "k", "v"),
    ] {
        let keys: Vec<_> = (0..10).map(|index| format!("{key}{index}")).collect();
        let pairs: Vec<_> = keys.iter().map(|key| (key.as_str(), text(value))).collect();
        let hits = sum("hits", 1, true, vec![number(Signed(1), &pairs); points]);
        let body = pb(&request(vec![resource_metrics(&pairs[..5], vec![hits])]));
        let export = accepted(decode_protobuf(&body, &tenant(), run(), 7));
        assert_eq!(export.rejected_data_points(), 0);
        let samples: u32 = batches(&export).iter().map(Batch::sample_count).sum();
        assert_eq!(samples as usize, points);
    }
}

fn golden() -> Node {
    let point = |value, pairs: &[(&str, Value)]| number(value, pairs);
    let resource = [
        ("service.name", text("a/b")),
        ("host", text("one")),
        ("args", Counts(vec![])),
    ];
    let metrics = vec![
        sum(
            "hits",
            1,
            true,
            vec![
                point(Signed(5), &[("host", text("x")), ("n", Int(-3))]),
                point(Double(-1.0), &[]),
            ],
        ),
        sum(
            "bytes",
            2,
            true,
            vec![point(
                Double(2.5),
                &[("ok", Bool(true)), ("r", Double(0.125))],
            )],
        ),
        gauge(
            "load",
            vec![point(Double(f64::NAN), &[]), point(Double(0.5), &[])],
        ),
        exponential(
            "latency",
            1,
            vec![
                histogram_point(),
                with(histogram_point(), 13, "max", Double(9.0)),
            ],
        ),
        explicit(
            "classic",
            1,
            vec![
                explicit_point(&[1.0, 2.0], &[0, 1, 0], 1, Some(1.5), &[]),
                explicit_point(&[1.0, 2.0], &[0, 1, 0], 1, Some(-1.5), &[]),
                with(
                    explicit_point(&[1.0, 2.0], &[0, 1, 0], 1, Some(1.5), &[]),
                    10,
                    "flags",
                    Unsigned(1),
                ),
            ],
        ),
    ];
    let own = resource_metrics(
        &[("metrics.scope", text("tenant/x"))],
        vec![gauge("up", vec![point(Signed(1), &[])])],
    );
    request(vec![resource_metrics(&resource, metrics), own])
}

#[test]
fn refused_allocations_refuse_the_request() {
    let is_refusal = |error: &&str| *error == "Allocation";
    let mut node = golden();
    // Include growth of reused bucket groups in the allocation sweep.
    let repeated = explicit_point(&[1., 2.], &[0, 1, 0], 1, Some(1.5), &[]);
    let more = resource_metrics(&[], vec![explicit("repeat", 2, vec![repeated; 5])]);
    if let List(resources) = &mut node.0[0].2 {
        resources.push(more);
    }
    let (binary, text) = (pb(&node), js(&node));
    // Text is made after the refusals, since Rust's own strings abort.
    let view = |_: &mut (), export: Option<Export>| export.map(|it| dump(Ok(it)));
    let call = |_: &mut (), principal: Principal| {
        decode_protobuf(&binary, &principal, run(), 7).map_err(name)
    };
    assert!(sweep("decode_protobuf", || (), tenant, call, is_refusal, view) > 100);
    let call = |_: &mut (), principal: Principal| {
        decode_json(text.as_bytes(), &principal, run(), 7).map_err(name)
    };
    assert!(sweep("decode_json", || (), tenant, call, is_refusal, view) > 100);

    let export = || accepted(decode_protobuf(&binary, &tenant(), run(), 7));
    let view = |_: &mut Export, bytes: Option<Vec<u8>>| bytes;
    sweep(
        "protobuf_response",
        export,
        || (),
        |it, ()| it.protobuf_response().map_err(name),
        is_refusal,
        view,
    );
    let view = |_: &mut Export, text: Option<String>| text.map(|it| it.as_str().to_owned());
    sweep(
        "json_response",
        export,
        || (),
        |it, ()| it.json_response().map_err(name),
        is_refusal,
        view,
    );

    let made = |_: &mut (), it: Option<Principal>| it.is_some();
    let scoped = |_: &mut (), ()| {
        Principal::scoped("tenant", PrincipalRole::Tenant, "tenant/app").map_err(name)
    };
    sweep("Principal::scoped", || (), || (), scoped, is_refusal, made);
    let root = |_: &mut (), ()| Principal::root(PrincipalRole::System, "tenant").map_err(name);
    sweep("Principal::root", || (), || (), root, is_refusal, made);
}

#[test]
fn the_densest_requests_fit_the_heap_limit() {
    let json = |metric: String| {
        let body = format!(
            r#"{{"resourceMetrics":[{{"scopeMetrics":[{{"metrics":[{{"name":"a",{metric}}}]}}]}}]}}"#
        );
        let read = || decode_json(body.as_bytes(), &tenant(), run(), 7);
        accepted(REQUEST_HEAP.check(body.len(), read))
    };
    for bounds in [
        0, 1, 2, 3, 6, 7, 14, 15, 30, 31, 62, 63, 126, 127, 128, 129, 160,
    ] {
        let texts: Vec<_> = (0..bounds).map(|at| at.to_string()).collect();
        let export = json(format!(
            r#""histogram":{{"aggregationTemporality":2,"dataPoints":[{{"timeUnixNano":1000000,"count":1,"explicitBounds":[{}],"bucketCounts":[1{}]}}]}}"#,
            texts.join(","),
            ",0".repeat(bounds)
        ));
        let samples: u32 = batches(&export).iter().map(Batch::sample_count).sum();
        assert_eq!(samples as usize, bounds + 2);
    }
    let point = || without(number(Signed(1), &[]), 2);
    for count in [1, 2, 3, 5, 9, 17, 33, 65, 129, 257, 513, 1024, 1025, 4097] {
        let empty = Node(vec![(3, "timeUnixNano", Fixed(TIME))]);
        let gauges = (0..count).map(|at| gauge(&format!("a{at:x}"), vec![point()]));
        for node in [
            simple(vec![gauge("a", vec![point(); count])]),
            simple(gauges.collect()),
            simple(vec![exponential("a", 2, vec![empty.clone(); count])]),
            simple(vec![explicit("a", 2, vec![empty.clone(); count])]),
        ] {
            let (binary, text) = (pb(&node), js(&node));
            let read = || decode_protobuf(&binary, &tenant(), run(), 7);
            accepted(REQUEST_HEAP.check(binary.len(), read));
            let read = || decode_json(text.as_bytes(), &tenant(), run(), 7);
            accepted(REQUEST_HEAP.check(text.len(), read));
        }
    }
}

#[test]
fn hostile_requests_are_bounded_and_answered_alike() {
    let decode = |body: &[u8]| REQUEST_HEAP.check(body.len(), || tenant_case(body));
    let check = |body: &[u8]| REQUEST_HEAP.check(body.len(), || otlp_case(body));
    let node = golden();
    let mut golden: Vec<Vec<u8>> = exports().into_iter().map(|(_, body)| body).collect();
    golden.extend([pb(&node), js(&node).into_bytes()]);
    let mut parity = Parity::new();
    // This corpus also compares revisions byte for byte, including all frames and partial responses.
    for seed in 0..fuzz::iterations(64) {
        let rng = &mut Rng::new(seed);
        let node = arbitrary(rng);
        let binary = protobuf(&node, &mut Style(Some(rng)));
        let json = json(&node, &mut Style(Some(rng))).into_bytes();
        for body in [binary, json] {
            let end = rng.below(body.len() as u64) as usize;
            let damaged = fuzz::mutate(rng, &body);
            for input in [&body[..], &body[..end], &damaged] {
                parity.add("export", input, &dump(decode(input)));
            }
        }
    }
    for body in &golden {
        parity.add("export", body, &dump(decode(body)));
        assert!(check(body) > 1 << 32);
    }
    let (mut refused, mut taken) = (0, 0);
    fuzz::cases("hostile requests", 3000, |rng| {
        let body = rng.pick(&golden).clone();
        let body = fuzz::mutate(rng, &body);
        let answer = dump(decode(&body));
        if answer.contains('\n') {
            taken += 1
        } else {
            refused += 1
        }
        assert_eq!(check(&body) >= 1 << 32, answer.contains('\n'));
    });
    // The corpus is written outside of the cases, which may not leave anything on the heap.
    for seed in 0..fuzz::iterations(400) {
        let mut rng = Rng::new(seed);
        let body = rng.pick(&golden).clone();
        let body = fuzz::mutate(&mut rng, &body);
        parity.add("export", &body, &dump(decode(&body)));
    }
    parity.write();
    if std::env::var("METRICS_FUZZ_SEED").is_err() {
        assert!(refused > 0 && taken > 0, "{refused} {taken}");
    }
}
