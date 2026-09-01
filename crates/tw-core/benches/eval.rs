//! Criterion THROUGHPUT benchmarks for `CompiledPack::evaluate` (measurement level 1: the evaluator
//! in isolation, over a synthetic `EvalCtx`, zero engine/state noise).
//!
//! Each measured iteration REPLAYS a whole `L`-tick stream (see `bench_gen::replay`), not a single
//! call. That is deliberate: a single evaluation of a small pack is tens of nanoseconds, at/below
//! criterion's noise floor on a laptop - not significant. Replaying `L` ticks makes every point
//! millisecond-scale, and `Throughput::Elements(L)` reports it directly as ticks (events) per second
//! - the metric CEP engines (Flink, Esper, NEXMark) report, rather than a raw call time.
//!
//! Three groups, each swept so the scaling curve is visible:
//! - `throughput/simple`: fast path, R (rules) x selectivity. Watch events/s collapse as the fire
//!   rate rises - that is the per-fired-rule allocation (target of O1).
//! - `throughput/temporal`: the tree-walked Allen operators, R x W (window).
//! - `throughput/mixed`: the realistic 80/20 blend.
//!
//! Baseline BEFORE any optimisation, archived under `target/criterion/`:
//!   cargo bench -p tw-core --bench eval
//! Per-event latency percentiles (p50/p99/p99.9), CEP-style:
//!   cargo run  -p tw-core --release --example latency
//! Determinism gate (green at every step): cargo test -p tw-core --test determinism_golden

use std::hint::black_box;
use std::time::Duration;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};

mod bench_gen;
use bench_gen::{Dist, RuleKind, compile, gen_stream, replay};

/// Marker cardinality, fixed across the micro-benches (K in the plan's matrix).
const K: usize = 64;
/// Stream length replayed per measured iteration (the events/second basis). Large enough that even
/// the cheapest pack takes tens of microseconds per iteration - comfortably above the noise floor.
const L: usize = 4_000;

fn bench_simple(c: &mut Criterion) {
    let mut g = c.benchmark_group("throughput/simple");
    g.sample_size(20).measurement_time(Duration::from_secs(3));
    let stream = gen_stream(K, L, Dist::Uniform, 0xC0FFEE);
    // (threshold, label, approx fire rate on uniform[0,1)): skeleton / realistic / alloc-worst.
    let sels = [(2.0, "fire00"), (0.5, "fire50"), (0.0, "fire100")];
    for &r in &[10usize, 100, 1_000] {
        for &(sel, name) in &sels {
            let pack = compile(RuleKind::Simple, r, K, sel, 0);
            g.throughput(Throughput::Elements(L as u64)); // -> ticks (events) per second
            g.bench_with_input(BenchmarkId::new(name, r), &r, |b, _| {
                b.iter(|| black_box(replay(&pack, &stream, 1)))
            });
        }
    }
    g.finish();
}

fn bench_temporal(c: &mut Criterion) {
    let mut g = c.benchmark_group("throughput/temporal");
    g.sample_size(20).measurement_time(Duration::from_secs(3));
    // Bursty values: real edges for `becomes`, real state runs for the interval operators.
    let stream = gen_stream(K, L, Dist::Bursty, 0x0BADC0DE);
    for &w in &[8usize, 32, 128] {
        for &r in &[10usize, 100, 1_000] {
            let pack = compile(RuleKind::Temporal, r, K, 0.0, w as u32);
            g.throughput(Throughput::Elements(L as u64));
            g.bench_with_input(BenchmarkId::new(format!("w{w}"), r), &r, |b, _| {
                b.iter(|| black_box(replay(&pack, &stream, w)))
            });
        }
    }
    g.finish();
}

fn bench_mixed(c: &mut Criterion) {
    let mut g = c.benchmark_group("throughput/mixed");
    g.sample_size(20).measurement_time(Duration::from_secs(3));
    let w = 32usize;
    let stream = gen_stream(K, L, Dist::Bursty, 0x1234_5678);
    for &r in &[100usize, 1_000] {
        let pack = compile(RuleKind::Mixed, r, K, 0.5, w as u32);
        g.throughput(Throughput::Elements(L as u64));
        g.bench_with_input(BenchmarkId::from_parameter(r), &r, |b, _| {
            b.iter(|| black_box(replay(&pack, &stream, w)))
        });
    }
    g.finish();
}

criterion_group!(benches, bench_simple, bench_temporal, bench_mixed);
criterion_main!(benches);
