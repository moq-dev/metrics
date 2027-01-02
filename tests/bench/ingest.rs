//! One wire batch of observations, grouped by host. Run the binary on each revision in turn.
use metrics_otlp as otlp;
use metrics_prom as prom;
use std::{fmt::Write, hint::black_box, time::Instant};

const POINTS: usize = 1024;
const HOSTS: usize = 64;
const TIME: u64 = 1_700_000_000_000;

fn varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn bytes(field: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![field << 3 | 2];
    varint(&mut out, data.len() as u64);
    out.extend(data);
    out
}

fn fixed(out: &mut Vec<u8>, field: u8, n: u64) {
    out.push(field << 3 | 1);
    out.extend(n.to_le_bytes());
}

fn prw2(hosts: usize) -> Vec<u8> {
    let mut out = vec![];
    for symbol in ["", "__name__", "requests_total", "job", "frontend", "host"] {
        out.extend(bytes(4, symbol.as_bytes()));
    }
    for host in 0..hosts {
        out.extend(bytes(4, format!("node-{host}").as_bytes()));
    }
    for host in 0..hosts {
        let mut refs = vec![1, 2, 3, 4, 5];
        varint(&mut refs, 6 + host as u64);
        let mut series = bytes(1, &refs);
        for i in 0..POINTS / hosts {
            let mut sample = vec![];
            fixed(&mut sample, 1, (i as f64).to_bits());
            sample.push(16);
            varint(&mut sample, TIME + i as u64);
            series.extend(bytes(2, &sample));
        }
        series.extend(bytes(5, &[8, 1]));
        out.extend(bytes(5, &series));
    }
    out
}

fn text(open: bool, hosts: usize) -> Vec<u8> {
    let mut out = String::from("# TYPE requests counter\n");
    for host in 0..hosts {
        for i in 0..POINTS / hosts {
            let ms = TIME + i as u64;
            let stamp = if open {
                format!("{}.{:03}", ms / 1000, ms % 1000)
            } else {
                ms.to_string()
            };
            writeln!(
                out,
                r#"requests_total{{job="frontend",host="node-{host}"}} {i} {stamp}"#
            )
            .unwrap();
        }
        if open {
            writeln!(
                out,
                r#"requests_created{{job="frontend",host="node-{host}"}} 1699999999"#
            )
            .unwrap();
        }
    }
    if open {
        out.push_str("# EOF\n");
    }
    out.into_bytes()
}

fn otlp() -> (Vec<u8>, Vec<u8>) {
    let mut points = vec![];
    let mut json = vec![];
    for host in 0..HOSTS {
        let mut attr = bytes(1, b"host");
        attr.extend(bytes(2, &bytes(1, format!("node-{host}").as_bytes())));
        for i in 0..POINTS / HOSTS {
            let mut point = vec![];
            let ns = (TIME + i as u64) * 1_000_000;
            fixed(&mut point, 3, ns);
            fixed(&mut point, 4, (i as f64).to_bits());
            point.extend(bytes(7, &attr));
            points.extend(bytes(1, &point));
            json.push(format!(r#"{{"timeUnixNano":"{ns}","asDouble":{i},"attributes":[{{"key":"host","value":{{"stringValue":"node-{host}"}}}}]}}"#));
        }
    }
    let mut metric = bytes(1, b"active_requests");
    metric.extend(bytes(5, &points));
    let mut scope = bytes(1, b"\x0a\x05meter\x12\x012");
    scope.extend(bytes(2, &metric));
    let body = r#"{"resourceMetrics":[{"scopeMetrics":[{"scope":{"name":"meter","version":"2"},"metrics":[{"name":"active_requests","gauge":{"dataPoints":[POINTS]}}]}]}]}"#.replace("POINTS",&json.join(","));
    (bytes(1, &bytes(2, &scope)), body.into_bytes())
}

// Five explicit bounds expand to six buckets, count and sum. In the mixed
// case half the exponential points have a bad maximum and lose only bounds.
fn histograms(explicit: bool, mixed: bool) -> Vec<u8> {
    let mut points = vec![];
    let count = if explicit { POINTS / 8 } else { POINTS };
    for i in 0..count {
        let mut point = vec![];
        fixed(&mut point, 3, (TIME + i as u64) * 1_000_000);
        fixed(&mut point, 4, 6);
        fixed(&mut point, 5, 9.0f64.to_bits());
        if explicit {
            let counts: Vec<_> = [1u64; 6].into_iter().flat_map(u64::to_le_bytes).collect();
            let bounds: Vec<_> = [0.25f64, 0.5, 1., 2., 4.]
                .into_iter()
                .flat_map(f64::to_le_bytes)
                .collect();
            point.extend(bytes(6, &counts));
            point.extend(bytes(7, &bounds));
        } else {
            // Six observations in (1, 2]. The offset follows the counts.
            point.extend(bytes(8, &[16, 6, 8, 0]));
            fixed(&mut point, 12, 1.5f64.to_bits());
            fixed(
                &mut point,
                13,
                if mixed && i % 2 != 0 { 3.0f64 } else { 1.5 }.to_bits(),
            );
        }
        points.extend(bytes(1, &point));
    }
    points.extend([16, 2]);
    let mut metric = bytes(1, b"latency");
    metric.extend(bytes(if explicit { 9 } else { 10 }, &points));
    let mut scope = bytes(1, b"\x0a\x05meter\x12\x012");
    scope.extend(bytes(2, &metric));
    bytes(1, &bytes(2, &scope))
}

fn measure<T>(
    name: &str,
    input: &[u8],
    decode: impl Fn(&[u8]) -> T,
    verify: impl Fn(&T) -> Vec<Vec<u8>>,
) -> Vec<Vec<u8>> {
    let frames = verify(&decode(input));
    let iterations = 256;
    let start = Instant::now();
    for _ in 0..iterations {
        black_box(decode(black_box(input)));
    }
    let elapsed = start.elapsed().as_secs_f64();
    assert_eq!(verify(&decode(input)), frames);
    println!(
        "{name} bytes={} samples={} errors=0 MB/s={:.2} samples/s={:.0}",
        input.len() * iterations,
        POINTS * iterations,
        (input.len() * iterations) as f64 / elapsed / 1e6,
        (POINTS * iterations) as f64 / elapsed
    );
    frames
}

fn main() {
    let grant = prom::Grant::parse("tenant").unwrap();
    let run = prom::RunId::new(1).unwrap();
    let role = prom::PrincipalRole::Tenant;
    let check = |d: &prom::Decoded| {
        assert_eq!(d.drops().total(), 0);
        let frames: Vec<_> = (0..d.batch_count())
            .map(|i| prom::encode_batch(d, i).unwrap())
            .collect();
        assert_eq!(
            frames
                .iter()
                .map(|f| prom::Batch::decode(f).unwrap().sample_count() as usize)
                .sum::<usize>(),
            POINTS
        );
        frames
    };
    for (name, hosts) in [("prw2", HOSTS), ("prw2-distinct", POINTS)] {
        measure(
            name,
            &prw2(hosts),
            |b| prom::decode_prw2(b, &grant, role, "tenant/app", run, 1, 16).unwrap(),
            check,
        );
    }
    for (name, format, open, hosts) in [
        ("prometheus", prom::TextFormat::Prometheus, false, HOSTS),
        (
            "prometheus-distinct",
            prom::TextFormat::Prometheus,
            false,
            POINTS,
        ),
        ("openmetrics", prom::TextFormat::OpenMetrics, true, HOSTS),
    ] {
        measure(
            name,
            &text(open, hosts),
            |b| prom::decode_text(b, format, &grant, role, "tenant/app", run, 1, TIME, 16).unwrap(),
            check,
        );
    }
    let principal =
        otlp::Principal::scoped("tenant", otlp::PrincipalRole::Tenant, "tenant/app").unwrap();
    let run = otlp::RunId::new(1).unwrap();
    let (binary, json) = otlp();
    let verify = |e: &otlp::Export, points, lost| {
        assert_eq!(e.point_count() as usize, points);
        assert_eq!(e.bounds_dropped() as usize, lost);
        assert_eq!(e.rejected_data_points(), 0);
        let frames: Vec<_> = (0..e.batch_count())
            .map(|i| e.encode_batch(i).unwrap())
            .collect();
        assert_eq!(
            frames
                .iter()
                .map(|f| otlp::Batch::decode(f).unwrap().sample_count() as usize)
                .sum::<usize>(),
            POINTS
        );
        frames
    };
    let check = |e: &otlp::Export| verify(e, POINTS, 0);
    let expected = measure(
        "protobuf",
        &binary,
        |b| otlp::decode_protobuf(b, &principal, run, 1).unwrap(),
        check,
    );
    assert_eq!(
        expected,
        measure(
            "json",
            &json,
            |b| otlp::decode_json(b, &principal, run, 1).unwrap(),
            check
        )
    );
    for (name, explicit, points, lost) in [
        ("valid-bounds", false, POINTS, 0),
        ("exponential", false, POINTS, POINTS / 2),
        ("explicit", true, POINTS / 8, 0),
    ] {
        measure(
            name,
            &histograms(explicit, lost > 0),
            |b| otlp::decode_protobuf(b, &principal, run, 1).unwrap(),
            |e| verify(e, points, lost),
        );
    }
    let mut dst = vec![0; json.len()];
    let start = Instant::now();
    for _ in 0..4096 {
        black_box(&mut dst).copy_from_slice(black_box(&json));
    }
    let elapsed = start.elapsed().as_secs_f64();
    assert_eq!(dst, json);
    println!(
        "hot-copy bytes={} MB/s={:.2}",
        dst.len() * 4096,
        (dst.len() * 4096) as f64 / elapsed / 1e6
    );
}
