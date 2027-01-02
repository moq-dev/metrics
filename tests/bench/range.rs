//! Frozen /v1/query workload. Prepare and flush once, then time identical requests.
use metrics_server_core::{Gate, Server};
use metrics_wire as wire;
use std::time::Instant;

const NOW: u64 = 1_700_000_000_000;
const STEPS: u64 = 240;
const SERIES: u64 = 512;
const SETTINGS: &str = "listen 127.0.0.1:4443\ndata-dir data\ncert-dir certs\ndurability frame-log\nring-bytes 134217728\nmax-series 1024\nmax-series-per-scope 1024\nmax-children-per-prefix 16\nmax-points-per-series 2048\nmax-events-per-scope 1100\nmax-emitters 4";
const AUTH: &str = r#"{"credentials":[{"name":"operator","token_sha256":"4813494d137e1631bba301d5acab6e7bb7aa74ce1185d456565ef51d737677b2","role":"system","subscribe":true,"push":true}]}"#;

fn main() {
    // LONG_RANGE=1 measures a five-minute window with the default 30 s
    // staleness. Half the series go silent and return before the window ends.
    let long = std::env::var_os("LONG_RANGE").is_some();
    let mode = std::env::var("RANGE_MODE").unwrap_or_else(|_| "sum".to_owned());
    let events = mode == "events";
    let histograms = mode == "histogram";
    let gauges = mode == "gauge";
    let window = if long { "5m" } else { "15s" };
    let stale = if long { "" } else { " | stale 30s" };
    let mut server = Server::new(SETTINGS, AUTH, NOW, 0).unwrap();
    for tick in 0..STEPS {
        let ts = NOW + tick * 1000;
        assert_eq!(server.observe(ts, tick * 1000), Gate::Open);
        let mut frame = wire::Batch::new(wire::RunId::new(1).unwrap(), tick + 1);
        for i in 0..SERIES {
            if long && i % 2 == 0 && (60..120).contains(&tick) {
                continue;
            }
            if gauges && tick % 15 != 0 {
                continue;
            }
            if events {
                let event =
                    wire::Event::new(tick * SERIES + i, ts, "a", "deploy", wire::Labels::empty())
                        .unwrap();
                frame.push_event(event).unwrap();
            } else {
                let mut labels = wire::Labels::empty();
                labels.insert("region", &format!("region-{i:04}")).unwrap();
                let (kind, value) = if gauges {
                    (
                        wire::SeriesKind::GaugeFloat,
                        wire::SampleValue::Gauge(wire::GaugeValue::Float(
                            wire::Finite::new(((tick + i) % 31 + 1) as f64).unwrap(),
                        )),
                    )
                } else if histograms {
                    let mut histogram = wire::ExpHistogram::new(
                        wire::Scale::new(3).unwrap(),
                        wire::BucketLimit::new(160).unwrap(),
                    );
                    histogram
                        .observe(wire::Finite::new(((tick + i) % 31 + 1) as f64).unwrap(), 1)
                        .unwrap();
                    (
                        wire::SeriesKind::DeltaHistogram { window_ms: 1000 },
                        wire::SampleValue::Histogram(histogram),
                    )
                } else {
                    (
                        wire::SeriesKind::DeltaCounterInt { window_ms: 1000 },
                        wire::SampleValue::Counter(wire::CounterValue::Integer(
                            (tick + i) % 31 + 1,
                        )),
                    )
                };
                let sample =
                    wire::MetricSample::new_typed(ts, "a", "hits", labels, kind, None, value)
                        .unwrap();
                frame.push_sample(sample).unwrap();
            }
        }
        server.push(7, "", &frame.encode().unwrap()).unwrap();
    }
    server.flush().unwrap();
    let bys = if mode == "topk" {
        vec![" by (region)"]
    } else if events || mode == "distinct" {
        vec![""]
    } else {
        vec![" by (region)", ""]
    };
    for by in bys {
        let query = match mode.as_str() {
            "topk" => format!(
                "metrics('a/**', 'hits') | rate({window}) | sum{by} | topk(10, value) | every 1s{stale}"
            ),
            "distinct" => format!(
                "metrics('a/**', 'hits') | rate({window}) | count_distinct(region) | every 1s{stale}"
            ),
            "histogram" => format!(
                "metrics('a/**', 'hits') | increase({window}) | histogram_quantile(0.95){by} | every 1s{stale}"
            ),
            "gauge" => format!("metrics('a/**', 'hits') | raw | max{by} | every 1s | stale 30s"),
            "events" => "events('a/**') | count | every 1s".to_owned(),
            _ => format!("metrics('a/**', 'hits') | rate({window}) | sum{by} | every 1s{stale}"),
        };
        let body = format!(
            r#"{{"query":"{query}","start_ms":{NOW},"end_ms":{}}}"#,
            NOW + STEPS * 1000
        );
        let request = format!(
            "POST /v1/query HTTP/1.1\r\nhost: x\r\nauthorization: Bearer root\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        let run = |server: &mut Server| server.respond(request.as_bytes()).unwrap().unwrap();
        let expected = run(&mut server);
        let text = std::str::from_utf8(&expected).unwrap();
        assert!(
            text.starts_with("HTTP/1.1 200") && text.contains("\"exact\":true"),
            "{:.500}",
            text
        );
        for _ in 0..3 {
            let start = Instant::now();
            let response = run(&mut server);
            let elapsed = start.elapsed();
            assert!(response == expected);
            println!("{mode}{by} {} bytes {elapsed:?}", response.len());
        }
    }
}
