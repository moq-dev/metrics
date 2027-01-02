#[path = "metrics_server_core/admission.rs"]
mod admission;
#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;
#[path = "metrics_server_core/snappy.rs"]
mod snappy;

use fuzz::{Parity, Rng, cases, mutate, mutate_text};
use metrics_server_core::{self as core, Gate, Refusal, Server};
use metrics_wire as wire;
use std::collections::BTreeMap;

const NOW: u64 = 1_700_000_000_000;
const SECOND: u64 = 1000;

const SETTINGS: &str = "listen 127.0.0.1:4443\ndata-dir data\ncert-dir certs\ndurability frame-log\nring-bytes 8388608\nmax-series 64\nmax-series-per-scope 32\nmax-children-per-prefix 16\nmax-points-per-series 1100\nmax-events-per-scope 1100\nmax-emitters 4";

/// The SHA-256 of `root`, `read`, `write` and `gone`.
const AUTH: &str = r#"{"credentials":[
{"name":"operator","token_sha256":"4813494d137e1631bba301d5acab6e7bb7aa74ce1185d456565ef51d737677b2","role":"system","subscribe":true,"push":true},
{"token_sha256":"3316348dbadfb7b11c7c2ea235949419e23f9fa898ad2c198f999617912a9925","role":"tenant","scope":"a","subscribe":true,"push":false},
{"token_sha256":"10fd874b68dad080ed706762c8e163dabb20514bddae38fb159c56f714a3b143","role":"tenant","scope":"a","subscribe":false,"push":true},
{"token_sha256":"283bb9deef02e6843abfb538efa1eca70801bd8a701c3f98191e123496339247","role":"relay","subscribe":true,"push":true}],
"revoked":["283bb9deef02e6843abfb538efa1eca70801bd8a701c3f98191e123496339247"]}"#;

fn server(settings: &str) -> Server {
    Server::new(settings, AUTH, NOW, 0).unwrap()
}

/// JSON as another reader sees it.
#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn parse(text: &str) -> Self {
        let mut rest = text;
        let value = Self::value(&mut rest);
        assert_eq!(rest, "", "{text}");
        value
    }

    fn value(rest: &mut &str) -> Self {
        for (word, value) in [
            ("null", Self::Null),
            ("true", Self::Bool(true)),
            ("false", Self::Bool(false)),
        ] {
            if let Some(after) = rest.strip_prefix(word) {
                *rest = after;
                return value;
            }
        }
        match rest.as_bytes()[0] {
            b'"' => Self::Text(Self::text(rest)),
            b'[' => {
                let mut items = vec![];
                *rest = &rest[1..];
                while !rest.starts_with(']') {
                    items.push(Self::value(rest));
                    *rest = rest.strip_prefix(',').unwrap_or(rest);
                }
                *rest = &rest[1..];
                Self::Array(items)
            }
            b'{' => {
                let mut items = vec![];
                *rest = &rest[1..];
                while !rest.starts_with('}') {
                    let key = Self::text(rest);
                    *rest = rest.strip_prefix(':').unwrap();
                    items.push((key, Self::value(rest)));
                    *rest = rest.strip_prefix(',').unwrap_or(rest);
                }
                *rest = &rest[1..];
                Self::Object(items)
            }
            _ => {
                let end = rest
                    .find(|ch: char| !ch.is_ascii_digit() && !"+-.eE".contains(ch))
                    .unwrap_or(rest.len());
                let (number, after) = rest.split_at(end);
                *rest = after;
                Self::Number(number.parse().unwrap())
            }
        }
    }

    fn text(rest: &mut &str) -> String {
        let mut out = String::new();
        let mut chars = rest.strip_prefix('"').unwrap().chars();
        loop {
            match chars.next().unwrap() {
                '"' => break,
                '\\' => out.push(match chars.next().unwrap() {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        let code: String = chars.by_ref().take(4).collect();
                        char::from_u32(u32::from_str_radix(&code, 16).unwrap()).unwrap()
                    }
                    other => other,
                }),
                other => out.push(other),
            }
        }
        *rest = chars.as_str();
        out
    }

    fn get(&self, key: &str) -> &Json {
        let Self::Object(items) = self else {
            panic!("{key} of {self:?}")
        };
        &items
            .iter()
            .find(|item| item.0 == key)
            .unwrap_or_else(|| panic!("no {key} in {self:?}"))
            .1
    }
    fn items(&self) -> &[Json] {
        let Self::Array(items) = self else {
            panic!("{self:?}")
        };
        items
    }
    fn number(&self) -> f64 {
        let Self::Number(value) = self else {
            panic!("{self:?}")
        };
        *value
    }
    fn str(&self) -> &str {
        let Self::Text(text) = self else {
            panic!("{self:?}")
        };
        text
    }
}

fn request(method: &str, path: &str, token: &str, body: &str) -> Vec<u8> {
    let token = if token.is_empty() {
        String::new()
    } else {
        format!("authorization: Bearer {token}\r\n")
    };
    format!(
        "{method} {path} HTTP/1.1\r\nhost: x\r\n{token}content-length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn asked(query: &str, start_ms: u64, end_ms: Option<u64>) -> String {
    let end = end_ms.map_or(String::new(), |end| format!(",\"end_ms\":{end}"));
    format!("{{\"query\":\"{query}\",\"start_ms\":{start_ms}{end}}}")
}

/// The status and the body of a response, after a look at its head.
fn read(response: &[u8]) -> (u16, String) {
    let text = std::str::from_utf8(response).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    if head.starts_with("HTTP/1.1 204 ") {
        assert!(body.is_empty() && !head.contains("content-length:"));
    } else {
        assert!(
            head.contains(&format!("\r\ncontent-length: {}", body.len())),
            "{head}"
        );
    }
    (
        head.strip_prefix("HTTP/1.1 ").unwrap()[..3]
            .parse()
            .unwrap(),
        body.to_owned(),
    )
}

fn send(server: &mut Server, method: &str, path: &str, token: &str, body: &str) -> (u16, String) {
    let bytes = request(method, path, token, body);
    read(&server.respond(&bytes).unwrap().unwrap())
}

fn ingest_request(token: &str, frame: &[u8], emitter: Option<&str>) -> Vec<u8> {
    let emitter = emitter.map_or(String::new(), |value| {
        format!("x-moq-emitter-id: {value}\r\n")
    });
    format!(
        "POST /v1/ingest HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nContent-Type: application/x-moq-metrics-v4\r\n{emitter}Content-Length: {}\r\n\r\n",
        frame.len()
    )
    .into_bytes()
    .into_iter()
    .chain(frame.iter().copied())
    .collect()
}

fn ask(server: &mut Server, query: &str, start_ms: u64, end_ms: Option<u64>) -> Json {
    let (status, body) = send(
        server,
        "POST",
        "/v1/query",
        "root",
        &asked(query, start_ms, end_ms),
    );
    assert_eq!(status, 200, "{query}: {body}");
    let bytes = request("POST", "/v1/query", "root", &asked(query, start_ms, end_ms));
    assert_eq!(body, server.reference(&bytes).unwrap(), "{query}");
    assert_eq!(server.reader_count(), 0);
    Json::parse(&body)
}

struct Frame(wire::Batch);

impl Frame {
    fn new(batch_id: u64) -> Self {
        Self(wire::Batch::new(wire::RunId::new(1).unwrap(), batch_id))
    }

    fn put(
        &mut self,
        ts_ms: u64,
        scope: &str,
        name: &str,
        region: &str,
        kind: wire::SeriesKind,
        start_ms: Option<u64>,
        value: wire::SampleValue,
    ) {
        let mut labels = wire::Labels::empty();
        if !region.is_empty() {
            labels.insert("region", region).unwrap();
        }
        let sample =
            wire::MetricSample::new_typed(ts_ms, scope, name, labels, kind, start_ms, value);
        self.0.push_sample(sample.unwrap()).unwrap();
    }

    fn delta(&mut self, ts_ms: u64, scope: &str, name: &str, region: &str, value: u64) {
        self.put(
            ts_ms,
            scope,
            name,
            region,
            wire::SeriesKind::DeltaCounterInt { window_ms: 1000 },
            None,
            wire::SampleValue::Counter(wire::CounterValue::Integer(value)),
        );
    }

    fn encode(&self) -> Vec<u8> {
        self.0.encode().unwrap()
    }
}

/// One series as the test remembers it.
#[derive(Clone)]
struct Line {
    scope: &'static str,
    region: &'static str,
    is_gauge: bool,
    start_ms: u64,
    total: u64,
    /// The increase or the value of each sample.
    points: Vec<(u64, f64)>,
}

/// What a row should have at a time, by the rules of `metrics_live`, from a plain list of all samples.
fn expected(
    lines: &[Line],
    by_region: bool,
    is_gauge: bool,
    measure: &str,
    window: u64,
    stale: u64,
    combine: &str,
    at: u64,
) -> BTreeMap<String, Option<f64>> {
    let mut groups: BTreeMap<String, Vec<Option<f64>>> = BTreeMap::new();
    for line in lines.iter().filter(|line| line.is_gauge == is_gauge) {
        let seen: Vec<_> = line.points.iter().filter(|point| point.0 <= at).collect();
        let Some(last) = seen.last() else { continue };
        if last.0 + stale <= at {
            continue;
        }
        let inside: Vec<f64> = seen
            .iter()
            .filter(|point| point.0 + window > at)
            .map(|point| point.1)
            .collect();
        let value = match measure {
            "raw" => Some(last.1),
            // Without a gauge in the window it counts, and has no value.
            "delta" => inside.first().map(|first| last.1 - first),
            _ => Some(inside.iter().sum()),
        };
        let name = if by_region { line.region } else { "" };
        groups.entry(name.to_owned()).or_default().push(value);
    }
    let scale = |value: f64| {
        if measure == "rate" {
            value * 1000.0 / window as f64
        } else {
            value
        }
    };
    groups
        .into_iter()
        .map(|(name, values)| {
            let numbers = values.iter().flatten().copied();
            let value = match combine {
                "sum" => Some(scale(numbers.sum())),
                "avg" => Some(scale(numbers.sum()) / values.len() as f64),
                "min" => numbers.reduce(f64::min).map(scale),
                "max" => numbers.reduce(f64::max).map(scale),
                _ => Some(values.len() as f64),
            };
            (name, value)
        })
        .collect()
}

/// The rows of an answer at each of its times, by the region.
fn rows(answer: &Json) -> BTreeMap<u64, BTreeMap<String, Option<f64>>> {
    let mut all: BTreeMap<u64, BTreeMap<String, Option<f64>>> = BTreeMap::new();
    for series in answer.get("series").items() {
        let region = match series.get("labels") {
            Json::Object(labels) if labels.is_empty() => String::new(),
            labels => match labels.get("region") {
                Json::Null => String::new(),
                region => region.str().to_owned(),
            },
        };
        for point in series.get("points").items() {
            let at = point.items()[0].number();
            let value = match &point.items()[1] {
                Json::Null => None,
                value => Some(value.number()),
            };
            let old = all
                .entry(at as u64)
                .or_default()
                .insert(region.clone(), value);
            assert_eq!(old, None, "{region:?} has two rows at {at}");
        }
    }
    all
}

/// Random series over blocks and the ring, each question against a plain list of the samples.
#[test]
fn every_answer_is_that_of_a_plain_list() {
    cases("answers", 40, |rng| {
        let mut server = server(SETTINGS);
        let scopes = ["a", "a/x", "a/x/y", "a/z"];
        // A peer may call a region what an overflow was once called.
        let regions = ["", "eu", "us", "__other__"];
        let mut lines: Vec<Line> = (0..2 + rng.below(8))
            .map(|at| Line {
                scope: scopes[at as usize % 4],
                region: regions[at as usize / 4 % 4],
                is_gauge: rng.one_in(2),
                start_ms: 0,
                total: 0,
                points: vec![],
            })
            .collect();
        let ticks = 20 + rng.below(30);
        for tick in 0..ticks {
            let now = NOW + tick * SECOND;
            assert_eq!(server.observe(now, tick * SECOND), Gate::Open);
            let mut frame = Frame::new(tick + 1);
            let mut count = 0;
            for line in &mut lines {
                if rng.one_in(3) {
                    continue;
                }
                let ts = now - rng.below(1000);
                if line.points.last().is_some_and(|last| last.0 >= ts) {
                    continue;
                }
                count += 1;
                let eighths = rng.below(100);
                if line.is_gauge {
                    let value = eighths as f64 / 8.0 - 5.0;
                    line.points.push((ts, value));
                    frame.put(
                        ts,
                        line.scope,
                        "load",
                        line.region,
                        wire::SeriesKind::GaugeFloat,
                        None,
                        wire::SampleValue::Gauge(wire::GaugeValue::Float(
                            wire::Finite::new(value).unwrap(),
                        )),
                    );
                } else {
                    // One in ten starts over, and then all that it has is new.
                    let is_new = line.points.is_empty() || rng.one_in(10);
                    line.total = if is_new {
                        eighths
                    } else {
                        line.total + eighths
                    };
                    line.points.push((ts, eighths as f64));
                    line.start_ms = if is_new { ts - 1 } else { line.start_ms };
                    frame.put(
                        ts,
                        line.scope,
                        "hits",
                        line.region,
                        wire::SeriesKind::CumulativeCounterInt,
                        Some(line.start_ms),
                        wire::SampleValue::Counter(wire::CounterValue::Integer(line.total)),
                    );
                }
            }
            if count > 0 {
                server.push(7, "", &frame.encode()).unwrap();
            }
            if rng.one_in(12) {
                server.flush().unwrap();
            }
        }
        for _ in 0..6 {
            let is_gauge = rng.one_in(2);
            let measure = *rng.pick(if is_gauge {
                &["raw", "delta"]
            } else {
                &["rate", "increase"]
            });
            let combine = *rng.pick(&["sum", "avg", "min", "max", "count"]);
            let (window, stale) = (1 + rng.below(12), 2 + rng.below(9));
            let every = 1 + rng.below(3);
            let by_region = rng.one_in(2);
            let metric = if is_gauge { "load" } else { "hits" };
            let calls = if measure == "raw" {
                "raw".to_owned()
            } else {
                format!("{measure}({window}s)")
            };
            let by = if by_region { " by (region)" } else { "" };
            let query = format!(
                "metrics('a/**', '{metric}') | {calls} | {combine}{by} | every {every}s | stale {}s",
                stale.max(every)
            );
            let start = NOW + rng.below(ticks * SECOND);
            let end = start + 1 + rng.below(20 * SECOND);
            let answer = ask(&mut server, &query, start, Some(end));
            assert_eq!(answer.get("quality").get("exact"), &Json::Bool(true));
            let kind = if is_gauge { "gauge" } else { "counter" };
            for series in answer.get("series").items() {
                assert_eq!(series.get("kind").str(), kind);
                assert_eq!(series.get("scope").str(), "a");
            }
            let got = rows(&answer);
            let step = every * SECOND;
            let mut want = BTreeMap::new();
            // The start is in the range, and the end isn't.
            for at in (start.div_ceil(step) * step..end).step_by(step as usize) {
                let row = expected(
                    &lines,
                    by_region,
                    is_gauge,
                    measure,
                    window * SECOND,
                    stale.max(every) * SECOND,
                    combine,
                    at,
                );
                if !row.is_empty() {
                    want.insert(at, row);
                }
            }
            assert_eq!(got, want, "{query} from {start} to {end}");
        }
    });
}

/// The range evaluator adds settled increases. A reset keeps the earlier
/// increases in the window, whereas an end removes the previous lifetime.
#[test]
fn range_columns_preserve_backfilled_counter_lifetimes() {
    let at = NOW - 3600 * SECOND;
    for ended in [false, true] {
        let mut server = server(SETTINGS);
        let total = |frame: &mut Frame, tick: u64, value, start| {
            frame.put(
                at + tick * SECOND,
                "a",
                "hits",
                "",
                wire::SeriesKind::CumulativeCounterInt,
                start,
                wire::SampleValue::Counter(wire::CounterValue::Integer(value)),
            );
        };
        let mut first = Frame::new(1);
        total(&mut first, 2, 10, None);
        if ended {
            first.put(
                at + 2500,
                "a",
                "hits",
                "",
                wire::SeriesKind::CumulativeCounterInt,
                None,
                wire::SampleValue::EndOfSeries,
            );
        }
        total(&mut first, 3, if ended { 12 } else { 3 }, None);
        total(&mut first, 4, if ended { 20 } else { 12 }, None);
        server.push(7, "", &first.encode()).unwrap();
        server.flush().unwrap();
        let mut both = Frame::new(2);
        total(&mut both, 1, 7, Some(at));
        total(&mut both, 5, if ended { 25 } else { 15 }, Some(at + 2700));
        server.push(7, "", &both.encode()).unwrap();
        server.flush().unwrap();
        let query = "metrics('a', 'hits') | increase(10s) | sum | every 1s | stale 10s";
        // ask also compares every byte with full live keyframes.
        let got = rows(&ask(&mut server, query, at + SECOND, Some(at + 6 * SECOND)));
        let sums = if ended {
            [7, 10, 0, 8, 13]
        } else {
            [7, 10, 13, 22, 25]
        };
        for (i, sum) in sums.into_iter().enumerate() {
            let ts = at + (i as u64 + 1) * SECOND;
            assert_eq!(got[&ts][""], Some(f64::from(sum)), "ended={ended} ts={ts}");
        }
    }
}

#[test]
fn a_repeated_end_cannot_hide_a_later_backfill() {
    let at = NOW - 3600 * SECOND;
    let mut server = server(SETTINGS);
    let kind = wire::SeriesKind::CumulativeCounterInt;
    let count = |n| wire::SampleValue::Counter(wire::CounterValue::Integer(n));
    let mut first = Frame::new(1);
    first.put(at + 20 * SECOND, "a", "hits", "", kind, None, count(10));
    for tick in [25, 35] {
        first.put(
            at + tick * SECOND,
            "a",
            "hits",
            "",
            kind,
            None,
            wire::SampleValue::EndOfSeries,
        );
    }
    server.push(7, "", &first.encode()).unwrap();
    server.flush().unwrap();
    let mut backfill = Frame::new(2);
    backfill.put(
        at + 30 * SECOND,
        "a",
        "hits",
        "",
        kind,
        Some(at + 26 * SECOND),
        count(12),
    );
    server.push(7, "", &backfill.encode()).unwrap();
    server.flush().unwrap();
    let query = "metrics('a', 'hits') | increase(10s) | sum | every 1s | stale 10s";
    let got = rows(&ask(
        &mut server,
        query,
        at + 30 * SECOND,
        Some(at + 37 * SECOND),
    ));
    for tick in 30..=36 {
        assert_eq!(got[&(at + tick * SECOND)][""], Some(12.0), "tick={tick}");
    }
}

/// Compare every byte with live keyframes, including gaps after an end,
/// ties in the ranking, and a histogram spanning the block/ring boundary.
#[test]
fn range_columns_agree_with_live_membership_and_buckets() {
    cases("range_columns", 12, |rng| {
        let mut server = server(SETTINGS);
        for tick in 0..18 {
            let ts = NOW + tick * SECOND;
            assert_eq!(server.observe(ts, tick * SECOND), Gate::Open);
            let mut frame = Frame::new(tick + 1);
            for region in ["eu", "us", "ap"] {
                if tick > 0 && rng.one_in(5) {
                    frame.put(
                        ts,
                        "a",
                        "hits",
                        region,
                        wire::SeriesKind::UntypedEndOfSeries,
                        None,
                        wire::SampleValue::EndOfSeries,
                    );
                } else {
                    frame.delta(ts, "a", "hits", region, rng.below(3));
                }
                let mut hist = wire::ExpHistogram::new(
                    wire::Scale::new(3).unwrap(),
                    wire::BucketLimit::new(160).unwrap(),
                );
                hist.observe(wire::Finite::new(rng.below(16) as f64).unwrap(), 1)
                    .unwrap();
                frame.put(
                    ts,
                    "a",
                    "delay",
                    region,
                    wire::SeriesKind::DeltaHistogram { window_ms: SECOND },
                    None,
                    wire::SampleValue::Histogram(hist),
                );
            }
            server.push(7, "", &frame.encode()).unwrap();
            if tick == 8 {
                server.flush().unwrap();
            }
        }
        for (metric, fold) in [
            ("hits", "sum"),
            ("hits", "min"),
            ("hits", "max"),
            ("hits", "min by (region)"),
            ("hits", "max by (region)"),
            ("hits", "sum by (region) | topk(2, value)"),
            ("hits", "sum by (region) | topk(2, key)"),
            ("hits", "count_distinct(region)"),
            ("delay", "histogram_quantile(0.95)"),
            ("delay", "histogram_quantile(0.95) by (region)"),
            (
                "delay",
                "histogram_quantile(0.95) by (region) | topk(2, value)",
            ),
        ] {
            let query =
                format!("metrics('a', '{metric}') | increase(3s) | {fold} | every 1s | stale 4s");
            let start = NOW + rng.below(2) * SECOND;
            ask(&mut server, &query, start, Some(NOW + 18 * SECOND));
        }
    });
}

/// Differential checks for top-k (value and key), count_distinct (including
/// missing labels and shared distinct values), event counts (including
/// pre-step staleness and zero-count steps), and mixed-scale histograms.
#[test]
fn range_direct_paths_match_reference_on_edges() {
    cases("range_direct_edges", 16, |rng| {
        let mut server = server(SETTINGS);
        let regions = ["", "eu", "us", "ap", "sa"];
        let hosts = ["", "h1", "h2", "h3"];
        for tick in 0..20 {
            let ts = NOW + tick * SECOND;
            assert_eq!(server.observe(ts, tick * SECOND), Gate::Open);
            let mut frame = Frame::new(tick + 1);
            for (r_idx, region) in regions.iter().enumerate() {
                for (h_idx, host) in hosts.iter().enumerate() {
                    if rng.one_in(2) {
                        continue;
                    }
                    let make_labels = || {
                        let mut labels = wire::Labels::empty();
                        if !region.is_empty() {
                            labels.insert("region", region).unwrap();
                        }
                        if !host.is_empty() {
                            labels.insert("host", host).unwrap();
                        }
                        labels
                    };
                    if tick > 0 && rng.one_in(9) {
                        let sample = wire::MetricSample::new_typed(
                            ts,
                            "a",
                            "hits",
                            make_labels(),
                            wire::SeriesKind::UntypedEndOfSeries,
                            None,
                            wire::SampleValue::EndOfSeries,
                        )
                        .unwrap();
                        frame.0.push_sample(sample).unwrap();
                    } else {
                        // Small value range forces frequent ties for top-k.
                        let val = rng.below(3);
                        let sample = wire::MetricSample::new_typed(
                            ts,
                            "a",
                            "hits",
                            make_labels(),
                            wire::SeriesKind::DeltaCounterInt { window_ms: SECOND },
                            None,
                            wire::SampleValue::Counter(wire::CounterValue::Integer(val)),
                        )
                        .unwrap();
                        frame.0.push_sample(sample).unwrap();
                    }
                    // Signed-zero and equal gauge values for top-k / distinct on gauges.
                    if h_idx == 0 {
                        let gval = match rng.below(4) {
                            0 => -0.0,
                            1 => 0.0,
                            2 => -2.5,
                            _ => 2.5,
                        };
                        let sample = wire::MetricSample::new_typed(
                            ts,
                            "a",
                            "load",
                            make_labels(),
                            wire::SeriesKind::GaugeFloat,
                            None,
                            wire::SampleValue::Gauge(wire::GaugeValue::Float(
                                wire::Finite::new(gval).unwrap(),
                            )),
                        )
                        .unwrap();
                        frame.0.push_sample(sample).unwrap();
                    }
                    // Histograms with varying scales and positive/zero/negative observations.
                    if h_idx < 2 && r_idx < 3 {
                        let scale = if (tick + r_idx as u64) % 3 == 0 { 2 } else { 3 };
                        let mut hist = wire::ExpHistogram::new(
                            wire::Scale::new(scale).unwrap(),
                            wire::BucketLimit::new(160).unwrap(),
                        );
                        let obs = match rng.below(5) {
                            0 => 0.0,
                            1 => -((rng.below(10) + 1) as f64),
                            _ => (rng.below(30) + 1) as f64,
                        };
                        hist.observe(wire::Finite::new(obs).unwrap(), 1).unwrap();
                        let sample = wire::MetricSample::new_typed(
                            ts,
                            "a",
                            "lat",
                            make_labels(),
                            wire::SeriesKind::DeltaHistogram { window_ms: SECOND },
                            None,
                            wire::SampleValue::Histogram(hist),
                        )
                        .unwrap();
                        frame.0.push_sample(sample).unwrap();
                    }
                }
                if !rng.one_in(3) {
                    let scope = if r_idx % 2 == 0 { "a/x" } else { "a/y" };
                    let kind = if r_idx % 3 == 0 { "deploy" } else { "alert" };
                    let mut labels = wire::Labels::empty();
                    if !region.is_empty() {
                        labels.insert("region", region).unwrap();
                    }
                    let ev = wire::Event::new(tick * 10 + r_idx as u64, ts, scope, kind, labels)
                        .unwrap();
                    frame.0.push_event(ev).unwrap();
                }
            }
            server.push(7, "", &frame.encode()).unwrap();
            if tick == 9 {
                server.flush().unwrap();
            }
        }
        let start = NOW + (2 + rng.below(3)) * SECOND;
        let end = NOW + 20 * SECOND;
        for query in [
            "metrics('a', 'hits') | rate(3s) | sum by (region) | topk(1, value) | every 1s | stale 3s",
            "metrics('a', 'hits') | rate(5s) | sum by (region) | topk(2, value) | every 1s | stale 2s",
            "metrics('a', 'hits') | increase(3s) | avg by (region) | topk(3, value) | every 1s | stale 3s",
            "metrics('a', 'hits') | increase(3s) | sum by (region) | topk(2, key) | every 1s | stale 3s",
            "metrics('a', 'hits') | increase(3s) | sum by (region) | topk(10, value) | every 1s | stale 3s",
            "metrics('a', 'load') | raw | max by (region) | topk(2, value) | every 1s | stale 3s",
            "metrics('a', 'load') | delta(3s) | sum by (region) | topk(2, value) | every 1s | stale 3s",
            "metrics('a', 'hits') | rate(3s) | count_distinct(region) | every 1s | stale 3s",
            "metrics('a', 'hits') | increase(5s) | count_distinct(host) by (region) | every 1s | stale 2s",
            "metrics('a', 'hits') | increase(3s) | count_distinct(host) by (region) | topk(2, value) | every 1s | stale 3s",
            "metrics('a', 'load') | raw | count_distinct(region) | every 1s | stale 3s",
            "metrics('a', 'lat') | increase(4s) | histogram_quantile(0.5) | every 1s | stale 3s",
            "metrics('a', 'lat') | increase(4s) | histogram_quantile(0.95) by (region) | every 1s | stale 3s",
            "metrics('a', 'lat') | increase(5s) | histogram_quantile(0.95) by (region) | topk(2, value) | every 1s | stale 2s",
            "events('a/**') | count | every 1s | stale 3s",
            "events('a/**', 'deploy') | count | every 1s | stale 3s",
            "events('a/**') | count by (region) | every 1s | stale 3s",
            "events('a/**') | count by (prefix(1)) | every 1s | stale 3s",
        ] {
            ask(&mut server, query, start, Some(end));
        }
    });
}

/// Histogram merges with differing zero thresholds and scales are order-sensitive:
/// earliest-timestamp admission (scale 0) keeps a bucket straddling 1.5 alive,
/// whereas merging the two scale-2 series first folds it to zero.
#[test]
fn range_histogram_order_sensitivity_matches_reference() {
    let mut server = server(SETTINGS);
    let mut frame = Frame::new(1);
    let mut c = wire::ExpHistogram::new(
        wire::Scale::new(0).unwrap(),
        wire::BucketLimit::new(160).unwrap(),
    );
    c.observe(wire::Finite::new(0.0).unwrap(), 1).unwrap();
    let mut a = wire::ExpHistogram::new(
        wire::Scale::new(2).unwrap(),
        wire::BucketLimit::new(160).unwrap(),
    );
    a.observe(wire::Finite::new(1.125).unwrap(), 10).unwrap();
    let b = wire::ExpHistogram::from_runs(
        wire::Scale::new(2).unwrap(),
        wire::BucketLimit::new(160).unwrap(),
        wire::NonNegativeFinite::new(1.5).unwrap(),
        1,
        &[],
        &[],
        1,
        wire::Finite::new(0.0).unwrap(),
        None,
    )
    .unwrap();
    for (region, ts, hist) in [
        ("c", NOW + 100, c),
        ("a", NOW + 200, a),
        ("b", NOW + 300, b),
    ] {
        frame.put(
            ts,
            "a",
            "lat",
            region,
            wire::SeriesKind::DeltaHistogram { window_ms: SECOND },
            None,
            wire::SampleValue::Histogram(hist),
        );
    }
    server.push(7, "", &frame.encode()).unwrap();
    server.flush().unwrap();
    let query =
        "metrics('a', 'lat') | increase(5s) | histogram_quantile(0.95) | every 1s | stale 5s";
    ask(&mut server, query, NOW + SECOND, Some(NOW + 4 * SECOND));
}

/// Extrema remain byte-for-byte equal to the full replay across stale gaps and
/// returning series, with equal and signed-zero inputs included in the trace.
#[test]
fn range_extrema_match_reference_after_returning_series() {
    let mut server = server(SETTINGS);
    for tick in 0..5 {
        let ts = NOW + tick * SECOND;
        assert_eq!(server.observe(ts, tick * SECOND), Gate::Open);
        let mut frame = Frame::new(tick + 1);
        let values = match tick {
            0 => [("eu", -0.0), ("us", 0.0), ("", 0.0)],
            1 => [("eu", -3.0), ("", 0.0), ("", 0.0)],
            3 => [("us", -3.0), ("", 0.0), ("", 0.0)],
            4 => [("eu", 2.0), ("", 0.0), ("", 0.0)],
            _ => [("", 0.0), ("", 0.0), ("", 0.0)],
        };
        for (region, value) in values {
            if region.is_empty() {
                continue;
            }
            frame.put(
                ts,
                "a",
                "load",
                region,
                wire::SeriesKind::GaugeFloat,
                None,
                wire::SampleValue::Gauge(wire::GaugeValue::Float(
                    wire::Finite::new(value).unwrap(),
                )),
            );
        }
        server.push(7, "", &frame.encode()).unwrap();
        if tick == 1 {
            server.flush().unwrap();
        }
    }
    for aggregate in ["min", "max"] {
        for by in ["", " by (region)"] {
            let query =
                format!("metrics('a', 'load') | raw | {aggregate}{by} | every 1s | stale 2s");
            let answer = ask(&mut server, &query, NOW, Some(NOW + 5 * SECOND));
            assert_eq!(answer.get("quality").get("exact"), &Json::Bool(true));
        }
    }
}

/// The two unit increments must round together, even across the silent
/// interval. Rounding the first series before the sum loses one of them.
#[test]
fn returning_series_rejoin_long_windows_before_rounding() {
    let mut server = server(SETTINGS);
    let big = (1u64 << 53) as f64;
    for (tick, region, value) in [
        (0, "eu", big),
        (1, "eu", 1.0),
        (3, "us", 1.0),
        (4, "eu", 0.0),
    ] {
        let ts = NOW + tick * SECOND;
        assert_eq!(server.observe(ts, tick * SECOND), Gate::Open);
        let mut frame = Frame::new(tick + 1);
        frame.put(
            ts,
            "a",
            "hits",
            region,
            wire::SeriesKind::DeltaCounterFloat { window_ms: SECOND },
            None,
            wire::SampleValue::Counter(wire::CounterValue::Float(
                wire::NonNegativeFinite::new(value).unwrap(),
            )),
        );
        server.push(7, "", &frame.encode()).unwrap();
        if tick == 1 {
            server.flush().unwrap();
        }
    }
    let query = "metrics('a', 'hits') | increase(5m) | sum | every 1s | stale 2s";
    let got = rows(&ask(&mut server, query, NOW, Some(NOW + 5 * SECOND)));
    assert_eq!(got[&(NOW + 3 * SECOND)][""], Some(1.0));
    assert_eq!(got[&(NOW + 4 * SECOND)][""], Some(big + 2.0));
}

#[test]
fn deterministic_cases() {
    assert!(core::served_case(b""));
}

/// The best rows of each step are there, and nothing that one of them is below.
#[test]
fn the_highest_groups_are_those_of_each_step() {
    let mut server = server(SETTINGS);
    for tick in 0..10u64 {
        server.observe(NOW + tick * SECOND, tick * SECOND);
        let mut frame = Frame::new(tick + 1);
        for (at, region) in ["eu", "us", "ap"].into_iter().enumerate() {
            frame.delta(
                NOW + tick * SECOND,
                "a",
                "hits",
                region,
                (at as u64 + tick) % 3 + 1,
            );
        }
        server.push(1, "", &frame.encode()).unwrap();
    }
    let query = "metrics('a', 'hits') | increase(1s) | sum by (region) | topk(1, value)";
    let answer = rows(&ask(&mut server, query, NOW, None));
    assert_eq!(answer.len(), 9);
    for (at, row) in answer {
        let tick = (at - NOW) / SECOND;
        let best = ["eu", "us", "ap"][((2 + 3 - tick % 3) % 3) as usize];
        assert_eq!(
            row,
            BTreeMap::from([(best.to_owned(), Some(3.0))]),
            "{tick}"
        );
    }
}

/// What was folded is no text, so a peer that sends the old marker as a label is still told from it.
#[test]
fn a_folded_group_is_never_one_that_a_peer_named() {
    let few = SETTINGS.replace("max-series-per-scope 32", "max-series-per-scope 4");
    let mut server = server(&few);
    let mut frame = Frame::new(1);
    frame.delta(NOW, "a", "hits", "__other__", 1);
    for at in 0..40 {
        frame.delta(NOW, "a", "hits", &format!("r{at}"), 1);
    }
    frame.delta(NOW, "b", "hits", "eu", 1);
    server.push(1, "", &frame.encode()).unwrap();
    let query = "metrics('a/**', 'hits') | increase(5s) | sum by (region)";
    let answer = ask(&mut server, query, NOW, Some(NOW + 1));
    let regions: Vec<_> = answer
        .get("series")
        .items()
        .iter()
        .map(|series| series.get("labels").get("region").clone())
        .collect();
    let folded = Json::Object(vec![("folded".to_owned(), Json::Bool(true))]);
    assert_eq!(
        regions.iter().filter(|region| **region == folded).count(),
        1
    );
    assert!(regions.contains(&Json::Text("__other__".to_owned())));
    let sum: f64 = rows_with_folded(&answer);
    assert_eq!(sum, 41.0, "folding loses no sample");
    let quality = answer.get("quality");
    assert_eq!(quality.get("exact"), &Json::Bool(false));
    assert_eq!(quality.get("scopes").items()[0].get("scope").str(), "a");

    // The next tenant has nothing to do with it, and isn't told either.
    let query = "metrics('b/**', 'hits') | increase(5s) | sum by (region)";
    let answer = ask(&mut server, query, NOW, Some(NOW + 1));
    assert_eq!(answer.get("quality").get("exact"), &Json::Bool(true));
    assert_eq!(answer.get("quality").get("scopes").items(), []);
}

fn rows_with_folded(answer: &Json) -> f64 {
    let series = answer.get("series").items().iter();
    series
        .flat_map(|series| series.get("points").items())
        .map(|point| point.items()[1].number())
        .sum()
}

/// Beyond the last limit samples are lost, and no answer that lacks them calls itself exact, stored or not.
#[test]
fn shed_samples_are_told_at_the_scope_that_lost_them() {
    let few = SETTINGS
        .replace("max-series 64", "max-series 8")
        .replace("max-series-per-scope 32", "max-series-per-scope 8");
    for is_stored in [false, true] {
        let mut server = server(&few);
        for batch in 0..4 {
            let mut frame = Frame::new(batch + 1);
            for at in 0..16 {
                frame.delta(NOW, "a/web", &format!("hits_{}", batch * 16 + at), "", 1);
            }
            server.push(1, "", &frame.encode()).unwrap();
        }
        if is_stored {
            server.flush().unwrap();
        }
        let query = "metrics('a/**', 'hits_0') | increase(5s) | sum";
        let answer = ask(&mut server, query, NOW, Some(NOW + 1));
        let quality = answer.get("quality");
        assert_eq!(quality.get("exact"), &Json::Bool(false), "{answer:?}");
        assert!(
            quality
                .get("flags")
                .items()
                .contains(&Json::Text("cardinality_shed".to_owned())),
            "{answer:?}"
        );
        for scope in quality.get("scopes").items() {
            assert!(scope.get("scope").str().starts_with('a'), "{answer:?}");
        }
        let (_, health) = send(&mut server, "GET", "/health", "root", "");
        assert!(Json::parse(&health).get("cardinality_dropped").number() > 0.0);
    }
}

/// The ring has no prefix of such a tenant that could be marked, so what they lost is noted above their scope.
#[test]
fn a_tenant_without_any_room_is_never_told_that_an_answer_is_exact() {
    let few = SETTINGS.replace("max-children-per-prefix 16", "max-children-per-prefix 2");
    assert_ne!(few, SETTINGS);
    for is_stored in [false, true] {
        let mut server = server(&few);
        for (at, tenant) in ["a", "b", "c", "d"].into_iter().enumerate() {
            let mut frame = Frame::new(at as u64 + 1);
            frame.delta(NOW, &format!("{tenant}/web"), "hits", "", 1);
            server.push(1, "", &frame.encode()).unwrap();
        }
        if is_stored {
            server.flush().unwrap();
        }
        for tenant in ["c", "d"] {
            let query = format!("metrics('{tenant}/**', 'hits') | increase(5s) | sum");
            let answer = ask(&mut server, &query, NOW, Some(NOW + 1));
            let quality = answer.get("quality");
            assert_eq!(quality.get("exact"), &Json::Bool(false), "{answer:?}");
            assert!(!quality.get("flags").items().is_empty(), "{answer:?}");
        }
    }
}

#[test]
fn events_have_all_that_they_came_with() {
    let mut server = server(SETTINGS);
    let mut frame = Frame::new(1);
    let mut event = wire::Event::new(3, NOW, "a/web", "deploy", wire::Labels::empty()).unwrap();
    event.push_field("by", "\"</script>\\é").unwrap();
    frame.0.push_event(event).unwrap();
    server.push(u64::MAX - 1, "", &frame.encode()).unwrap();
    let answer = ask(&mut server, "events('a/**', 'deploy')", NOW, Some(NOW + 1));
    let [event] = answer.get("events").items() else {
        panic!("{answer:?}")
    };
    assert_eq!(event.get("scope").str(), "a/web");
    assert_eq!(event.get("emitter_id").str(), (u64::MAX - 1).to_string());
    assert_eq!(event.get("fields").get("by").str(), "\"</script>\\é");
    let none = ask(
        &mut server,
        "events('a/**', 'deploy')",
        NOW + 1,
        Some(NOW + 2),
    );
    assert_eq!(none.get("events").items(), []);
    let count = ask(
        &mut server,
        "events('a/**') | count | every 1s",
        NOW,
        Some(NOW + 1),
    );
    assert_eq!(rows(&count)[&NOW][""], Some(1.0));
}

/// Who may do what, by route and credential.
#[test]
fn each_route_takes_only_who_may_have_it() {
    let mut server = server(SETTINGS);
    let own = asked(
        "metrics('a/**', 'hits') | increase(1s) | sum",
        NOW - 1,
        None,
    );
    let other = asked(
        "metrics('b/**', 'hits') | increase(1s) | sum",
        NOW - 1,
        None,
    );
    let all = asked("metrics('**', 'hits') | increase(1s) | sum", NOW - 1, None);
    let query = "/v1/query";
    let write = "/api/v1/write";
    for token in ["", "nobody"] {
        let known = send(&mut server, "GET", "/api/v1/query", token, "");
        assert_eq!(known.0, 401);
        for path in ["/api/v1/nonexistent", "/api/v1/metadata", write] {
            assert_eq!(send(&mut server, "GET", path, token, ""), known);
        }
    }
    for (method, path, token, body, want) in [
        ("GET", "/health", "", "", 401),
        ("GET", "/health", "nobody", "", 401),
        ("GET", "/health", "read", "", 403),
        ("GET", "/health", "write", "", 403),
        ("GET", "/health", "gone", "", 403),
        ("GET", "/health", "root", "", 200),
        ("POST", "/health", "root", "", 405),
        ("POST", query, "", &own, 401),
        ("POST", query, "nobody", &own, 401),
        ("POST", query, "read", &own, 200),
        ("POST", query, "read", &other, 403),
        ("POST", query, "write", &own, 403),
        ("POST", query, "gone", &own, 403),
        ("POST", query, "root", &other, 200),
        ("GET", query, "root", "", 405),
        ("POST", write, "", "x", 401),
        ("POST", write, "read", "x", 403),
        ("POST", write, "gone", "x", 403),
        ("POST", write, "write", "x", 415),
        ("POST", "/api/v1/import/prometheus", "read", "x", 403),
        ("POST", "/v1/metrics", "read", "x", 403),
        ("GET", "/", "", "", 401),
        ("GET", "/", "read", "", 404),
    ] {
        let (status, body) = send(&mut server, method, path, token, body);
        assert_eq!(status, want, "{method} {path} {token}: {body}");
        Json::parse(&body);
    }
    let refused_write = send(&mut server, "POST", write, "write", "x");
    assert_eq!(refused_write.0, 415);
    assert!(
        refused_write.1.contains("unsupported_media_type"),
        "{}",
        refused_write.1
    );
    let unknown = send(&mut server, "GET", "/api/v1/unknown", "root", "");
    assert_eq!(unknown.0, 404);
    assert!(unknown.1.contains("\"status\":\"error\""), "{}", unknown.1);
    // All of a tenant isn't all there is.
    let (status, _) = send(&mut server, "POST", query, "read", &all);
    assert_ne!(status, 200);
}

fn many_names(count: usize) -> String {
    let names: Vec<_> = (0..count).map(|at| format!("\"n{at}\":1")).collect();
    names.join(",")
}

/// The range has its start and not its end, and an answer says where the same plan is live.
#[test]
fn a_question_has_a_range_and_a_track() {
    let mut server = server(SETTINGS);
    let mut frame = Frame::new(1);
    for at in 0..3 {
        frame.delta(NOW + at, "a", "hits", "", 1 << at);
    }
    server.push(1, "", &frame.encode()).unwrap();
    server.observe(NOW + SECOND, SECOND);
    let query = "metrics('a', 'hits') | increase(1s) | sum | every 100ms";
    let answer = ask(&mut server, query, NOW, Some(NOW + 200));
    let got = rows(&answer);
    assert_eq!(got[&NOW][""], Some(1.0));
    assert_eq!(got[&(NOW + 100)][""], Some(7.0));
    assert_eq!(got.len(), 2);
    let track = answer.get("track").str();
    let name = track.strip_prefix("a/.metrics/q/").unwrap();
    assert!(
        name.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    );
    // Spaces don't make another plan.
    let same = ask(
        &mut server,
        "metrics( 'a' ,'hits')|increase(1000ms)|sum|every 100ms",
        NOW,
        None,
    );
    assert_eq!(same.get("track"), answer.get("track"));
    assert_eq!(same.get("end_ms").number(), (NOW + SECOND) as f64);

    let good = asked(query, NOW, Some(NOW + 1));
    for (body, want) in [
        (good.clone(), 200),
        (asked(query, NOW, Some(NOW)), 400),
        (asked(query, NOW + 1, Some(NOW)), 400),
        (asked(query, NOW + SECOND, None), 400),
        (asked("nonsense", NOW, None), 400),
        (asked("metrics('a', 'hits') | sum", NOW, None), 422),
        (asked("metrics('a', 'hits') | raw | sum", NOW, None), 422),
        (asked(query, 0, None), 422),
        (good.replace("\"start_ms\"", "\"start\""), 400),
        (
            good.replace("\"start_ms\"", "\"end_ms\":5,\"start_ms\""),
            400,
        ),
        (good.replace("{\"query\"", "{\"step\":1,\"query\""), 400),
        (good.replace(&NOW.to_string(), "-1"), 400),
        (good.replace(&NOW.to_string(), "1e3"), 400),
        (good.replace(&NOW.to_string(), "\"5\""), 400),
        (format!("{good} x"), 400),
        (format!("{{{}}}", many_names(16)), 400),
        (format!("{{{}}}", many_names(17)), 422),
        ("[]".to_owned(), 400),
        ("{}".to_owned(), 400),
        (String::new(), 400),
    ] {
        let (status, answer) = send(&mut server, "POST", "/v1/query", "root", &body);
        assert_eq!(status, want, "{body}: {answer}");
        assert_eq!(server.reader_count(), 0);
    }
}

const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;

/// Goes on to a time with no step that is a jump.
fn wait(server: &mut Server, seen: &mut u64, until: u64) {
    while *seen < until {
        *seen = until.min(*seen + MINUTE);
        server.observe(*seen, *seen - NOW);
    }
}

/// Once the raw samples are gone, steps of whole minutes and hours read the rollups of those, and have what they said.
#[test]
fn history_past_the_raw_samples_is_read_from_rollups() {
    // What is at the very step is in the bucket that begins there, and so it is in the next step.
    for offset in [0, 1, MINUTE - 1] {
        rolled_up_history(offset);
    }
}

fn rolled_up_history(offset: u64) {
    let settings = format!("{SETTINGS}\nraw-ms 7200000");
    let mut server = server(&settings);
    // The first full hour after the start, and what each minute of the three after it adds.
    let first = NOW.div_ceil(HOUR) * HOUR;
    let added = |minute: u64| minute % 7 + 1;
    let mut seen = NOW;
    for minute in 0..180 {
        let ts = first + minute * MINUTE + offset;
        wait(&mut server, &mut seen, ts);
        let mut frame = Frame::new(minute + 1);
        frame.delta(ts, "a", "hits", "eu", added(minute));
        let level = wire::SampleValue::Gauge(wire::GaugeValue::Integer(minute as i64));
        frame.put(
            ts,
            "a",
            "load",
            "eu",
            wire::SeriesKind::GaugeInt,
            None,
            level,
        );
        for at in 0..added(minute) {
            let seq = minute * 7 + at;
            let event = wire::Event::new(seq, ts, "a", "deploy", wire::Labels::empty());
            frame.0.push_event(event.unwrap()).unwrap();
        }
        server.push(1, "", &frame.encode()).unwrap();
        server.flush().unwrap();
    }
    let questions = |every: &str| {
        [
            format!("metrics('a/**', 'hits') | increase({every}) | sum | every {every}"),
            format!("events('a/**') | count | every {every}"),
            format!("metrics('a/**', 'load') | raw | sum | every {every}"),
        ]
    };
    let (start, end) = (first + HOUR, first + 3 * HOUR);
    let check = |server: &mut Server, every: &str, width: u64, resolution: f64| {
        let [hits, events, load] = questions(every);
        let step = width / MINUTE;
        for query in [hits, events] {
            let answer = ask(server, &query, start, Some(end));
            assert_eq!(answer.get("resolution_ms").number(), resolution, "{query}");
            assert_eq!(answer.get("quality").get("exact"), &Json::Bool(true));
            let answer = rows(&answer);
            assert_eq!(answer.len() as u64, 120 / step);
            for (at, row) in &answer {
                let minute = (at - first) / MINUTE;
                let sum: u64 = (minute - step..minute).map(added).sum();
                assert_eq!(row[""], Some(sum as f64), "{query} at {minute} + {offset}");
            }
        }
        let answer = ask(server, &load, start, Some(end));
        assert_eq!(answer.get("resolution_ms").number(), resolution, "{every}");
        let answer = rows(&answer);
        assert_eq!(answer.len() as u64, 120 / step);
        for (at, row) in &answer {
            let minute = (at - first) / MINUTE;
            assert_eq!(row[""], Some((minute - 1) as f64), "{every} at {minute}");
        }
    };
    check(&mut server, "1m", MINUTE, 1.0);
    check(&mut server, "1h", HOUR, 1.0);

    // Long after, no raw sample of these hours is left.
    let blocks = server.block_count();
    wait(&mut server, &mut seen, first + 8 * HOUR);
    assert!(server.compact("a").unwrap() > 0);
    assert!(server.block_count() < blocks);
    check(&mut server, "1m", MINUTE, MINUTE as f64);
    check(&mut server, "1h", HOUR, HOUR as f64);
    // Steps that no rollup has are refused instead of answered with a part.
    let query = "metrics('a/**', 'hits') | increase(1m) | sum | every 30s";
    let (status, body) = send(
        &mut server,
        "POST",
        "/v1/query",
        "root",
        &asked(query, start, Some(end)),
    );
    assert_eq!(
        (status, body.contains("resolution_unavailable")),
        (422, true),
        "{body}"
    );
}

/// Compaction only has a directory to go by, and learns from a block whose it is.
#[test]
fn every_tenant_is_rolled_up_and_expires() {
    let long = "x".repeat(200);
    for (tenant, has_samples) in [
        ("quiet", false),
        ("team\\/api", true),
        ("team\\/quiet", false),
        (long.as_str(), true),
        (long.as_str(), false),
    ] {
        let mut server = server(&format!("{SETTINGS}\nraw-ms 7200000"));
        let first = NOW.div_ceil(HOUR) * HOUR;
        let mut seen = NOW;
        let scope = format!("{tenant}/node1");
        for minute in 0..60 {
            let ts = first + minute * MINUTE;
            wait(&mut server, &mut seen, ts);
            let mut frame = Frame::new(minute + 1);
            if has_samples {
                frame.delta(ts, &scope, "hits", "", 1);
            } else {
                let event = wire::Event::new(minute, ts, &scope, "deploy", wire::Labels::empty());
                frame.0.push_event(event.unwrap()).unwrap();
            }
            server.push(1, "", &frame.encode()).unwrap();
            server.flush().unwrap();
        }
        assert_eq!(server.block_count(), 60);
        wait(&mut server, &mut seen, first + 8 * HOUR);
        assert!(server.compact(tenant).unwrap() > 0, "{scope}");
        // The newest block of each tier stays, and few others do.
        let left = server.block_count();
        assert!(left < 12, "{left} blocks of {scope}");
        let what = if has_samples {
            "'hits') | increase(1m) | sum"
        } else {
            "'deploy') | count"
        };
        let signal = if has_samples { "metrics" } else { "events" };
        let query = format!("{signal}('{tenant}/**', {what} | every 1m").replace('\\', "\\\\");
        let answer = ask(
            &mut server,
            &query,
            first + 10 * MINUTE,
            Some(first + 50 * MINUTE),
        );
        assert_eq!(answer.get("resolution_ms").number(), MINUTE as f64);
        let answer = rows(&answer);
        assert_eq!(answer.len(), 40, "{scope}");
        assert!(answer.values().all(|row| row[""] == Some(1.0)), "{scope}");
    }
}

/// A host that slept goes on with the new time once all that it had is stored. One whose time was set doesn't.
#[test]
fn a_jump_of_the_clock_stops_everybody_until_all_is_stored() {
    let body = asked(
        "metrics('a', 'hits') | increase(1s) | sum",
        NOW,
        Some(NOW + SECOND),
    );
    let mut server = server(SETTINGS);
    let mut frame = Frame::new(1);
    frame.delta(NOW, "a", "hits", "", 5);
    server.push(1, "", &frame.encode()).unwrap();
    let mut next = Frame::new(2);
    next.delta(NOW, "a", "hits", "", 6);
    let hour = 3600 * SECOND;

    // Only the time of day moved, forward or back.
    for wall in [NOW + hour, NOW - hour] {
        assert_eq!(server.observe(wall, 100), Gate::Unconfirmed);
        assert_eq!(server.push(1, "", &next.encode()), Err(Refusal::ClockJump));
        assert_eq!(server.resume(wall, 100), Err(Refusal::ClockJump));
        assert_eq!(send(&mut server, "POST", "/v1/query", "root", &body).0, 503);
        let (status, health) = send(&mut server, "GET", "/health", "root", "");
        assert_eq!(status, 503);
        assert_eq!(
            Json::parse(&health).get("status").str(),
            "clock_unconfirmed"
        );
        assert_eq!(server.block_count(), 0);
    }
    // Both clocks have the hour. The old samples would leave the window with it, so they are stored first.
    assert_eq!(server.observe(NOW + hour, hour), Gate::Flushing);
    assert_eq!(server.push(1, "", &next.encode()), Err(Refusal::ClockJump));
    assert_eq!(server.resume(NOW + hour, hour), Err(Refusal::Backpressure));
    assert_eq!(send(&mut server, "POST", "/v1/query", "root", &body).0, 503);
    assert_eq!(server.flush(), Ok(true));
    assert_eq!(server.push(1, "", &next.encode()), Err(Refusal::ClockJump));
    assert_eq!(server.resume(NOW + hour, hour), Ok(()));
    let (status, answer) = send(&mut server, "POST", "/v1/query", "root", &body);
    assert_eq!(status, 200);
    let answer = Json::parse(&answer);
    assert_eq!(rows(&answer)[&NOW][""], Some(5.0));
    assert_eq!(answer.get("quality").get("exact"), &Json::Bool(true));
}

#[test]
fn bounded_corrections_need_three_readings_and_a_durable_cut() {
    let query = "metrics('a', 'hits') | increase(1s) | sum";
    for base in [NOW - 30_000, NOW + 30_000, NOW + MINUTE] {
        let mut server = server(SETTINGS);
        let mut old = Frame::new(1);
        old.delta(NOW, "a", "hits", "", 5);
        server.push(1, "", &old.encode()).unwrap();
        // A different offset, then a duplicate reading. Neither contributes an interval.
        for (wall, boot) in [
            (NOW + 12_000, 10),
            (base + 100, 100),
            (base + 100, 100),
            (base + 200, 200),
        ] {
            assert_eq!(server.observe(wall, boot), Gate::Unconfirmed);
            assert_eq!(server.resume(wall, boot), Err(Refusal::ClockJump));
            assert_eq!(
                send(
                    &mut server,
                    "POST",
                    "/v1/query",
                    "root",
                    &asked(query, NOW, Some(NOW + 1))
                )
                .0,
                503
            );
        }
        let now = base + 300;
        assert_eq!(server.observe(now, 300), Gate::Unconfirmed);
        assert_eq!(server.resume(now, 300), Err(Refusal::Backpressure));
        assert_eq!(server.block_count(), 0);
        assert_eq!(server.flush(), Ok(true));
        assert_eq!(server.block_count(), 1);
        assert_eq!(server.resume(now, 300), Ok(()));
        let (status, report) = send(&mut server, "GET", "/health", "root", "");
        assert_eq!(status, 200);
        assert_eq!(
            Json::parse(&report).get("retention_frozen"),
            &Json::Bool(true)
        );
        let mut next = Frame::new(2);
        next.delta(base, "a", "hits", "", 7);
        server.push(1, "", &next.encode()).unwrap();
        let answer = ask(&mut server, query, NOW.min(base), Some(NOW.max(base) + 1));
        assert_eq!(rows(&answer)[&NOW][""], Some(5.0));
        assert_eq!(rows(&answer)[&base][""], Some(7.0));
        assert_eq!(server.flush(), Ok(true));
        let pinned = server.block_count();
        // Even a subsequent, independently advancing boot clock cannot unfreeze retention.
        let later = 730 * 24 * HOUR;
        assert_eq!(server.observe(base + later, later), Gate::Flushing);
        assert_eq!(server.resume(base + later, later), Ok(()));
        assert_eq!(server.compact("a"), Ok(0));
        assert_eq!(server.block_count(), pinned);
    }
}

#[test]
fn credentials_expire_by_boot_time_even_if_the_wall_clock_stops() {
    for checked in [0, 1, NOW, u64::MAX - SECOND, u64::MAX] {
        for elapsed in [0, 1, SECOND - 1, SECOND, SECOND + 1] {
            if let Some(now) = checked.checked_add(elapsed) {
                assert_eq!(core::fresh(checked, now), elapsed < SECOND);
            }
        }
        if checked != 0 {
            assert!(!core::fresh(checked, checked - 1));
        }
    }
}

#[test]
fn backward_correction_keeps_history_staging_and_retention_on_ring_time() {
    let mut server = server(SETTINGS);
    let high = NOW + 9 * SECOND;
    assert_eq!(server.observe(high, 9000), Gate::Open);
    for elapsed in [0, 100, 200] {
        let wall = high - 30 * SECOND + elapsed;
        let boot = 9000 + elapsed;
        assert_eq!(server.observe(wall, boot), Gate::Unconfirmed);
        if elapsed == 200 {
            assert_eq!(server.resume(wall, boot), Ok(()));
        }
    }
    // Between the old and new hot cutoffs. The ring has passed it, so history must take it.
    let sample = high - 905 * SECOND;
    let mut frame = Frame::new(1);
    frame.delta(sample, "a", "hits", "", 13);
    server.push(1, "", &frame.encode()).unwrap();
    assert_eq!(server.flush(), Ok(true));
    let query = "metrics('a', 'hits') | increase(1s) | sum";
    let answer = ask(&mut server, query, sample, Some(sample + 1));
    assert_eq!(rows(&answer)[&sample][""], Some(13.0));
    // A non-aligned raw range before the original cutoff must remain unavailable.
    let expired = high - 7 * 24 * HOUR - 5 * SECOND;
    let (status, body) = send(
        &mut server,
        "POST",
        "/v1/query",
        "root",
        &asked(query, expired, Some(expired + SECOND)),
    );
    assert_eq!(status, 422, "{body}");
    assert!(body.contains("resolution_unavailable"));
}

#[test]
fn stable_two_year_wall_step_never_expires_a_block() {
    let years = 730 * 24 * HOUR;
    for confirmed in [true, false] {
        let mut server = server(SETTINGS);
        // Expiration always protects the newest block of each tier. Give it older
        // blocks in separate hours that a confirmed clock must actually retire.
        let mut seen = NOW;
        for hour in 0..6 {
            let at = NOW + hour * HOUR;
            wait(&mut server, &mut seen, at);
            let mut frame = Frame::new(hour + 1);
            frame.delta(at, "a", "hits", "", 5);
            server.push(1, "", &frame.encode()).unwrap();
            assert_eq!(server.flush(), Ok(true));
        }
        assert_eq!(server.block_count(), 6);
        for tick in 1..=10 {
            let wall = seen + years + tick * 100;
            let boot = seen - NOW + if confirmed { years } else { 0 } + tick * 100;
            let gate = server.observe(wall, boot);
            if confirmed {
                if tick == 1 {
                    assert_eq!(server.resume(wall, boot), Ok(()));
                }
            } else {
                assert_eq!(gate, Gate::Unconfirmed);
                assert_eq!(server.resume(wall, boot), Err(Refusal::ClockJump));
            }
            let steps = server.compact("a").unwrap();
            if confirmed {
                assert!(server.block_count() < 6);
            } else {
                assert_eq!(steps, 0);
                assert_eq!(server.block_count(), 6);
            }
        }
    }
}

#[test]
fn landlock_masks_both_ruleset_and_path_rights() {
    for abi in 0..=7 {
        for opt_in in [false, true] {
            let policy = core::landlock(abi, opt_in);
            if abi == 0 || (abi < 4 && !opt_in) {
                assert!(policy.is_none());
                continue;
            }
            let policy = policy.unwrap();
            let bits = match abi {
                1 => 13,
                2 => 14,
                3 | 4 => 15,
                _ => 16,
            };
            let mask = ((1_u32 << bits) - 1) as u16;
            assert_eq!(policy.fs, mask);
            assert_eq!(policy.data, mask & 0x41ae);
            assert_eq!(policy.certificates, mask & 12);
            assert_eq!(policy.net, if abi >= 4 { 3 } else { 0 });
            assert_eq!(policy.scoped, if abi >= 6 { 3 } else { 0 });
        }
    }
    assert_eq!(core::clock_case(u64::MAX, 0, u64::MAX, 1), 2);
}

/// Judges against a plain reading of the rule.
#[test]
fn only_time_that_both_clocks_have_is_believed() {
    cases("clock", 2000, |rng| {
        let (wall, boot) = (1_000_000 + rng.below(1000), rng.below(1_000_000));
        let far = [
            0, 1, 5000, 9_999, 10_000, 10_001, 59_999, 60_000, 60_001, 90_000,
        ];
        let passed = *rng.pick(&far);
        let drift = *rng.pick(&far) as i64 * if rng.one_in(2) { 1 } else { -1 };
        let now = (wall as i64 + passed as i64 + drift) as u64;
        let want = if drift.abs() > 10_000 {
            2
        } else if passed > 60_000 || now > wall + 60_000 {
            1
        } else {
            0
        };
        assert_eq!(core::clock_case(wall, boot, now, boot + passed), want);
    });
}

/// The server's own state is a tenant like others, which only the operator may read.
#[test]
fn the_server_measures_itself() {
    let mut server = server(SETTINGS);
    let mut frame = Frame::new(1);
    frame.delta(NOW, "a", "hits", "", 5);
    server.push(1, "", &frame.encode()).unwrap();
    for tick in 1..4 {
        server.observe(NOW + tick * SECOND, tick * SECOND);
        server.push_own().unwrap();
    }
    let query = "metrics('.self', 'server.samples') | increase(1m) | sum";
    let answer = ask(&mut server, query, NOW + 2 * SECOND, None);
    assert_eq!(rows(&answer)[&(NOW + 2 * SECOND)][""], Some(21.0));
    let body = asked(query, NOW, None);
    assert_eq!(send(&mut server, "POST", "/v1/query", "read", &body).0, 403);
    // A subscribing relay with a root grant cannot read `.self` or its descendants either,
    // while non-`.self` look-alikes and ordinary tenants remain readable.
    let active_relay_auth = AUTH.replace(
        "\"revoked\":[\"283bb9deef02e6843abfb538efa1eca70801bd8a701c3f98191e123496339247\"]",
        "\"revoked\":[]",
    );
    let mut relay_server = Server::new(SETTINGS, &active_relay_auth, NOW, 0).unwrap();
    let mut sample = Frame::new(1);
    sample.delta(NOW, "a", "hits", "", 5);
    sample.delta(NOW, ".selfish", "hits", "", 2);
    sample.delta(NOW, "a/.self", "hits", "", 3);
    relay_server.push(1, "", &sample.encode()).unwrap();
    relay_server.observe(NOW + SECOND, SECOND);
    relay_server.push_own().unwrap();
    for forbidden in [
        "metrics('.self', 'server.samples') | increase(1m) | sum",
        "metrics('.self/**', 'server.samples') | increase(1m) | sum",
        "metrics('.self/sub', 'server.samples') | increase(1m) | sum",
        "events('.self/**')",
    ] {
        let req = asked(forbidden, NOW, None);
        assert_eq!(
            send(&mut relay_server, "POST", "/v1/query", "gone", &req).0,
            403,
            "relay must not query {forbidden}"
        );
        assert_eq!(
            send(&mut relay_server, "POST", "/v1/query", "root", &req).0,
            200,
            "system must still query {forbidden}"
        );
    }
    for allowed in [
        "metrics('a/**', 'hits') | increase(1m) | sum",
        "metrics('.selfish', 'hits') | increase(1m) | sum",
        "metrics('a/.self', 'hits') | increase(1m) | sum",
    ] {
        let req = asked(allowed, NOW, None);
        assert_eq!(
            send(&mut relay_server, "POST", "/v1/query", "gone", &req).0,
            200,
            "relay must still query {allowed}"
        );
    }
    // And nobody else writes there.
    let mut fake = Frame::new(1);
    fake.delta(NOW, ".self", "server.samples", "", 1);
    assert_eq!(
        server.push(1, "a", &fake.encode()),
        Err(Refusal::Unauthorized)
    );
}

/// A setting that stands in the way of a safe start, and what is said of it.
#[test]
fn a_start_refuses_what_makes_no_sense() {
    assert_eq!(core::config_case(SETTINGS), None);
    let change = |from: &str, to: &str| {
        assert!(SETTINGS.contains(from));
        core::config_case(&SETTINGS.replace(from, to))
    };
    let add = |line: &str| core::config_case(&format!("{SETTINGS}\n{line}"));
    for (at, (got, want)) in [
        (change("durability frame-log\n", ""), "durability"),
        (change("frame-log", "none"), "no such value"),
        (change("frame-log", "ha-micro-block"), "ha-confirmed"),
        (
            change("frame-log", "ha-micro-block\nha-confirmed false"),
            "ha-confirmed",
        ),
        (change("listen 127.0.0.1:4443\n", ""), "listen is missing"),
        (change("data-dir data\n", ""), "data-dir is missing"),
        (change("cert-dir certs\n", ""), "cert-dir is missing"),
        (change("127.0.0.1:4443", "127.0.0.1"), "no such value"),
        (change("127.0.0.1:4443", "::1:4443"), "no such value"),
        (change("127.0.0.1:4443", "127.0.0.1:65536"), "no such value"),
        (change("max-series 64", "max-series 0"), "limits"),
        (
            change("max-series 64", "max-series 4294967296"),
            "no such value",
        ),
        (change("max-series 64", "max-series 064"), "no such value"),
        (change("max-series 64", "max-series -1"), "no such value"),
        (add("listen 127.0.0.1:1"), "twice"),
        (add("colour blue"), "isn't known"),
        (add("hot-ms 900000\nflush-ms 900000"), "flush-ms"),
        (add("hot-ms 900000\nflush-ms 900001"), "flush-ms"),
        (add("flush-ms 0"), "flush-ms"),
        (add("hot-ms 5000\nraw-ms 5000"), "retention"),
        (add("raw-ms 9000000\nminute-ms 9000000"), "retention"),
        (add("minute-ms 90000000\nhour-ms 80000000"), "retention"),
        (add("workers 0"), "limits"),
        (add("max-clock-step-ms 0"), "limits"),
        (add("max-clock-drift-ms 90000"), "limits"),
        (add("certificate ../key"), "no such value"),
        (add("auth .."), "no such value"),
        (add("tier3-endpoint https://x"), "object storage"),
        (add("tier3-bucket x"), "object storage"),
    ]
    .into_iter()
    .enumerate()
    {
        let got = got.unwrap_or_else(|| panic!("{at} is taken, not refused for {want}"));
        assert!(got.contains(want), "{got}: {want}");
    }
    assert_eq!(
        change("frame-log", "ha-micro-block\nha-confirmed true"),
        None
    );
    assert_eq!(change("127.0.0.1:4443", "[::1]:4443"), None);
    // The tables of the ring don't fit, which it only knows once it makes them.
    let tiny = SETTINGS.replace("ring-bytes 8388608", "ring-bytes 1000");
    let refused = Server::new(&tiny, AUTH, NOW, 0).err();
    assert!(
        refused.is_some_and(|said| said.contains("limits")),
        "{refused:?}"
    );
}

#[test]
fn a_file_of_credentials_is_read_whole_or_not_at_all() {
    const REVOKED: &str =
        "\"revoked\":[\"283bb9deef02e6843abfb538efa1eca70801bd8a701c3f98191e123496339247\"]";
    assert_eq!(core::auth_case(AUTH, "root"), Some(7));
    assert_eq!(core::auth_case(AUTH, "read"), Some(1));
    assert_eq!(core::auth_case(AUTH, "write"), Some(2));
    assert_eq!(core::auth_case(AUTH, "gone"), Some(0));
    assert_eq!(core::auth_case(AUTH, ""), Some(0));
    for (from, to) in [
        // A tenant without a scope would have all of them.
        (",\"scope\":\"a\"", ""),
        ("\"scope\":\"a\"", "\"scope\":\".self\""),
        ("\"scope\":\"a\"", "\"scope\":\".self/child\""),
        // A relay credential cannot be scoped to `.self` or a descendant either.
        (
            "\"role\":\"relay\",\"subscribe\":true",
            "\"role\":\"relay\",\"scope\":\".self\",\"subscribe\":true",
        ),
        (
            "\"role\":\"relay\",\"subscribe\":true",
            "\"role\":\"relay\",\"scope\":\".self/child\",\"subscribe\":true",
        ),
        ("\"role\":\"tenant\"", "\"role\":\"admin\""),
        ("\"push\":true", "\"push\":1"),
        ("\"push\":true", "\"pusch\":true"),
        ("\"role\":\"system\",", ""),
        ("4813494d", "4813494"),
        ("4813494d", "4813494x"),
        (
            "3316348dbadfb7b11c7c2ea235949419e23f9fa898ad2c198f999617912a9925",
            "4813494d137e1631bba301d5acab6e7bb7aa74ce1185d456565ef51d737677b2",
        ),
        ("\"revoked\"", "\"forgotten\""),
        // A list that isn't one would revoke nobody.
        (REVOKED, "\"revoked\":\"283bb9de\""),
        (REVOKED, "\"revoked\":null"),
        (REVOKED, "\"revoked\":false"),
        (REVOKED, "\"revoked\":0"),
        (REVOKED, "\"revoked\":{}"),
        ("]}", "]"),
        ("]}", "]}}"),
    ] {
        assert!(AUTH.contains(from));
        assert_eq!(
            core::auth_case(&AUTH.replace(from, to), "root"),
            None,
            "{from} {to}"
        );
    }
    assert_eq!(
        core::auth_case(&AUTH.replace(REVOKED, "\"revoked\":[]"), "gone"),
        Some(3)
    );
    for nobody in ["[]", "{}", "null", "\"x\"", "1"] {
        let file = format!("{{\"credentials\":{nobody}}}");
        assert_eq!(core::auth_case(&file, "root"), None, "{file}");
    }
    assert_eq!(core::auth_case("{}", "root"), None);
}

/// Requests that two readers could take for different ones are none.
#[test]
fn a_request_has_one_meaning() {
    let good = "POST /v1/query HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t\r\nContent-Length: 2\r\n\r\nab";
    let case = |text: &str| core::http_case(text.as_bytes()).unwrap();
    let len = good.len();
    let taken = format!("POST \"/v1/query\" \"t\" 2 true {len}");
    assert_eq!(case(good), taken);
    // The next one waits, whatever it is.
    assert_eq!(case(&format!("{good}GET")), taken);
    for end in 0..len {
        assert_eq!(case(&good[..end]), "more", "{end}");
    }
    for (from, to, want) in [
        (
            "Content-Length: 2",
            "Content-Length: 2\r\nContent-Length: 2",
            "400",
        ),
        ("Content-Length: 2", "Content-Length: +2", "400"),
        ("Content-Length: 2", "Content-Length: 2, 2", "400"),
        ("Content-Length: 2", "Content-Length : 2", "400"),
        ("Content-Length: 2", "X: y", "411"),
        ("Content-Length: 2", "Content-Length: 999999999", "413"),
        (
            "Content-Length: 2",
            "Content-Length: 99999999999999999999",
            "400",
        ),
        (
            "Content-Length: 2",
            "Content-Length: 2\r\nTransfer-Encoding: chunked",
            "501",
        ),
        (
            "Content-Length: 2",
            "Content-Length: 2\r\n folded: 1",
            "400",
        ),
        ("Content-Length: 2", "Content-Length: 2\r\nX: \x00", "400"),
        ("Content-Length: 2", "Content-Length: 2\nX: y", "400"),
        (
            "Content-Length: 2",
            "Content-Length: 2\r\nContent-Encoding: gzip",
            "415",
        ),
        (
            "Content-Length: 2",
            "Content-Length: 2\r\nExpect: 100-continue",
            "417",
        ),
        ("Content-Length: 2", "Content-Length: 2\r\nHost: y", "400"),
        (
            "Content-Length: 2",
            "Content-Length: 2\r\nAuthorization: Bearer u",
            "400",
        ),
        ("Host: x\r\n", "", "400"),
        ("Bearer t", "Basic t", "401"),
        ("Bearer t", "Bearer", "401"),
        ("HTTP/1.1", "HTTP/1.0", "505"),
        ("HTTP/1.1", "HTTP/1.1 x", "400"),
        ("POST", "PUT", "405"),
        ("POST", "post", "405"),
        ("/v1/query", "http://x/v1/query", "400"),
    ] {
        assert!(good.contains(from));
        assert_eq!(case(&good.replace(from, to)), want, "{to}");
    }
    let closes = good.replace("Host: x", "Host: x\r\nConnection: te, Close");
    assert!(case(&closes).contains(" 2 false "));
    // Neither a head nor a count of headers without an end is kept.
    assert_eq!(case(&"a".repeat(16 << 10)), "431");
    assert_eq!(
        case(&format!("GET / HTTP/1.1\r\n{}\r\n", "a: b\r\n".repeat(65))),
        "431"
    );

    let ingest = "POST /v1/ingest HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer t\r\nContent-Type: application/x-moq-metrics-v4\r\nContent-Encoding: zstd\r\nX-Moq-Emitter-Id: worker-a\r\nContent-Length: 2\r\n\r\nab";
    assert_eq!(
        core::http_case(ingest.as_bytes()).unwrap(),
        format!("POST \"/v1/ingest\" \"t\" 2 true {}", ingest.len())
    );
    assert_eq!(
        core::http_case(
            ingest
                .replace("Content-Encoding: zstd", "Content-Encoding: gzip")
                .as_bytes()
        )
        .unwrap(),
        "415"
    );
}

#[test]
fn native_ingest_is_authenticated_and_durable_deduped() {
    let mut server = server(SETTINGS);
    let mut frame = Frame::new(1);
    frame.delta(NOW, "a", "hits", "", 1);
    let encoded = frame.encode();
    let response = server
        .respond(&ingest_request("root", &encoded, Some("worker-a")))
        .unwrap()
        .unwrap();
    let (status, body) = read(&response);
    assert_eq!(status, 200, "{body}");
    assert_eq!(Json::parse(&body).get("accepted_samples").number(), 1.0);
    let retry = server
        .respond(&ingest_request("root", &encoded, Some("worker-a")))
        .unwrap()
        .unwrap();
    let (status, body) = read(&retry);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"duplicate\":true"), "{body}");
    // A batch outside the live window is staged into history. Its accepted items
    // must not be reported as live-ring drops.
    let mut historical = Frame::new(2);
    historical.delta(NOW - 901_000, "a", "old_hits", "", 1);
    historical
        .0
        .push_event(
            wire::Event::new(1, NOW - 901_000, "a", "old_deploy", wire::Labels::empty()).unwrap(),
        )
        .unwrap();
    let historical_response = server
        .respond(&ingest_request(
            "root",
            &historical.encode(),
            Some("worker-a"),
        ))
        .unwrap()
        .unwrap();
    let (status, body) = read(&historical_response);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        Json::parse(&body).get("accepted_samples").number(),
        1.0,
        "{body}"
    );
    assert_eq!(
        Json::parse(&body).get("accepted_events").number(),
        1.0,
        "{body}"
    );
    assert_eq!(
        Json::parse(&body).get("dropped_samples").number(),
        0.0,
        "{body}"
    );
    assert_eq!(
        Json::parse(&body).get("dropped_events").number(),
        0.0,
        "{body}"
    );
    let missing = server
        .respond(&ingest_request("root", &encoded, None))
        .unwrap()
        .unwrap();
    assert_eq!(read(&missing).0, 400);
    let denied = server
        .respond(&ingest_request("read", &encoded, Some("worker-a")))
        .unwrap()
        .unwrap();
    assert_eq!(read(&denied).0, 403);
}

fn mixed_native_request() -> Vec<u8> {
    let mut frame = Frame::new(2);
    frame.delta(NOW - 901_000, "a", "hits", "", 3);
    frame.delta(NOW, "a", "hits", "", 5);
    frame.delta(NOW + 60_001, "a", "hits", "", 11);
    for (seq, at) in [(1, NOW - 901_000), (2, NOW)] {
        frame
            .0
            .push_event(wire::Event::new(seq, at, "a", "deploy", wire::Labels::empty()).unwrap())
            .unwrap();
    }
    ingest_request("root", &frame.encode(), Some("mixed"))
}

#[test]
fn ingest_allocation_refusal_can_only_commit_once_or_halt() {
    let bytes = mixed_native_request();
    let mut clean = server(SETTINGS);
    let before = alloc::allocations();
    let accepted = clean.respond(&bytes).unwrap().unwrap();
    let count = alloc::allocations() - before;
    let (status, body) = read(&accepted);
    assert_eq!(status, 200, "{body}");
    let result = Json::parse(&body);
    assert_eq!(result.get("accepted_samples").number(), 2.0);
    assert_eq!(result.get("accepted_events").number(), 2.0);
    assert_eq!(result.get("drops").get("future").number(), 1.0);
    let duplicate = clean.respond(&bytes).unwrap().unwrap();
    assert!(read(&duplicate).1.contains("\"duplicate\":true"));

    sweep_ingest(bytes, count, accepted, duplicate, None);
}

// io.prometheus.write.v2.Request with one unscoped counter, encoded
// as a single literal. Exercise both the parser and durable append.
fn remote_request(partial: bool) -> Vec<u8> {
    remote_at(NOW, partial)
}

fn remote_at(time: u64, partial: bool) -> Vec<u8> {
    let mut series = b"\x0a\x02\x01\x02\x12\x10\x09".to_vec();
    series.extend(7f64.to_le_bytes());
    series.push(16);
    series.extend(fuzz::varint(time));
    if partial {
        // A negative sample with the default timestamp, in the same series.
        series.extend([18, 9, 9]);
        series.extend((-1f64).to_le_bytes());
    }
    series.extend([42, 2, 8, 1]);
    remote_literal(series)
}

fn histogram_request() -> Vec<u8> {
    // An empty native histogram followed by a native stale marker.
    let mut series = vec![10, 2, 1, 2, 26, 7, 120];
    series.extend(fuzz::varint(NOW));
    series.extend([26, 16, 25]);
    series.extend(0x7ff0_0000_0000_0002u64.to_le_bytes());
    series.push(120);
    series.extend(fuzz::varint(NOW + 1));
    series.extend([42, 2, 8, 3]);
    remote_literal(series)
}

fn remote_literal(series: Vec<u8>) -> Vec<u8> {
    let mut data = b"\x22\x00\x22\x08__name__\x22\x04hits\x2a".to_vec();
    data.push(series.len() as u8);
    data.extend(series);
    assert!(data.len() <= 60);
    let mut bytes = format!(
        "POST /api/v1/write HTTP/1.1\r\nhost: x\r\nauthorization: Bearer write\r\n\
         content-encoding: snappy\r\nx-prometheus-remote-write-version: 2.0.0\r\n\
         content-type: application/x-protobuf;proto=io.prometheus.write.v2.Request\r\n\
         content-length: {}\r\n\r\n",
        data.len() + 2
    )
    .into_bytes();
    bytes.extend([data.len() as u8, (data.len() as u8 - 1) << 2]);
    bytes.extend(data);
    bytes
}

#[test]
fn remote_losses_keep_collector_time_through_rollup() {
    let mut server = server(&format!("{SETTINGS}\nraw-ms 7200000"));
    // The omitted counter has timestamp zero, outside raw retention.
    let send = remote_request(true);
    for _ in 0..2 {
        assert_eq!(read(&server.respond(&send).unwrap().unwrap()).0, 400);
    }
    let verify = |server: &mut Server| {
        let end = NOW.div_ceil(MINUTE) * MINUTE;
        let query = "metrics('a', 'hits') | increase(1m) | sum | every 1m | stale 1m";
        for (time, marked) in [(end - MINUTE, false), (end, true), (end + MINUTE, false)] {
            let result = ask(server, query, time, Some(time + 1));
            let flags = result.get("quality").get("flags").items();
            assert_eq!(flags.len(), usize::from(marked), "{result:?}");
            if marked {
                assert_eq!(flags[0].str(), "type_mismatch_skipped");
            }
        }
    };
    verify(&mut server);
    let mut now = NOW;
    wait(&mut server, &mut now, NOW + 4 * HOUR);
    let mut later = Frame::new(1);
    later.delta(now, "a", "other", "", 1);
    server.push(1, "", &later.encode()).unwrap();
    server.flush().unwrap();
    assert!(server.compact("a").unwrap() > 0);
    verify(&mut server);
}

#[test]
fn remote_losses_compact_by_retained_bucket() {
    let settings = format!("{SETTINGS}\nraw-ms 7200000\nminute-ms 21600000\nhour-ms 43200000");
    let first = NOW.div_ceil(HOUR) * HOUR;
    // The clean stream has identical samples. Subtract its block count to
    // measure just the loss footers, independent of sample merge geometry.
    let run = |partial| {
        let mut server = server(&settings);
        let mut now = NOW;
        for minute in [1, 3, 5, 7, 9, 11] {
            for second in [0, 15, 30, 45] {
                let t = first + minute * MINUTE + second * SECOND;
                wait(&mut server, &mut now, t);
                let send = remote_at(t, partial);
                let reply = server.respond(&send).unwrap().unwrap();
                assert_eq!(read(&reply).0, if partial { 400 } else { 204 });
                assert_eq!(server.respond(&send).unwrap().unwrap(), reply);
                server.flush().unwrap();
            }
        }
        let mut counts = Vec::new();
        for (hours, every, width, buckets) in [
            (1, "1s", SECOND, vec![(60, true), (61, false), (75, true)]),
            (4, "1m", MINUTE, vec![(1, true), (2, false), (3, true)]),
            (9, "1h", HOUR, vec![(0, true), (1, false)]),
            (14, "1h", HOUR, vec![]),
        ] {
            wait(&mut server, &mut now, first + hours * HOUR);
            let mut later = Frame::new(hours);
            later.delta(now, "a", "other", "", 1);
            server.push(1, "", &later.encode()).unwrap();
            server.flush().unwrap();
            server.compact("a").unwrap();
            counts.push(server.block_count());
            let query = format!(
                "metrics('a', 'hits') | increase({every}) | sum | every {every} | stale {every}"
            );
            for (bucket, marked) in buckets {
                let end = first + (bucket + 1) * width;
                let result = ask(&mut server, &query, end, Some(end + 1));
                let flags = result.get("quality").get("flags").items();
                assert_eq!(flags.len(), usize::from(partial && marked), "{result:?}");
                if partial && marked {
                    assert_eq!(flags[0].str(), "type_mismatch_skipped");
                }
            }
        }
        counts
    };
    let clean = run(false);
    let lossy = run(true);
    for ((all, samples), marks) in lossy.iter().zip(clean).zip([24, 6, 1, 0]) {
        assert_eq!(*all, samples + marks, "{lossy:?}");
    }
}

#[test]
fn remote_allocation_refusal_can_only_commit_once_or_halt() {
    for (bytes, status, samples) in [
        (remote_request(false), 204, 1),
        (remote_request(true), 400, 1),
        (histogram_request(), 204, 2),
    ] {
        let mut clean = server(SETTINGS);
        let before = alloc::allocations();
        let accepted = clean.respond(&bytes).unwrap().unwrap();
        let count = alloc::allocations() - before;
        assert_eq!(read(&accepted).0, status, "{:?}", read(&accepted));
        if status == 400 {
            assert!(read(&accepted).1.contains("\"negative_counter\":1"));
        }
        let duplicate = clean.respond(&bytes).unwrap().unwrap();
        assert_eq!(accepted, duplicate);
        sweep_ingest(bytes, count, accepted, duplicate, Some(samples));
    }
}

fn assert_remote_commit(server: &mut Server, samples: u32) {
    let (status, body) = send(server, "GET", "/health", "root", "");
    assert_eq!(status, 200);
    let health = Json::parse(&body);
    assert_eq!(health.get("samples").number(), f64::from(samples), "{body}");
    for key in ["series", "unflushed_records"] {
        assert_eq!(health.get(key).number(), 1.0, "{key}: {body}");
    }
}

fn sweep_ingest(
    bytes: Vec<u8>,
    count: u64,
    accepted: Vec<u8>,
    duplicate: Vec<u8>,
    remote: Option<u32>,
) {
    for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
        for after in 0..count {
            let _step = alloc::Step::new("ingest", "refused allocation", after);
            alloc::leaks_nothing(|| {
                let mut server = server(SETTINGS);
                let (reply, refused) = alloc::refuse(after, refusal, || server.respond(&bytes));
                assert!(refused > 0);
                if let Ok(answer) = reply {
                    let answer = answer.unwrap();
                    let (status, body) = read(&answer);
                    if matches!(status, 204 | 400) {
                        // The store may fail to memoize the series digest after
                        // computing it. Success still requires a full durable write.
                        assert_eq!(answer, accepted);
                        assert_remote_commit(&mut server, remote.unwrap());
                    } else {
                        assert!([401, 503].contains(&status), "{status} {body}");
                    }
                }
                // Refusal before the log write leaves the request fresh. Failure
                // publishing the record halts. Losing just the ACK leaves a duplicate.
                let retry = server.respond(&bytes).unwrap().unwrap();
                if read(&retry).0 == 503 {
                    assert!(read(&retry).1.contains("store_unavailable"));
                    assert_eq!(
                        server.push(1, "", &Frame::new(1).encode()),
                        Err(Refusal::Halted)
                    );
                } else {
                    assert!(
                        retry == accepted || retry == duplicate,
                        "{:?}",
                        read(&retry)
                    );
                    assert_eq!(server.respond(&bytes).unwrap().unwrap(), duplicate);
                    if let Some(samples) = remote {
                        assert_remote_commit(&mut server, samples);
                    }
                }
            });
        }
    }
}

#[test]
fn native_ingest_reports_future_drops() {
    let mut server = server(SETTINGS);
    let mut frame = Frame::new(1);
    frame.delta(NOW + 60_001, "a", "future_hits", "", 1);
    let response = server
        .respond(&ingest_request(
            "root",
            &frame.encode(),
            Some("future-worker"),
        ))
        .unwrap()
        .unwrap();
    let (status, body) = read(&response);
    assert_eq!(status, 200, "{body}");
    let json = Json::parse(&body);
    assert_eq!(json.get("accepted_samples").number(), 0.0, "{body}");
    assert_eq!(json.get("dropped_samples").number(), 1.0, "{body}");
    assert_eq!(json.get("drops").get("future").number(), 1.0, "{body}");
}

/// Whoever reads a connection stops at the most bytes of a request, so no request may need more to be told.
#[test]
fn no_request_needs_more_than_its_bound() {
    const HEAD: usize = 16 << 10;
    const BODY: usize = 128 << 10;
    let bytes = |head: usize, body: usize| {
        let start = format!("POST / HTTP/1.1\r\nhost: x\r\ncontent-length: {BODY}\r\nx: ");
        let filler = "y".repeat(head - start.len() - 4);
        format!("{start}{filler}\r\n\r\n{}", "b".repeat(body)).into_bytes()
    };
    let case = |bytes: &[u8]| core::http_case(bytes).unwrap();
    let whole = bytes(HEAD, BODY);
    assert_eq!(whole.len(), HEAD + BODY);
    assert_eq!(
        case(&whole),
        format!("POST \"/\" nobody {BODY} true {}", whole.len())
    );
    assert_eq!(case(&whole[..whole.len() - 1]), "more");
    assert_eq!(case(&whole[..HEAD - 1]), "more");
    for over in 1..5 {
        assert_eq!(case(&bytes(HEAD + over, BODY)), "431", "{over}");
        assert_eq!(case(&bytes(HEAD + over, 0)), "431", "{over}");
    }
}

/// Peers leave descriptors for all else, however few there are.
#[test]
fn connections_leave_room_for_files() {
    use core::sessions_each;
    const MAX_SESSIONS: u64 = 4096;
    for workers in 1..=64 {
        for descriptors in (0..9000).chain([1 << 20, u64::MAX]) {
            let all =
                sessions_each(descriptors, workers).map_or(0, |each| each as u64) * workers as u64;
            assert!(all <= MAX_SESSIONS);
            assert!(all == 0 || all + 32 + 8 * workers as u64 <= descriptors);
        }
        let most = (MAX_SESSIONS / workers as u64) as usize;
        assert_eq!(sessions_each(u64::MAX, workers), Some(most));
    }
    assert_eq!(sessions_each(1024, 2), Some(488));
    assert_eq!(sessions_each(48, 2), None);
    assert_eq!(sessions_each(50, 2), Some(1));
}

/// Refuses each allocation of an answer in turn. What is left behind answers the same question.
#[test]
fn an_answer_without_memory_is_none_and_holds_nothing() {
    let start = || {
        let mut server = server(SETTINGS);
        let mut frame = Frame::new(1);
        frame.delta(NOW, "a", "hits", "eu", 5);
        server.push(1, "", &frame.encode()).unwrap();
        server.flush().unwrap();
        let mut frame = Frame::new(2);
        frame.delta(NOW + 1, "a", "hits", "us", 6);
        frame.put(
            NOW + 1,
            "a",
            "load",
            "eu",
            wire::SeriesKind::GaugeFloat,
            None,
            wire::SampleValue::Gauge(wire::GaugeValue::Float(wire::Finite::new(1.5).unwrap())),
        );
        let mut hist = wire::ExpHistogram::new(
            wire::Scale::new(3).unwrap(),
            wire::BucketLimit::new(160).unwrap(),
        );
        hist.observe(wire::Finite::new(5.0).unwrap(), 1).unwrap();
        frame.put(
            NOW + 1,
            "a",
            "lat",
            "eu",
            wire::SeriesKind::DeltaHistogram { window_ms: SECOND },
            None,
            wire::SampleValue::Histogram(hist),
        );
        let ev = wire::Event::new(1, NOW + 1, "a", "deploy", wire::Labels::empty()).unwrap();
        frame.0.push_event(ev).unwrap();
        server.push(1, "", &frame.encode()).unwrap();
        server
    };
    for query in [
        "metrics('a', 'hits') | increase(1s) | sum by (region) | every 100ms",
        "metrics('a', 'hits') | rate(5m) | sum | every 100ms",
        "metrics('a', 'load') | raw | max by (region) | every 100ms",
        "metrics('a', 'hits') | increase(1s) | sum by (region) | topk(1, value) | every 100ms",
        "metrics('a', 'hits') | increase(1s) | count_distinct(region) | every 100ms",
        "metrics('a', 'lat') | increase(1s) | histogram_quantile(0.95) by (region) | every 100ms",
        "events('a/**') | count | every 100ms",
    ] {
        let bytes = request(
            "POST",
            "/v1/query",
            "root",
            &asked(query, NOW, Some(NOW + 200)),
        );
        let clean = start().respond(&bytes).unwrap().unwrap();
        assert_eq!(read(&clean).0, 200);
        let mut server = start();
        let before = alloc::allocations();
        server.respond(&bytes).unwrap();
        let count = alloc::allocations() - before;
        assert!(count > 100);
        for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
            for after in 0..count {
                let _step = alloc::Step::new("respond", "refused allocation", after);
                alloc::leaks_nothing(|| {
                    let mut server = start();
                    let (result, refused) =
                        alloc::refuse(after, refusal, || server.respond(&bytes));
                    assert!(refused > 0);
                    if let Ok(answer) = result {
                        let (status, body) = read(&answer.unwrap());
                        // Without memory nobody is known, which refuses.
                        assert!([401, 503].contains(&status), "{status} {body}");
                    }
                    assert_eq!(server.reader_count(), 0);
                    assert!(server.respond(&bytes).unwrap().unwrap() == clean);
                });
            }
        }
    }
}

// Up to three slots per match[] when the vector grows (24 bytes a slot for
// at least nine input bytes), plus a decoded byte buffer and the owned strings.
// Four initial slots, the credential hash and the bounded HTTP error fit in 2 KiB.
const FORM_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 3 * 24 / 9 + 4,
    fixed: 2048,
};

// The parser outputs are the only owned values. These allowances leave room for the largest Vec growth step and the
// fixed header state, while keeping a declared length from reserving an arbitrary body or list.
const HTTP_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 24,
    fixed: 4096,
};
const CONFIG_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 80,
    fixed: 4096,
};
const AUTH_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 112,
    fixed: 8192,
};
const JSON_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 104,
    fixed: 4096,
};
const TEXT_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 18,
    fixed: 4096,
};
const RESPOND_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: 112,
    fixed: 32 * 1024,
};

#[test]
fn prometheus_forms_are_bounded_and_fail_whole() {
    let mut server = server(SETTINGS);
    let mut check = |path: &str, form: &str| {
        let bytes = request("POST", path, "read", form);
        let answer = FORM_HEAP.check(bytes.len(), || server.respond(&bytes).unwrap().unwrap());
        read(&answer).0
    };
    let range = "/api/v1/query_range?query=rate%28hits%5B1m%5D%29";
    let form = "start=1.007&end=2&step=0.1";
    // The simulator stops at native evaluation. Errors come earlier.
    assert_eq!(check(range, form), 501);
    for step in [
        "1m30s",
        "1h30m",
        "1y",
        "1y1w1d1h1m1s1ms",
        "14.9999",
        "1.0001",
    ] {
        let form = format!("start=1&end=2&step={step}&stats=all&timeout=30s&lookback_delta=1m30s");
        assert_eq!(check(range, &form), 501, "{form}");
    }
    assert_eq!(
        check("/api/v1/metadata", "metric=up&limit_per_metric=1"),
        501
    );
    for bad in [
        "query=b",
        "start=2",
        "limit=-1",
        "stats=all&stats=all",
        "timeout=0",
        "timeout=1s&timeout=2s",
        "lookback_delta=8d",
        "lookback_delta=1m&lookback_delta=1h",
        "limit=1&limit=1",
        "x=%",
        "time=1",
    ] {
        assert_eq!(check(range, &format!("{form}&{bad}")), 400, "{bad}");
    }
    for bad in [
        "start=0&end=1",
        "start=2&end=1&step=1s",
        "start=0&end=1&step=0",
        "start=1&end=2&step=0.0004",
        "start=1&end=2&step=1s1m",
        "start=1&end=2&step=1m1m",
        "start=1&end=2&step=1ms2s",
        "start=2025-02-29T00:00:00Z&end=2&step=1",
        "start=2024-02-29T00:00:00%2B24:00&end=2&step=1",
        "start=2024-02-29T00:00:00.Z&end=2&step=1",
        "start=0&end=1&step=18446744073709551615m",
    ] {
        assert_eq!(check(range, bad), 400, "{bad}");
    }
    let path = "/api/v1/label/reg%69on/values";
    for time in [
        "1700000000.1234567",
        "2024-02-29T00:00:00.123456789Z",
        "1970-01-01T01:00:00%2B01:00",
        "1969-12-31T23:00:00-01:00",
    ] {
        assert_eq!(
            check("/api/v1/query", &format!("query=up&time={time}")),
            501
        );
    }
    for n in 0..=33 {
        assert_eq!(
            check(path, &"match[]=a&".repeat(n)),
            if n <= 32 { 501 } else { 422 }
        );
    }
    for bad in ["%", "%1", "%zz", "%ff", "%c0%80"] {
        assert_eq!(check(path, &format!("match[]={bad}")), 400);
    }
    cases("prometheus forms", 500, |rng| {
        let changed = mutate_text(
            rng,
            "match%5B%5D=hits%7Bjob%3D%7E%22e.%2A%22%7D&start=2.010&limit=2",
        );
        assert!(matches!(check(path, &changed), 400 | 422 | 501));
    });

    for (path, form) in [(range, form), (path, "match[]=a&match%5b%5d=b&limit=1")] {
        let bytes = request("POST", path, "read", form);
        let before = alloc::allocations();
        let clean = server.respond(&bytes).unwrap().unwrap();
        let count = alloc::allocations() - before;
        assert_eq!(read(&clean).0, 501);
        for refusal in [alloc::Refusal::Once, alloc::Refusal::Onward] {
            for after in 0..count {
                let _step = alloc::Step::new("prometheus", "refused allocation", after);
                alloc::leaks_nothing(|| {
                    let (result, refused) =
                        alloc::refuse(after, refusal, || server.respond(&bytes));
                    assert_ne!(refused, 0);
                    if let Ok(Some(response)) = result {
                        assert!(matches!(read(&response).0, 401 | 503));
                    }
                    assert_eq!(server.respond(&bytes).unwrap().unwrap(), clean);
                });
            }
        }
    }
}

fn dense_json() -> String {
    let mut text = String::from("[");
    for at in 0..8192 {
        if at != 0 {
            text.push(',');
        }
        text.push('0');
    }
    text.push(']');
    text
}

fn dense_auth() -> String {
    let mut text = String::from("{\"credentials\":[");
    for at in 0..512 {
        if at != 0 {
            text.push(',');
        }
        let token = if at == 0 {
            String::from("4813494d137e1631bba301d5acab6e7bb7aa74ce1185d456565ef51d737677b2")
        } else {
            // Keep each credential distinct while retaining one real `root` token for the auth probe.
            format!("{at:064x}")
        };
        text.push_str(&format!(
            "{{\"name\":\"operator-{at}\",\"token_sha256\":\"{token}\",\"role\":\"system\",\"subscribe\":true,\"push\":true}}"
        ));
    }
    text.push_str("]}");
    text
}

#[test]
fn hostile_parsers_are_bounded_on_dense_inputs() {
    let head = 16 << 10;
    let body = 128 << 10;
    let start = format!("POST / HTTP/1.1\r\nhost: x\r\ncontent-length: {body}\r\nx: ");
    let request_bytes = format!(
        "{start}{}\r\n\r\n{}",
        "y".repeat(head - start.len() - 4),
        "b".repeat(body)
    )
    .into_bytes();
    assert_eq!(request_bytes.len(), head + body);
    assert_eq!(
        HTTP_HEAP.check(request_bytes.len(), || core::http_case(&request_bytes)),
        Some(format!(
            "POST \"/\" nobody {body} true {}",
            request_bytes.len()
        ))
    );

    for (path, token) in [
        (format!("/{}", "<".repeat(12_000)), String::new()),
        (String::from("/"), "<".repeat(1_000)),
    ] {
        let bytes = request("GET", &path, &token, "");
        let escaped_path = path.replace('<', "\\u003c");
        let escaped_token = if token.is_empty() {
            String::from("nobody")
        } else {
            format!("\"{}\"", token.replace('<', "\\u003c"))
        };
        assert_eq!(
            HTTP_HEAP.check(bytes.len(), || core::http_case(&bytes)),
            Some(format!(
                "GET \"{escaped_path}\" {escaped_token} 0 true {}",
                bytes.len()
            ))
        );
    }

    let settings = SETTINGS.to_owned();
    assert!(
        CONFIG_HEAP
            .check(settings.len(), || core::config_case(&settings))
            .is_none()
    );
    let dense_settings = "a\n".repeat(1025);
    assert!(
        CONFIG_HEAP
            .check(dense_settings.len(), || core::config_case(&dense_settings))
            .is_some()
    );

    let auth = AUTH.to_owned();
    assert_eq!(
        AUTH_HEAP.check(auth.len(), || core::auth_case(&auth, "root")),
        Some(7)
    );
    let dense_auth = dense_auth();
    assert_eq!(
        AUTH_HEAP.check(dense_auth.len(), || core::auth_case(&dense_auth, "root")),
        Some(7)
    );

    let json = dense_json();
    assert_eq!(
        JSON_HEAP.check(json.len(), || core::json_case(&json)),
        Some(8193)
    );

    // Every input byte expands to six output bytes, and this output length crosses a Vec doubling boundary.
    let text = "<".repeat(21_846);
    assert_eq!(
        TEXT_HEAP.check(text.len(), || core::text_case(&text)),
        Some(format!("\"{}\"", "\\u003c".repeat(text.len())))
    );

    let mut responding = server(SETTINGS);
    let body = dense_json();
    let bytes = request("POST", "/v1/query", "read", &body);
    let answer = RESPOND_HEAP
        .check(bytes.len(), || responding.respond(&bytes))
        .unwrap()
        .unwrap();
    assert_eq!(read(&answer).0, 400);
}

/// Every float comes back from its text, which has no digit too many.
#[test]
fn floats_are_short_and_come_back() {
    cases("floats", 20_000, |rng| {
        let value = match rng.below(3) {
            0 => f64::from_bits(rng.next()),
            1 => rng.wide() as f64,
            _ => rng.below(1_000_000) as f64 / 1000.0,
        };
        let text = core::float_case(value.to_bits());
        if !value.is_finite() {
            assert_eq!(text, None);
            return;
        }
        let text = text.unwrap();
        let back: f64 = text.parse().unwrap();
        assert!(back == value, "{value:e} {text}");
        let digits = |text: &str| {
            let text = text.split(['e', 'E']).next().unwrap();
            let digits: String = text.chars().filter(char::is_ascii_digit).collect();
            digits.trim_matches('0').len()
        };
        if value.abs() < 1e15 {
            assert_eq!(
                digits(&text),
                digits(&format!("{value:e}")),
                "{value:e} {text}"
            );
        }
    });
}

/// Hostile bytes of every kind, which wasm32 has to take the same way.
#[test]
fn hostile_input_is_the_same_everywhere() {
    let mut parity = Parity::new();
    snappy::parity(&mut parity);
    admission::parity(&mut parity);
    let show = |value: Option<String>| value.unwrap_or("nothing".to_owned());
    let asked = asked(
        "metrics('a', 'hits') | increase(1s) | sum",
        NOW,
        Some(NOW + 1),
    );
    let requests = [
        mixed_native_request(),
        mixed_native_request(),
        remote_request(false),
        remote_request(false),
        remote_request(true),
        remote_request(true),
        histogram_request(),
        histogram_request(),
        request("GET", "/health", "root", ""),
        request("POST", "/v1/query", "root", &asked),
        request("POST", "/v1/query", "read", &asked),
        request("POST", "/api/v1/write", "write", "x"),
        request(
            "GET",
            "/api/v1/label/region/values?match%5B%5D=hits",
            "read",
            "",
        ),
        request(
            "POST",
            "/api/v1/query_range",
            "read",
            "query=hits&start=1&end=2&step=0.050",
        ),
    ];
    let bytes_of = |numbers: &[u64]| -> Vec<u8> {
        numbers
            .iter()
            .flat_map(|number| number.to_le_bytes())
            .collect()
    };
    let mut served = server(SETTINGS);
    let mut frame = Frame::new(1);
    frame.delta(NOW, "a", "hits", "", 5);
    let frame = frame.encode();
    served.push(1, "", &frame).unwrap();
    // One conversation, whose parts have their lengths before them.
    let mut said = vec![];
    let mut answers = vec![];
    let mut tell = |bytes: &[u8]| {
        said.extend((bytes.len() as u32).to_le_bytes());
        said.extend(bytes);
    };
    tell(&frame);
    let mut respond = |bytes: &[u8]| {
        answers.push(
            match RESPOND_HEAP.check(bytes.len(), || served.respond(bytes)) {
                Ok(Some(answer)) => sized(String::from_utf8(answer).unwrap()),
                Ok(None) => "more".to_owned(),
                Err(_) => "error".to_owned(),
            },
        );
        assert_eq!(served.reader_count(), 0);
        tell(bytes);
    };
    requests.iter().for_each(|bytes| respond(bytes));
    let mut rng = Rng::new(1);
    for _ in 0..fuzz::iterations(300) {
        let golden = rng.pick(&requests).clone();
        let bytes = mutate(&mut rng, &golden);
        let http = HTTP_HEAP.check(bytes.len(), || core::http_case(&bytes));
        parity.add("request", &bytes, &show(http));
        respond(&bytes);

        let text = mutate_text(&mut rng, SETTINGS);
        let said = CONFIG_HEAP
            .check(text.len(), || core::config_case(&text))
            .map(str::to_owned);
        parity.add("settings", text.as_bytes(), &show(said));

        let text = mutate_text(&mut rng, AUTH);
        let may = AUTH_HEAP
            .check(text.len(), || core::auth_case(&text, "root"))
            .map(|may| may.to_string());
        parity.add("credentials", text.as_bytes(), &show(may));
        let count = JSON_HEAP
            .check(text.len(), || core::json_case(&text))
            .map(|count| count.to_string());
        parity.add("json", text.as_bytes(), &show(count));
        let rendered = TEXT_HEAP.check(text.len(), || core::text_case(&text));
        parity.add("text", text.as_bytes(), &show(rendered));

        let bits = rng.next();
        parity.add("float", &bytes_of(&[bits]), &show(core::float_case(bits)));
        let clock = [
            rng.below(200_000),
            rng.below(200_000),
            rng.below(200_000),
            rng.below(200_000),
        ];
        let verdict = core::clock_case(clock[0], clock[1], clock[2], clock[3]);
        parity.add("clock", &bytes_of(&clock), &verdict.to_string());
    }
    parity.add("conversation", &said, &answers.join("\n"));
    parity.write();
}

/// An answer without how many bytes the ring has, which depends on the size of a pointer.
fn sized(answer: String) -> String {
    let Some((head, rest)) = answer.split_once("\"ring_bytes\":") else {
        return answer;
    };
    let rest = rest.trim_start_matches(|ch: char| ch.is_ascii_digit());
    let (before, length) = head.split_once("content-length: ").unwrap();
    let after = length.trim_start_matches(|ch: char| ch.is_ascii_digit());
    format!("{before}content-length: ?{after}\"ring_bytes\":?{rest}")
}

#[test]
fn a_halted_store_never_asks_the_writer_to_retry_a_clock_jump() {
    let mut server = server(SETTINGS);
    let mut first = Frame::new(1);
    first.delta(NOW, "a", "hits", "", 7);
    server.push(1, "", &first.encode()).unwrap();
    let mut next = Frame::new(2);
    next.delta(NOW, "a", "hits", "", 8);
    let (sealed, _) = alloc::refuse(0, alloc::Refusal::Onward, || server.flush());
    assert!(sealed.is_err());
    assert_eq!(server.push(1, "", &next.encode()), Err(Refusal::Halted));
}
