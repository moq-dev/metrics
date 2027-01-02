//! Frozen 15 s panels. The small panels fit the original admission limits.
//! Track peak live heap above the immutable input, including temporary growth.
#[path = "../common/alloc.rs"]
mod alloc;
use metrics_promql::*;
use std::time::Instant;

const STEP: u64 = 15_000;
const START: u64 = 20 * STEP;
const PANELS: [(&str, &str); 7] = [
    ("rate", "sum by (region) (rate(requests[5m]))"),
    (
        "join",
        "sum by (region) (requests / on(instance,region) quota)",
    ),
    (
        "regex",
        r#"sum by (region) (requests{region=~"east|west|north|south",instance=~"node-.*"})"#,
    ),
    (
        "native",
        "histogram_quantile(0.9,sum by (region) (rate(latency[5m])))",
    ),
    (
        "classic",
        "histogram_quantile(0.9,sum by (region,le) (rate(latency_bucket[5m])))",
    ),
    ("raw", "requests"),
    ("topk", "sum(topk(100,requests))"),
];

fn input(panel: &str, size: usize, steps: u64) -> Result<Input, QueryError> {
    let mut input = Input::new(1, 2).unwrap();
    for i in (0..size).rev() {
        let (name, id) = match panel {
            "native" => ("latency", i),
            "classic" => ("latency_bucket", i / 2),
            "join" if i % 2 == 1 => ("quota", i / 2),
            "join" => ("requests", i / 2),
            _ => ("requests", i),
        };
        let mut row = series("bench", false, name, 0)?;
        row.label("instance", &format!("node-{id:05}"))?;
        row.label("region", ["east", "west", "north", "south"][id % 4])?;
        row.label("job", "api")?;
        if panel == "classic" {
            row.label("le", if i % 2 == 0 { "1" } else { "+Inf" })?;
        }
        for t in 0..steps + 20 {
            let at = t * STEP;
            if panel == "native" {
                let mut h =
                    ExpHistogram::new(Scale::new(3).unwrap(), BucketLimit::new(160).unwrap());
                h.observe(Finite::from_bits(1f64.to_bits()).unwrap(), 1)
                    .unwrap();
                row.histogram(at, h)?;
            } else {
                let value = (t + 1) * (i as u64 + 1);
                row.counter(at, (value as f64).to_bits(), Some(0))?;
            }
        }
        input.add(row)?;
    }
    Ok(input)
}

fn main() {
    println!("| panel | series | steps | ms | peak bytes | allocations | samples |");
    println!("|---|---:|---:|---:|---:|---:|---:|");
    for (panel, query) in PANELS {
        let expr = parse(query).unwrap();
        for (size, steps) in [(240, 240), (if panel == "raw" { 500 } else { 10_000 }, 240)] {
            let prefix = format!("| {panel} | {size} | {steps} |");
            let data = match input(panel, size, steps) {
                Ok(data) => data,
                Err(QueryError::Limit) if size > 240 => {
                    println!("{prefix} - | - | - | input limit |");
                    continue;
                }
                Err(e) => panic!("{prefix} {e:?}"),
            };
            let access = Access::root();
            let before = alloc::allocations();
            let start = Instant::now();
            let (result, peak) = alloc::peak(|| {
                access.range(
                    &expr,
                    &data,
                    START,
                    START + (steps - 1) * STEP,
                    STEP,
                    300_000,
                )
            });
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let allocations = alloc::allocations() - before;
            let answer = match result {
                Ok(v) => {
                    let width = match panel {
                        "raw" => size,
                        "topk" => 1,
                        _ => 4,
                    };
                    assert_eq!(v.len(), width * steps as usize, "{prefix}");
                    assert_eq!(v.flags(), 0);
                    v.len().to_string()
                }
                Err(QueryError::Limit) if size > 240 => "work/output limit".into(),
                Err(e) => panic!("{prefix} {e:?}"),
            };
            println!("{prefix} {ms:.3} | {peak} | {allocations} | {answer} |");
        }
    }
}
