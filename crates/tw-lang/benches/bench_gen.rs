//! Seeded generators for DSL rule packs and snapshot streams, shared by the criterion benches
//! (`benches/eval.rs`) and the determinism golden test (`tests/determinism_golden.rs`). It is
//! included as a plain module by both (`mod bench_gen;` / `#[path = ...] mod bench_gen;`), NOT a
//! bench target of its own (see `autobenches = false` in Cargo.toml).
//!
//! Everything here is deterministic: same seed -> same bytes, on every platform. The PRNG is a
//! tiny in-file SplitMix64 so the generators pull in no external RNG crate and produce identical
//! streams under `cargo test` and `cargo bench`. That determinism is the whole point: it is what
//! lets the golden test assert an optimisation reproduces the reference `Outcome` bit for bit.
#![allow(dead_code)] // Each includer (bench / test) uses a different subset of these helpers.

use tw_lang::{CompiledPack, EvalCtx, IndicatorRegistry, Outcome, Snapshot, compile_str};

// ---- PRNG -------------------------------------------------------------------------------------

/// SplitMix64: a 64-bit seeded PRNG. Deterministic, portable, no floating-point or hardware
/// dependence, so a seed maps to the same stream everywhere. Ample for generating test corpora.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A float in `[0, 1)` from the top 53 bits (full mantissa precision).
    pub fn f01(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

// ---- registry ---------------------------------------------------------------------------------

/// A registry for `K` synthetic markers named `m0`..`m{K-1}` (leading zeros allowed, e.g. `m0042`
/// resolves to 42). Group names are resolved from the program's own `group` declarations, not
/// here, so this only needs to bind markers.
pub struct BenchRegistry {
    pub k: usize,
}

impl IndicatorRegistry for BenchRegistry {
    fn marker_index(&self, name: &str) -> Option<usize> {
        name.strip_prefix('m')
            .and_then(|d| d.parse::<usize>().ok())
            .filter(|&i| i < self.k)
    }
    fn marker_count(&self) -> usize {
        self.k
    }
}

// ---- rule corpus --------------------------------------------------------------------------------

/// The four rule shapes the plan measures. `Mixed` is the realistic packs' ~80/20 blend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleKind {
    /// Single-marker threshold + `add` -> the compiled fast path (`SimpleRule`).
    Simple,
    /// One Allen operator per rule (rotated over the six) -> the tree-walked path.
    Temporal,
    /// Group aggregator + a windowed marker -> the tree-walked path.
    Composed,
    /// 80% `Simple`, 20% `Temporal` (the proportion of the reference packs).
    Mixed,
    /// `set NAME to N` under an EXISTENTIAL window -> exercises both of the extensions the
    /// determinism gate has to cover: the directive channel and `at least once`.
    Directive,
}

/// Generates DSL source for `r` rules of the given `kind`. `k` is the marker cardinality (a rule's
/// marker is `i % k`), `sel` the threshold for the simple/level comparisons (the selectivity knob),
/// and `window` the span (events) used by the temporal/composed windows. The `bonus cap` is set
/// huge so a bonus is never clipped (that would perturb the fast-path timing).
pub fn gen_rules(kind: RuleKind, r: usize, k: usize, sel: f64, window: u32) -> String {
    let mut s = String::from("bonus cap 1000000\n");
    match kind {
        RuleKind::Simple => {
            for i in 0..r {
                simple_rule(&mut s, i, i % k, sel);
            }
        }
        RuleKind::Temporal => {
            for i in 0..r {
                temporal_rule(&mut s, i, k);
            }
        }
        RuleKind::Composed => {
            composed_group(&mut s, k);
            for i in 0..r {
                composed_rule(&mut s, i, k, window);
            }
        }
        RuleKind::Mixed => {
            for i in 0..r {
                // Every fifth rule temporal -> 20% temporal, 80% simple.
                if i % 5 == 0 {
                    temporal_rule(&mut s, i, k);
                } else {
                    simple_rule(&mut s, i, i % k, sel);
                }
            }
        }
        RuleKind::Directive => {
            for i in 0..r {
                directive_rule(&mut s, i, k, sel, window);
            }
        }
    }
    s
}

/// A directive under an existential window. Every third rule reuses the SAME directive name so the
/// replay also locks the last-writer-wins fold, not just the emission.
fn directive_rule(s: &mut String, i: usize, k: usize, sel: f64, window: u32) {
    let marker = i % k;
    let name = format!("d{}", i % 3);
    s.push_str(&format!(
        "rule d_{i:05}:\n  when m{marker} above {sel:.2} at least once over the last {window} events\n  \
         then set {name} to {i}\n  because \"d\"\n"
    ));
}

fn simple_rule(s: &mut String, i: usize, marker: usize, sel: f64) {
    s.push_str(&format!(
        "rule s_{i:05}:\n  when m{marker} above {sel:.2}\n  then add 1 points\n  because \"s\"\n"
    ));
}

/// One rule per Allen operator, rotated by `i % 6`. `a`/`b` are two distinct markers.
fn temporal_rule(s: &mut String, i: usize, k: usize) {
    let a = i % k;
    let b = (i + 1) % k;
    let when = match i % 6 {
        0 => format!("becomes m{a} high"),
        1 => format!("becomes m{a} high occurs while m{b} high"),
        2 => format!("becomes m{a} high during m{b} high"),
        3 => format!("no becomes m{a} high during m{b} high"),
        4 => format!("becomes m{a} high precedes within 2 seconds becomes m{b} high"),
        _ => format!("m{a} high overlapping m{b} high"),
    };
    // `flag` keeps these off the bonus arithmetic and firmly on the tree-walked path.
    s.push_str(&format!(
        "rule t_{i:05}:\n  when {when}\n  then flag on f{i}\n  because \"t\"\n"
    ));
}

fn composed_group(s: &mut String, k: usize) {
    let n = k.clamp(1, 4);
    let members: Vec<String> = (0..n).map(|j| format!("m{j}")).collect();
    s.push_str(&format!("group g0 = [{}]\n", members.join(", ")));
}

fn composed_rule(s: &mut String, i: usize, k: usize, window: u32) {
    let extra = (4 + i) % k;
    s.push_str(&format!(
        "rule x_{i:05}:\n  when any of g0 is high and m{extra} above 0.70 over the last {window} events\n  then add 3 points\n  because \"x\"\n"
    ));
}

/// Generates the source and compiles it against a `K`-marker registry. Panics with the offending
/// source on a generator bug (invalid DSL) so a mistake surfaces loudly rather than silently.
pub fn compile(kind: RuleKind, r: usize, k: usize, sel: f64, window: u32) -> CompiledPack {
    let src = gen_rules(kind, r, k, sel, window);
    compile_str(&src, &BenchRegistry { k })
        .unwrap_or_else(|e| panic!("gen_rules produced invalid DSL: {e}\n--- source ---\n{src}"))
}

// ---- snapshot streams ---------------------------------------------------------------------------

/// Marker-value distribution for a generated stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dist {
    /// Every marker = 1.0 on every tick (degenerate: measures the skeleton, no edges).
    Const,
    /// Each marker uniform in `[0, 1)` (selectivity driven purely by the rule threshold).
    Uniform,
    /// Per-marker two-state regime (long low plateaus + high bursts): exercises `becomes`/edges.
    Bursty,
    /// 95% of marker values are exactly 0 (the case marker-indexing / O3 targets).
    Sparse,
}

/// Generates `l` snapshots of width `k` under `dist`. One tick per second (`seconds = tick`), so a
/// `within N seconds` bound spans ~N ticks. `drift_rising` is left false (the generated corpus uses
/// no drift predicate); the throughput axis (accounts `A`, and `Engine::ingest`) is deferred.
pub fn gen_stream(k: usize, l: usize, dist: Dist, seed: u64) -> Vec<Snapshot> {
    let mut rng = Rng::new(seed);
    let mut regime = vec![false; k]; // Bursty only: current hidden state per marker.
    let mut out = Vec::with_capacity(l);
    for tick in 0..l {
        let mut markers = vec![0.0_f64; k];
        for (j, m) in markers.iter_mut().enumerate() {
            *m = match dist {
                Dist::Const => 1.0,
                Dist::Uniform => rng.f01(),
                Dist::Sparse => {
                    if rng.f01() < 0.05 {
                        rng.f01()
                    } else {
                        0.0
                    }
                }
                Dist::Bursty => {
                    // Flip regime rarely; high plateaus a touch shorter than low ones.
                    let flip = if regime[j] { 0.15 } else { 0.05 };
                    if rng.f01() < flip {
                        regime[j] = !regime[j];
                    }
                    let base = if regime[j] { 0.85 } else { 0.05 };
                    (base + (rng.f01() - 0.5) * 0.2).clamp(0.0, 1.0)
                }
            };
        }
        out.push(Snapshot {
            seconds: tick as i64,
            markers,
            drift_rising: false,
            fired_in_run: Vec::new(),
        });
    }
    out
}

// ---- evaluation context -------------------------------------------------------------------------

/// A synthetic [`EvalCtx`] that BORROWS a contiguous window slice of the stream: zero per-tick
/// allocation in the harness, so a throughput replay measures the EVALUATOR rather than our
/// scaffolding. `marker`/`drift`/`seconds` read the window's last snapshot (the "current tick"),
/// matching how a domain builds its context. (The per-tick window-buffer maintenance a real domain
/// does - `dsl_window.iter().cloned().collect()` - is a level-2 `Engine::ingest` cost, measured
/// there, not here.)
pub struct BenchCtx<'a> {
    window: &'a [Snapshot],
    /// Whether `window` starts at the stream's first tick, as a host counting its ticks would
    /// know: once the rolling window has slid, the ticks before its oldest one are gone and a
    /// state on there is no edge (`EvalCtx::window_is_complete`).
    complete: bool,
}

impl EvalCtx for BenchCtx<'_> {
    fn marker(&self, idx: usize) -> f64 {
        match self.window.last() {
            Some(s) => s.markers.get(idx).copied().unwrap_or(0.0),
            None => 0.0,
        }
    }
    fn drift_rising(&self) -> bool {
        self.window.last().is_some_and(|s| s.drift_rising)
    }
    fn window(&self) -> &[Snapshot] {
        self.window
    }
    fn now_seconds(&self) -> i64 {
        self.window.last().map_or(0, |s| s.seconds)
    }
    fn window_is_complete(&self) -> bool {
        self.complete
    }
}

/// A borrowing context at tick `i` of `stream` with a retained window of up to `w` snapshots: the
/// contiguous sub-slice `stream[i-w+1 ..= i]` (the rolling window a domain keeps). `w == 0` is
/// treated as 1. No allocation - the window is a slice of the stream itself.
pub fn ctx_at(stream: &[Snapshot], i: usize, w: usize) -> BenchCtx<'_> {
    let w = w.max(1);
    let start = i + 1 - w.min(i + 1);
    BenchCtx {
        window: &stream[start..=i],
        complete: start == 0,
    }
}

// ---- fingerprint (determinism gate) -------------------------------------------------------------

/// A bit-exact summary of one [`Outcome`]: the score contributions as raw bits (so float equality
/// is byte equality), the flag sequence, AND the full provenance of each fired rule (id + witness
/// detail + tick), in order. Two evaluations are "identical" iff their fingerprints are equal - so
/// an optimisation that changes a score, a flag, which rules fire, OR their explanation is caught.
/// This is the comparison O1..O7 must each pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub bonus_bits: u64,
    pub dampen_bits: u64,
    pub flags: Vec<String>,
    /// One entry per fired rule: `"<id>|<witness-detail>|<at_seconds>"` (`at_seconds` = -1 if none).
    pub fired: Vec<String>,
    /// One entry per fired `set`: `"<name>=<bits>"`, in fire order. Value as raw BITS for the same
    /// reason bonus/dampen are: a directive is a number the host acts on, so a last-bit change is a
    /// behaviour change and the gate must see it.
    pub directives: Vec<String>,
}

impl Fingerprint {
    /// Builds a fingerprint from an outcome and the pack+ctx that produced it, materialising each
    /// fired rule's provenance on demand via [`CompiledPack::explain`]. This exercises (and locks)
    /// the O1 on-demand provenance path; the serialised value must match the pre-O1 reference digest.
    pub fn of(pack: &CompiledPack, ctx: &dyn EvalCtx, o: &Outcome) -> Self {
        Fingerprint {
            bonus_bits: o.bonus.to_bits(),
            dampen_bits: o.dampen.to_bits(),
            flags: o.flags.clone(),
            fired: o
                .fired
                .iter()
                .map(|f| {
                    let e = pack.explain(f, ctx);
                    let at = e.witness.at_seconds.unwrap_or(-1);
                    format!("{}|{}|{}", e.id, e.witness.detail, at)
                })
                .collect(),
            directives: o
                .directives
                .iter()
                .map(|(n, v)| format!("{n}={}", v.to_bits()))
                .collect(),
        }
    }

    /// A stable one-line serialisation, for hashing into a reference digest.
    pub fn line(&self) -> String {
        let head = format!(
            "{}:{}:{}:{}",
            self.bonus_bits,
            self.dampen_bits,
            self.flags.join(","),
            self.fired.join(";")
        );
        // The directive field is APPENDED ONLY WHEN NON-EMPTY, on purpose: a pack with no `set`
        // serialises exactly as it did before directives existed, so the committed reference
        // digests of every pre-existing config stay byte-identical and keep protecting what they
        // were written to protect. A pack that does use `set` gets a strictly longer line.
        if self.directives.is_empty() {
            head
        } else {
            format!("{head}:{}", self.directives.join(","))
        }
    }
}

/// FNV-1a over the concatenated fingerprint lines of a full replay: a compact digest that changes
/// iff any per-tick outcome (score, flags, fired rules, or their provenance) changes. Used by the
/// golden test to assert an optimisation reproduces the reference behaviour bit for bit.
pub fn digest_of(fps: &[Fingerprint]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for fp in fps {
        mix(fp.line().as_bytes());
        mix(b"\n");
    }
    h
}

/// Replays a whole stream through `pack` with a rolling window of size `w`, one evaluation per
/// tick, collecting the per-tick fingerprint. This is the replay the golden test locks down.
pub fn run_stream(pack: &CompiledPack, stream: &[Snapshot], w: usize) -> Vec<Fingerprint> {
    (0..stream.len())
        .map(|i| {
            let ctx = ctx_at(stream, i, w);
            let out = pack.evaluate(&ctx);
            Fingerprint::of(pack, &ctx, &out)
        })
        .collect()
}

/// The THROUGHPUT primitive: replays the whole stream (rolling window `w`) and returns a checksum
/// of the outcomes so the optimiser cannot elide the work. One call does `stream.len()` evaluations,
/// giving a millisecond-scale, low-noise measurement whose criterion `Throughput::Elements(len)`
/// reads directly as ticks (events) per second - the CEP-style metric, not a single-call time.
pub fn replay(pack: &CompiledPack, stream: &[Snapshot], w: usize) -> u64 {
    let mut sink = 0u64;
    for i in 0..stream.len() {
        let out = pack.evaluate(&ctx_at(stream, i, w));
        sink = sink
            .wrapping_add(out.fired.len() as u64)
            .wrapping_add(out.flags.len() as u64)
            .wrapping_add(out.bonus.to_bits());
    }
    sink
}

/// Per-tick evaluation latencies in nanoseconds over a full replay, for CEP-style p50/p99/p99.9
/// reporting (see the `latency` example). NOTE: an `Instant::now()` read is itself ~15-30 ns, so
/// per-tick timing is only meaningful when the per-tick work sits comfortably above that (R >= ~100,
/// or the temporal path). For tiny/cheap packs, read the aggregate [`replay`] throughput instead.
pub fn latencies_ns(pack: &CompiledPack, stream: &[Snapshot], w: usize) -> Vec<u64> {
    use std::time::Instant;
    let mut out = Vec::with_capacity(stream.len());
    let mut sink = 0u64;
    for i in 0..stream.len() {
        let ctx = ctx_at(stream, i, w);
        let t = Instant::now();
        let o = pack.evaluate(&ctx);
        out.push(t.elapsed().as_nanos() as u64);
        sink = sink.wrapping_add(o.fired.len() as u64);
    }
    std::hint::black_box(sink);
    out
}

/// A bit-exact view of a stream, for asserting two seeds/reruns produced the same data.
pub fn stream_bits(stream: &[Snapshot]) -> Vec<(i64, Vec<u64>, bool)> {
    stream
        .iter()
        .map(|s| {
            (
                s.seconds,
                s.markers.iter().map(|v| v.to_bits()).collect(),
                s.drift_rising,
            )
        })
        .collect()
}
