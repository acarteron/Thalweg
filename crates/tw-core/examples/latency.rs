//! CEP-style throughput + per-event latency report for `CompiledPack::evaluate`, in the shape Flink
//! / Esper / NEXMark benchmarks present: sustained events/second plus the per-event latency tail
//! (p50 / p99 / p99.9 / max) over a long replay. This complements the criterion throughput
//! benchmark (`benches/eval.rs`), which gives statistically-robust aggregate throughput but not the
//! per-event distribution.
//!
//!   cargo run -p tw-core --release --example latency
//!
//! NOTE: build with --release. An `Instant::now()` read is ~15-30 ns, so the per-event latency is
//! only trustworthy where the per-tick work is well above that (R >= ~100, or the temporal path);
//! the tiny-R rows are shown for shape but the throughput line is the reliable number there.

#[path = "../benches/bench_gen.rs"]
mod bench_gen;

use std::time::Instant;

use bench_gen::{Dist, RuleKind, compile, gen_stream, latencies_ns, replay};

/// The `p`-th percentile (0..100) of an already-sorted slice, nearest-rank.
fn pct(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

#[allow(clippy::too_many_arguments)]
fn report(
    name: &str,
    kind: RuleKind,
    r: usize,
    k: usize,
    sel: f64,
    w: usize,
    dist: Dist,
    l: usize,
) {
    let pack = compile(kind, r, k, sel, w as u32);
    let stream = gen_stream(k, l, dist, 0xA11C_E5ED);
    // Aggregate throughput: time the whole replay (no per-tick timer overhead).
    let t = Instant::now();
    let sink = replay(&pack, &stream, w);
    let elapsed = t.elapsed();
    let evps = l as f64 / elapsed.as_secs_f64();
    let per_tick_ns = elapsed.as_secs_f64() * 1e9 / l as f64;

    // Per-event latency distribution (separate pass; carries the timer overhead noted above).
    let mut lat = latencies_ns(&pack, &stream, w);
    lat.sort_unstable();

    println!(
        "{name:<26} R={r:<5} W={w:<4} | {evps:>10.0} ev/s | mean {per_tick_ns:>7.0} ns | \
         p50 {:>6} p99 {:>7} p99.9 {:>8} max {:>8} ns  (sink={sink})",
        pct(&lat, 50.0),
        pct(&lat, 99.0),
        pct(&lat, 99.9),
        lat.last().copied().unwrap_or(0),
    );
}

fn main() {
    let l = 20_000; // longer than the criterion stream: a fuller latency tail
    println!("tw-core evaluator: throughput + latency (replay of {l} ticks, K=64)\n");

    println!("-- simple (fast path), uniform values --");
    for &r in &[10usize, 100, 1_000] {
        report(
            "simple/fire00",
            RuleKind::Simple,
            r,
            64,
            2.0,
            1,
            Dist::Uniform,
            l,
        );
        report(
            "simple/fire50",
            RuleKind::Simple,
            r,
            64,
            0.5,
            1,
            Dist::Uniform,
            l,
        );
        report(
            "simple/fire100",
            RuleKind::Simple,
            r,
            64,
            0.0,
            1,
            Dist::Uniform,
            l,
        );
    }

    println!("\n-- temporal (tree-walk), bursty values --");
    for &w in &[8usize, 32, 128] {
        for &r in &[100usize, 1_000] {
            report(
                "temporal",
                RuleKind::Temporal,
                r,
                64,
                0.0,
                w,
                Dist::Bursty,
                l,
            );
        }
    }

    println!("\n-- mixed 80/20, bursty values --");
    report("mixed", RuleKind::Mixed, 100, 64, 0.5, 32, Dist::Bursty, l);
    report(
        "mixed",
        RuleKind::Mixed,
        1_000,
        64,
        0.5,
        32,
        Dist::Bursty,
        l,
    );
}
