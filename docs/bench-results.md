# tw-core evaluator: benchmark baselines

Baselines for `CompiledPack::evaluate`. Two complementary views, both CEP-style (Flink / Esper /
NEXMark report the same pair) - never a single-call time, which at these sizes is tens of
nanoseconds, at/below the noise floor on a laptop and not significant:

- **throughput** (events/second) - `crates/tw-core/benches/eval.rs` (criterion). Each measured
  iteration replays a whole `L`-tick stream, so every point is millisecond-scale and robust.
- **latency tail** (p50 / p99 / p99.9 / max, per event) - `crates/tw-core/examples/latency.rs`.

Fill these in from a clean `main` BEFORE any optimisation, then re-measure per step. The determinism
gate (`crates/tw-core/tests/determinism_golden.rs`) must stay green at every step.

## How to run

```sh
# Throughput baseline (archives JSON/HTML under target/criterion/):
cargo bench -p tw-core --bench eval
cargo bench -p tw-core --bench eval -- "throughput/simple"   # one group, faster

# Latency + throughput tail (CEP-style p50/p99/p99.9), release:
cargo run  -p tw-core --release --example latency

# Determinism gate (must pass after every change):
cargo test -p tw-core --test determinism_golden
```

## Why stream replay, not single calls

A single `evaluate` of a small pack is ~20-150 ns - at criterion's noise floor and swamped by laptop
thermal variance, so those numbers were not significant. Replaying `L` ticks per measured iteration
makes each point ms-scale and yields `events/second` directly (`Throughput::Elements(L)`), which is
the metric stream/CEP engines report. The window is a borrowed contiguous slice of the stream (zero
per-tick allocation in the harness), so we measure the evaluator, not the scaffolding. The per-tick
window-buffer maintenance a real domain does (`dsl_window.iter().cloned().collect()` in
`tw_gambling`) is a level-2 `Engine::ingest` cost, measured there (deferred), not here.

### Baseline B0 (pre-optimisation, `main`)

- machine: 12th Gen Intel Core i7-1265U, 12 logical cores (laptop; expect thermal variance)
- toolchain: rustc 1.97.1 (8bab26f4f 2026-07-14), rustfmt 1.9.0-stable, criterion 0.5.1
- profile: `[profile.bench]` = workspace default (opt-level 3, no LTO, codegen-units 16) - see O0
- date: 2026-07-20
- basis: K=64 markers; throughput stream L=4000 (criterion), latency stream L=20000 (example);
  ev/s = ticks/second (each tick evaluates all R rules). Relative deltas between steps on the same
  machine are what matter, not absolute ns.

Every table below was measured with criterion 0.5.1. The dev-dependency moved to 0.8.2 on
2026-09-01 (`998a00f`), so the archives under `target/criterion/` that criterion compares a new
run against predate the current harness: re-capture the baseline before quoting a fresh delta
against these numbers. `benches/eval.rs` also still uses criterion's deprecated `black_box`
re-export, which 0.8 replaces with `std::hint::black_box`.

## O0 - compiler profile (DONE)

Added `[profile.release] lto = "fat", codegen-units = 1` to the workspace `Cargo.toml` (`bench`
inherits from `release`). Zero code change. Re-ran the throughput baseline; deltas are B0 -> O0
median change (criterion's own comparison; laptop, so ±5-8% is noise):

| path (compute-bound)      | B0        | O0        | change   |
|---------------------------|-----------|-----------|----------|
| simple fire00 R=100       | 8.16 M/s  | 11.42 M/s | **+42%** |
| simple fire00 R=1000      | 899 k/s   | 1.05 M/s  | **+20%** |
| temporal R=1000 W=32      | 19.3 k/s  | 23.5 k/s  | **+22%** |
| temporal R=100 W=128      | 216 k/s   | 256 k/s   | **+21%** |
| temporal R=1000 W=8       | 23.3 k/s  | 25.6 k/s  | +10%     |

| path (allocation-bound)   | B0        | O0        | change        |
|---------------------------|-----------|-----------|---------------|
| simple fire50 R=1000      | 7.93 k/s  | 8.22 k/s  | +3.7% (noise) |
| simple fire100 R=1000     | 6.88 k/s  | 6.60 k/s  | -3.9% (noise) |
| mixed R=1000              | 16.4 k/s  | 17.1 k/s  | +4.7%         |

**Finding.** O0 buys **+10-42% on the compute-bound paths** (the no-fire skeleton, the temporal
walk) for free. It does **~nothing (noise) on the allocation-bound firing paths** (`fire50`/
`fire100`): LTO and single-codegen-unit do not speed up `malloc`. This is the clean confirmation of
the O0 -> O1 ordering: **O0 is the free win for compute; the firing path stays bottlenecked on
allocation until O1.** Cost: workspace release/bench builds are noticeably slower (full LTO) - the
accepted trade for a CPU-bound backtest.

The throughput/latency tables below remain the B0 reference (pre-O0); O0 becomes the new baseline
that O1 is measured against.

## O1 - lazy provenance (DONE)

`Fired` no longer owns strings: it is a `Copy` index (`RuleRef::Simple(i)` / `Compiled(i)`), and
`evaluate` does NO per-fired-rule `String`/`format!`. The id/reason/witness are rebuilt on demand by
`CompiledPack::explain(&fired, ctx)`. A run that never asks for provenance pays nothing per match
beyond pushing an index. Correctness locked bit-for-bit by the reference-digest golden gate
(`tests/testdata/reference_digests.txt`), which materialises provenance via `explain` and still
matches the pre-O1 capture. Deltas are O0 -> O1 (criterion's comparison):

Allocation-bound firing paths - the target - collapse from k/s to M/s:

| path                  | O0        | O1        | change            |
|-----------------------|-----------|-----------|-------------------|
| simple fire100 R=1000 | 6.60 k/s  | 420 k/s   | **+6157% (~61x)** |
| simple fire50 R=1000  | 8.22 k/s  | 352 k/s   | **+4128% (~44x)** |
| simple fire100 R=100  | 67.5 k/s  | 2.90 M/s  | **+4099%**        |
| simple fire50 R=100   | 80.2 k/s  | 1.25 M/s  | **+1471%**        |
| mixed R=1000          | 17.1 k/s  | 123 k/s   | **+621% (~7x)**   |
| mixed R=100           | 191 k/s   | 1.03 M/s  | **+464%**         |

Temporal path (fired rules also dropped their id/reason/witness allocation):

| path                | O0        | O1        | change   |
|---------------------|-----------|-----------|----------|
| temporal R=1000 W=8 | 25.6 k/s  | 43.8 k/s  | **+71%** |
| temporal R=1000 W=32| 23.5 k/s  | 37.9 k/s  | **+62%** |
| temporal R=1000 W128| 25.6 k/s  | 37.2 k/s  | **+59%** |

Compute-bound no-fire skeleton is unchanged (nothing was allocating): `simple fire00 R=1000` 1.05 ->
1.20 M/s is within run-to-run thermal noise (the fire00 deltas are inconsistent across R).

The latency TAIL collapses even harder than the mean (the allocator churn lived in the tail), from
`--example latency` (B0 -> O1):

| config              | p50           | p99             | p99.9           |
|---------------------|---------------|-----------------|-----------------|
| simple fire50 R=1000| 82 µs -> 2.7 µs | 707 µs -> 3.7 µs | 926 µs -> 8.2 µs |
| simple fire100 R=1000| 77 µs -> 2.1 µs | 581 µs -> 2.3 µs | 859 µs -> 5.4 µs |
| temporal R=1000 W=8 | 34.5 µs -> 21 µs | 161 µs -> 28 µs  | 508 µs -> 33 µs  |
| mixed R=1000        | 44.5 µs -> 7.3 µs| 204 µs -> 10.5 µs| 620 µs -> 14 µs  |

**Finding.** O1 is the decisive win the baseline predicted: the firing paths were allocation-bound,
and removing the per-match `Fired`/`Witness` allocation lifts them **~40-60x** at R=1000, turning a
6.9 k/s worst case into 420 k/s. It also helps the temporal path **~60-70%** (fired temporal rules
allocated too). Only the flag-string clone remains on the temporal path (a real output, not
provenance) - a candidate for interning if the temporal-flag path ever proves hot. Next reference
for O2 is this O1 state.

## O2 - static dispatch (DONE)

`CompiledPack::evaluate` is now generic, `evaluate<C: EvalCtx>(&self, ctx: &C)`: monomorphised per
concrete context, so the fast-path `ctx.marker(...)` is a static, inlinable call instead of a
virtual one through `&dyn`. The compiled/temporal tail still coerces to `&dyn` for the tree-walker,
and `explain` stays `&dyn` (cold path). Zero behaviour change - the reference-digest gate is
unchanged. Deltas are O1 -> O2:

| path                  | O1       | O2       | change         |
|-----------------------|----------|----------|----------------|
| simple fire50 R=100   | 1.25 M/s | 1.41 M/s | +12%           |
| simple fire00 R=100   | 12.6 M/s | 13.3 M/s | +6%            |
| simple fire50 R=1000  | 352 k/s  | 368 k/s  | +6%            |
| simple fire100 R=1000 | 420 k/s  | 441 k/s  | +7%            |
| mixed R=1000          | 123 k/s  | 129 k/s  | +4.5%          |
| temporal R=1000 (any W)| ~40 k/s | ~40 k/s  | ±4% (noise)    |

**Finding.** O2 is a small, consistent win on the SIMPLE/compute path (~+5-13%) and noise on the
temporal path - exactly as predicted: the tree-walk is still `&dyn` (out of O2's scope) and its cost
is the walk, not the dispatch; the no-fire skeleton was already near memory-bound, so inlining
`marker()` only trims a few percent. No regressions, no added complexity (one generic parameter), so
kept. The gain sits partly inside the laptop's ±5-8% thermal band - honest read: "a few percent,
free." The next real algorithmic lever is O3 (marker-indexed selective wake-up), not O2-style
constant factors. O2 is the new reference for O3.

## O3 - marker-indexed selective wake-up (MEASURED, DEFERRED)

O3 would group simple rules by marker and skip a whole group whose marker is below its minimum
threshold - O(R) -> O(R_active). Measured the ceiling first (probe on `Dist::Sparse`, 95% of marker
values zero, under O2):

| case                    | throughput | per-tick | per-rule |
|-------------------------|------------|----------|----------|
| sparse fire00 R=1000    | 1.76 M/s   | 568 ns   | 0.57 ns  |
| uniform fire00 R=1000   | 1.73 M/s   | 579 ns   | 0.58 ns  |
| sparse fire00 R=10000   | 176 k/s    | 5.67 µs  | 0.57 ns  |
| uniform fire00 R=10000  | 168 k/s    | 5.95 µs  | 0.60 ns  |

Two findings kill O3 for this system's real workload:

1. **The scan is already ~0.57 ns/rule and sparse == uniform.** After O2 the fast path is a static,
   inlined marker load + compare + (untaken) branch - memory/branch-predictor bound. Zeros cost the
   same as random values; there is no per-rule fat to trim. The only thing to remove is *visiting*
   asleep rules, which pays off only at very large R.
2. **Bit-exactness forces a sort that regresses the dense case.** Grouping by marker reorders
   iteration, but the reference gate requires `fired` AND the bonus sum bit-identical (f64 add is
   not associative). Restoring declaration order after a skip needs a per-tick sort of the fired
   set. That sort is free when few rules fire (sparse: F small / zero) but taxes the dense case
   (fire100: ~R elements sorted per tick with nothing skipped) - a net regression exactly where O3
   gives nothing. A per-tick heuristic to pick "grouped vs plain" is hacky and still loses on the
   medium (fire50/uniform) case.

**Decision: defer O3.** Real packs are small-R (tens of rules); the whole simple pass is then tens
of ns - not a bottleneck. O3's order-of-magnitude only materialises at R~10^4 on sparse data, a
regime this system does not have, and even then only bit-exactly when almost nothing fires. Revisit
only if a genuine large-R, low-selectivity pack appears; the reference-digest gate (which already
covers a sparse config) will keep any future O3 honest. Next lever worth taking is O4/O5 territory
(SoA/SIMD on the scan, or temporal memoisation) - but the baseline shows neither is a current
bottleneck either, so the optimisation campaign is effectively DONE after O1 (+O0/O2 free wins)
until the workload grows.

## Throughput - events/second (criterion, higher is better)

B0, median of criterion's estimate (ev/s = ticks/second). Agrees with the latency example's
aggregate within thermal noise for R >= 100; at R=10 both are near the measurement floor.

`throughput/simple` (fast path, uniform values):

| R    | fire00    | fire50    | fire100   |
|------|-----------|-----------|-----------|
| 10   | 66.8 M/s  | 1.09 M/s  | 813 k/s   |
| 100  | 8.16 M/s  | 80.2 k/s  | 67.5 k/s  |
| 1000 | 899 k/s   | 7.93 k/s  | 6.88 k/s  |

`throughput/temporal` (tree-walk, bursty values):

| R    | W=8       | W=32      | W=128     |
|------|-----------|-----------|-----------|
| 10   | 2.50 M/s  | 2.32 M/s  | 2.19 M/s  |
| 100  | 264 k/s   | 241 k/s   | 216 k/s   |
| 1000 | 23.3 k/s  | 19.3 k/s  | 20.5 k/s  |

`throughput/mixed` (80/20, bursty): R=100 -> 178 k/s ; R=1000 -> 16.4 k/s.

## Latency tail - per event (example, lower is better)

From `--example latency` (L=20000). Mean is the untimed aggregate; percentiles carry the
`Instant::now()` overhead (~15-30 ns), so trust the tail only for R >= 100 / the temporal path.

| config              | ev/s     | mean    | p50     | p99      | p99.9    | max      |
|---------------------|----------|---------|---------|----------|----------|----------|
| simple fire00 R=1000| 0.79 M/s | 1266 ns | 980 ns  | 19.5 µs  | 25.7 µs  | 208 µs   |
| simple fire50 R=1000| 9.7 k/s  | 103 µs  | 82 µs   | 707 µs   | 926 µs   | 950 µs   |
| simple fire100 R=1000| 8.8 k/s | 113 µs  | 77 µs   | 581 µs   | 859 µs   | 945 µs   |
| temporal R=1000 W=8 | 24.7 k/s | 40.5 µs | 34.5 µs | 161 µs   | 508 µs   | 1.04 ms  |
| temporal R=1000 W=128| 23.2 k/s| 43.1 µs | 40.3 µs | 62.8 µs  | 72.8 µs  | 94.8 µs  |
| mixed R=1000 W=32   | 18.2 k/s | 54.9 µs | 44.5 µs | 204 µs   | 620 µs   | 827 µs   |

## Findings

- **O1 is by far the biggest lever (validated).** On the fast path at R=1000, firing collapses
  throughput ~80x: **0.79 M/s (0% fire) -> 9.7 k/s (50%) -> 8.8 k/s (100%)**. The tail is worse than
  the mean suggests: fire50 R=1000 is p50 82 µs but p99 707 µs - the signature of per-fired-rule heap
  churn (`Fired { id.clone(), reason.clone(), witness: format!(...) }` per match, plus `Vec` growth).
  The "skeleton" (no fire) is ~1.3  ns/rule and near memory-bound. O1 (build `Fired`/`Witness` on
  demand; a silent `evaluate` when the caller wants no provenance) should lift the fireNN rows back
  toward fire00 and, above all, cut the p99/p99.9 tail.
- **The temporal walk does NOT blow up in W** (R=1000: W=8 -> W=128 within noise; the tail actually
  TIGHTENS at W=128 - artefact of the fixed seed/regime). Bursty values with a `high` threshold give
  short state runs, so the backward walks terminate quickly regardless of the window cap. **So O5 is
  not a current bottleneck on realistic data.** Bench gap: O5's payoff only shows with LONG state
  runs; add a long-plateau distribution (e.g. `Dist::Const`, or bursty with rare flips) before
  judging it, so a run can span the whole window and the walk becomes O(W) per operator per tick.
- **O2 (static dispatch) upside is modest here:** the no-fire skeleton is already ~1.3 ns/rule (near
  memory-bound), so `&dyn` overhead is small next to O1's allocation cost. Worth doing, low gain.
- TODO: record allocs/eval via dhat once wired (should make O1 unambiguous).
- TODO: `perf stat` IPC / cache-miss / branch-miss for the worst cases (simple fire100 R=1000;
  temporal R=1000 W=128) to justify O4 SoA/SIMD.
- TODO: level-2 `Engine::ingest` throughput + the accounts axis (A), the true Flink/Esper end-to-end
  pipeline (needs a concrete domain); level-1 here isolates the evaluator.
