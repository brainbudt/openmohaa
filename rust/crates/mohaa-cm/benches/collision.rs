#[path = "../tests/support/mod.rs"]
mod support;

use mohaa_cm::{CollisionMap, TraceResult};
use std::{hint::black_box, time::Instant};
use support::{ALLIED_ASSAULT, BREAKTHROUGH, Query, SPEARHEAD, extract, queries};

fn median(samples: &mut [f64]) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}

fn parse_time(bytes: &[u8]) -> (CollisionMap, f64) {
    let map = CollisionMap::from_bsp_bytes(bytes).unwrap();
    let times = &mut [0.0; 31];
    for sample in &mut *times {
        let start = Instant::now();
        let parsed = CollisionMap::from_bsp_bytes(black_box(bytes)).unwrap();
        *sample = start.elapsed().as_secs_f64() * 1000.0;
        black_box(parsed);
    }
    (map, median(times))
}

fn trace_time(
    map: &CollisionMap,
    queries: &[Query],
    trace: fn(&Query, &CollisionMap) -> TraceResult,
) -> f64 {
    let start = Instant::now();
    for _ in 0..12 {
        for query in queries {
            black_box(trace(black_box(query), black_box(map)));
        }
    }
    start.elapsed().as_secs_f64() * 1e9 / (queries.len() * 12) as f64
}

fn main() {
    for fixture in [ALLIED_ASSAULT, SPEARHEAD, BREAKTHROUGH] {
        let bytes = extract(fixture);
        let (map, parse_ms) = parse_time(&bytes);
        let queries = queries(&map, 12_000);
        let mut scalar = [0.0; 9];
        let mut accelerated = [0.0; 9];
        for round in 0..9 {
            if round % 2 == 0 {
                scalar[round] = trace_time(&map, &queries, Query::scalar);
                accelerated[round] = trace_time(&map, &queries, Query::trace);
            } else {
                accelerated[round] = trace_time(&map, &queries, Query::trace);
                scalar[round] = trace_time(&map, &queries, Query::scalar);
            }
        }
        let (scalar_ns, accelerated_ns) = (median(&mut scalar), median(&mut accelerated));
        println!(
            "{} ({:.2} MB): parse {:.3} ms, scalar {:.1} ns/trace ({:.0} traces/s), SoA {:.1} ns/trace ({:.0} traces/s), {:.2}x",
            fixture.1,
            bytes.len() as f64 / 1e6,
            parse_ms,
            scalar_ns,
            1e9 / scalar_ns,
            accelerated_ns,
            1e9 / accelerated_ns,
            scalar_ns / accelerated_ns
        );
    }
}
