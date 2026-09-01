//! The determinism gate (plan section 8): evaluation must be a PURE function of `(pack, window)`.
//! The same seed must produce the same stream, and the same stream through the same pack must
//! produce a bit-identical `Fingerprint` sequence - across reruns and across independent
//! re-seedings. This is what protects replay/backtest determinism, and it is the invariant every
//! optimisation on the roadmap (O1..O7) must preserve.
//!
//! At this baseline there is only one evaluation path, so what is lockable TODAY is purity /
//! reproducibility. When an optimisation lands, the pattern extends to `assert_eq!(optimised,
//! reference)`: capture the fingerprint sequence from `main` (an archived baseline), then assert
//! the optimised path reproduces it. The `Fingerprint` comparison (bonus/dampen as raw bits, fired
//! and flag sequences in order) is exactly the bit-for-bit check O4/O6/O7 need for float-reduction
//! ordering and O3 needs for the filtered rule set.

#[path = "../benches/bench_gen.rs"]
mod bench_gen;

use std::fs;
use std::path::PathBuf;

use bench_gen::{Dist, RuleKind, compile, digest_of, gen_stream, run_stream, stream_bits};

/// The corpus x dataset matrix, kept small so the test is fast. Each row:
/// `(kind, R, K, sel, W, dist, seed)`. Composed rows keep `K >= 8` so the group and the extra
/// windowed marker always resolve.
fn matrix() -> Vec<(RuleKind, usize, usize, f64, u32, Dist, u64)> {
    let mut rows = Vec::new();
    // `Directive` is LAST on purpose: its rows serialise after every pre-existing one, so
    // extending the gate appends to the reference file instead of reordering it - the diff a
    // reviewer reads is then strictly additive.
    for &(kind, sel) in &[
        (RuleKind::Simple, 0.5),
        (RuleKind::Temporal, 0.0),
        (RuleKind::Composed, 0.5),
        (RuleKind::Mixed, 0.5),
        (RuleKind::Directive, 0.5),
    ] {
        for &k in &[8usize, 64] {
            for &w in &[8u32, 32] {
                for &dist in &[Dist::Uniform, Dist::Bursty, Dist::Sparse] {
                    rows.push((kind, 64, k, sel, w, dist, 0xA11CE ^ (k as u64) ^ (w as u64)));
                }
            }
        }
    }
    rows
}

#[test]
fn stream_generation_is_reproducible() {
    // Same seed -> identical bytes; a different seed -> different bytes (the RNG actually varies).
    let a = gen_stream(16, 200, Dist::Bursty, 42);
    let b = gen_stream(16, 200, Dist::Bursty, 42);
    let c = gen_stream(16, 200, Dist::Bursty, 43);
    assert_eq!(stream_bits(&a), stream_bits(&b), "same seed must reproduce");
    assert_ne!(stream_bits(&a), stream_bits(&c), "different seed must vary");
}

#[test]
fn evaluation_is_deterministic_across_reruns() {
    for (kind, r, k, sel, w, dist, seed) in matrix() {
        let pack = compile(kind, r, k, sel, w);
        // Two independently generated streams from the same seed: identical input...
        let s1 = gen_stream(k, 300, dist, seed);
        let s2 = gen_stream(k, 300, dist, seed);
        assert_eq!(stream_bits(&s1), stream_bits(&s2));
        // ...must yield an identical fingerprint sequence through the same pack.
        let f1 = run_stream(&pack, &s1, w as usize);
        let f2 = run_stream(&pack, &s2, w as usize);
        assert_eq!(
            f1, f2,
            "non-deterministic evaluation for {kind:?} R={r} K={k} sel={sel} W={w} dist={dist:?}"
        );
    }
}

#[test]
fn seeded_fuzz_evaluation_is_deterministic() {
    // A hand-rolled seeded fuzz (no proptest dependency yet): many random configurations, each
    // evaluated twice, must agree. Migrating this to proptest with shrinking is a follow-up.
    let kinds = [
        RuleKind::Simple,
        RuleKind::Temporal,
        RuleKind::Composed,
        RuleKind::Mixed,
    ];
    let dists = [Dist::Const, Dist::Uniform, Dist::Bursty, Dist::Sparse];
    for seed in 0u64..200 {
        let kind = kinds[(seed % 4) as usize];
        let dist = dists[((seed / 4) % 4) as usize];
        let k = 8 + (seed % 25) as usize; // 8..=32, always >= 8 for Composed
        let r = 1 + (seed % 40) as usize;
        let w = 1 + (seed % 16) as usize;
        let sel = (seed % 5) as f64 * 0.25; // 0.0, 0.25, 0.5, 0.75, 1.0
        let pack = compile(kind, r, k, sel, w as u32);
        let stream = gen_stream(k, 120, dist, seed.wrapping_mul(0x9E37_79B9));
        let a = run_stream(&pack, &stream, w);
        let b = run_stream(&pack, &stream, w);
        assert_eq!(
            a, b,
            "fuzz seed {seed}: {kind:?} R={r} K={k} sel={sel} W={w} dist={dist:?} not deterministic"
        );
    }
}

// ---- opt == ref gate (plan section 8) -----------------------------------------------------------

fn label(kind: RuleKind, r: usize, k: usize, sel: f64, w: u32, dist: Dist) -> String {
    format!("{kind:?}/R{r}/K{k}/sel{sel}/W{w}/{dist:?}")
}

/// Per-config digest of the full replay, over the matrix.
fn current_digests() -> Vec<(String, u64)> {
    matrix()
        .into_iter()
        .map(|(kind, r, k, sel, w, dist, seed)| {
            let pack = compile(kind, r, k, sel, w);
            let stream = gen_stream(k, 300, dist, seed);
            let d = digest_of(&run_stream(&pack, &stream, w as usize));
            (label(kind, r, k, sel, w, dist), d)
        })
        .collect()
}

fn serialize(digests: &[(String, u64)]) -> String {
    let mut s = String::new();
    for (l, h) in digests {
        s.push_str(&format!("{l}\t{h}\n"));
    }
    s
}

fn reference_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/testdata/reference_digests.txt")
}

/// The opt == ref gate: every matrix config's full replay must reproduce a committed reference
/// digest bit for bit (scores, flags, fired rules AND their provenance - see `Fingerprint`). This
/// is what every optimisation (O1..O7) must pass. Bootstraps the file on first run. If a divergence
/// is INTENTIONAL (behaviour legitimately changed), delete the file, re-run to regenerate, commit.
#[test]
fn evaluation_matches_reference_digest() {
    let cur = serialize(&current_digests());
    let path = reference_path();
    match fs::read_to_string(&path) {
        Ok(reference) => assert_eq!(
            cur.trim(),
            reference.trim(),
            "evaluation diverged from the reference digest ({}). If intentional, delete it and \
             re-run to regenerate.",
            path.display()
        ),
        Err(_) => {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, &cur).unwrap();
            eprintln!("wrote initial reference digest to {}", path.display());
        }
    }
}
