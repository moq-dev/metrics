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
            let mut labels = wire::Labels::empty();
            labels.insert("region", &format!("region-{i:04}")).unwrap();
            let sample = wire::MetricSample::new_typed(
                ts,
                "a",
                "hits",
                labels,
                wire::SeriesKind::DeltaCounterInt { window_ms: 1000 },
                None,
                wire::SampleValue::Counter(wire::CounterValue::Integer((tick + i) % 31 + 1)),
            )
            .unwrap();
            frame.push_sample(sample).unwrap();
        }
        server.push(7, "", &frame.encode().unwrap()).unwrap();
    }
    server.flush().unwrap();
    for by in [" by (region)", ""] {
        let query = format!("metrics('a/**', 'hits') | rate({window}) | sum{by} | every 1s{stale}");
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
        assert_eq!(
            text.matches("\"points\":[").count(),
            if by.is_empty() { 1 } else { SERIES as usize }
        );
        for _ in 0..3 {
            let start = Instant::now();
            let response = run(&mut server);
            let elapsed = start.elapsed();
            assert!(response == expected);
            println!("sum{by} {} bytes {elapsed:?}", response.len());
        }
    }
}
