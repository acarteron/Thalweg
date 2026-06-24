//! Compilation and evaluation. A resolved [`Program`] compiles to a [`CompiledPack`]: rules
//! that are a single marker threshold with an `add` effect become [`SimpleRule`]s (the existing
//! fast path, the data already in `RulePack`); everything else (booleans, `not`, windows, group
//! aggregators, population quantiles, `dampen`, `flag`) becomes a [`CompiledRule`] evaluated by
//! the tree-walker over an [`EvalCtx`]. The two together reproduce, and generalise, the
//! hand-written rule packs.
//!
//! Effect composition order per tick (load-bearing - a dampener must apply AFTER the bonus, to
//! match the hard-coded corroboration gate):
//!   1. sum all fired `Add` bonuses, cap at [`CompiledPack::bonus_cap`];
//!   2. the caller forms `raw = min(100, base*100 + bonus)` (base = weighted marker sum);
//!   3. multiply by the product of all fired `Dampen` factors;
//!   4. EMA-smooth, then band.
//!
//! [`Outcome`] returns the bonus and the dampen product so the caller composes steps 2-4. A
//! `Flag` does not touch the score; it appears in [`Outcome::flags`].

use super::ast::*;

/// One tick's already-computed marker values, plus the bits the windowed/drift/quantile
/// predicates need. Built by the domain from its indicator vector and history.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Seconds since the epoch for this tick (used by `Span::Seconds` windows).
    pub seconds: i64,
    /// Marker values indexed exactly as the registry indexes them.
    pub markers: Vec<f64>,
    /// Whether the drift detector was signalling at this tick.
    pub drift_rising: bool,
}

/// What the evaluator reads. Every method names a value the engine already has; the DSL never
/// recomputes anything. The window methods default to empty / no-history so a domain that does
/// not use windowed rules need not implement them.
pub trait EvalCtx {
    /// Today's / this event's value for marker `idx`.
    fn marker(&self, idx: usize) -> f64;
    /// The Page-Hinkley drift state for the current tick.
    fn drift_rising(&self) -> bool {
        false
    }
    /// The calibrated population quantile `q` for marker `idx` (an unlabelled-data table).
    fn quantile(&self, _idx: usize, _q: f64) -> f64 {
        f64::INFINITY
    }
    /// Recent ticks (most recent last), for [`Condition::Windowed`].
    fn window(&self) -> &[Snapshot] {
        &[]
    }
    /// Seconds since the epoch for the current tick (for `Span::Seconds` windows).
    fn now_seconds(&self) -> i64 {
        0
    }
    /// A channel's banded score (for `score >= N` predicates). 0 unless the domain supplies it.
    fn score(&self) -> f64 {
        0.0
    }
    /// The population quantile `q` of the score (for `score above population quantile Q`).
    fn score_quantile(&self, _q: f64) -> f64 {
        f64::INFINITY
    }
}

/// A rule that is a single marker threshold with an `add` effect: the fast path, identical in
/// shape to the entries the hand-written `RulePack` already holds.
#[derive(Clone, Debug, PartialEq)]
pub struct SimpleRule {
    pub id: String,
    pub marker: usize,
    pub threshold: f64,
    pub bonus: f64,
    pub reason: String,
}

/// Any rule the fast path cannot express: a boolean / windowed / aggregating condition, or a
/// `dampen`/`flag` effect. Walked by [`eval_condition`].
#[derive(Clone, Debug)]
pub struct CompiledRule {
    pub id: String,
    pub when: Condition<Resolved>,
    pub then: Effect,
    pub because: String,
}

/// The result of compiling a program: the simple fast-path rules, the compiled rules, the cap.
#[derive(Clone, Debug)]
pub struct CompiledPack {
    pub simple: Vec<SimpleRule>,
    pub compiled: Vec<CompiledRule>,
    pub bonus_cap: f64,
}

/// A fired rule's contribution (for explanation/provenance).
#[derive(Clone, Debug, PartialEq)]
pub struct Fired {
    pub id: String,
    pub reason: String,
}

/// The combined effect of a pack on one tick.
#[derive(Clone, Debug)]
pub struct Outcome {
    /// The capped sum of all fired `Add` bonuses.
    pub bonus: f64,
    /// The product of all fired `Dampen` factors (1.0 if none fired).
    pub dampen: f64,
    /// Every rule that fired (simple and compiled), in declaration order.
    pub fired: Vec<Fired>,
    /// Channel/label names from fired `flag` effects.
    pub flags: Vec<String>,
}

/// Splits a resolved program into the fast path and the tree-walked path.
pub fn compile(prog: &Program<Resolved>) -> CompiledPack {
    let mut simple = Vec::new();
    let mut compiled = Vec::new();
    for r in &prog.rules {
        match (&r.when, &r.then) {
            (Condition::Pred(Predicate::Marker { marker, cmp }), Effect::Add(bonus)) => {
                simple.push(SimpleRule {
                    id: r.id.clone(),
                    marker: *marker,
                    threshold: cmp.threshold(),
                    bonus: *bonus,
                    reason: r.because.clone(),
                });
            }
            _ => compiled.push(CompiledRule {
                id: r.id.clone(),
                when: r.when.clone(),
                then: r.then.clone(),
                because: r.because.clone(),
            }),
        }
    }
    CompiledPack {
        simple,
        compiled,
        bonus_cap: prog.bonus_cap,
    }
}

impl CompiledPack {
    /// Evaluates the pack against `ctx`, applying the effect-composition order documented above.
    pub fn evaluate(&self, ctx: &dyn EvalCtx) -> Outcome {
        let mut bonus = 0.0;
        let mut dampen = 1.0;
        let mut fired = Vec::new();
        let mut flags = Vec::new();

        for r in &self.simple {
            if ctx.marker(r.marker) >= r.threshold {
                bonus += r.bonus;
                fired.push(Fired {
                    id: r.id.clone(),
                    reason: r.reason.clone(),
                });
            }
        }
        for r in &self.compiled {
            if eval_condition(&r.when, ctx) {
                match &r.then {
                    Effect::Add(n) => bonus += n,
                    Effect::Dampen(f) => dampen *= f,
                    Effect::Flag(t) => flags.push(t.clone()),
                }
                fired.push(Fired {
                    id: r.id.clone(),
                    reason: r.because.clone(),
                });
            }
        }

        Outcome {
            bonus: bonus.min(self.bonus_cap),
            dampen,
            fired,
            flags,
        }
    }
}

/// Walks a resolved condition against `ctx`. Reads only already-computed values.
pub fn eval_condition(c: &Condition<Resolved>, ctx: &dyn EvalCtx) -> bool {
    match c {
        Condition::All(v) => v.iter().all(|c| eval_condition(c, ctx)),
        Condition::Any(v) => v.iter().any(|c| eval_condition(c, ctx)),
        Condition::Not(inner) => !eval_condition(inner, ctx),
        Condition::Pred(p) => eval_predicate(p, ctx),
        Condition::Windowed { inner, span } => eval_windowed(inner, *span, ctx),
    }
}

fn eval_predicate(p: &Predicate<Resolved>, ctx: &dyn EvalCtx) -> bool {
    match p {
        Predicate::Marker { marker, cmp } => ctx.marker(*marker) >= cmp.threshold(),
        Predicate::AnyHigh(idxs) => idxs.iter().any(|&i| ctx.marker(i) >= 0.35),
        Predicate::AllHigh(idxs) => !idxs.is_empty() && idxs.iter().all(|&i| ctx.marker(i) >= 0.35),
        Predicate::NoneHigh(idxs) => idxs.iter().all(|&i| ctx.marker(i) < 0.35),
        Predicate::DriftRising => ctx.drift_rising(),
        Predicate::AbovePopQuantile { marker, q } => {
            ctx.marker(*marker) > ctx.quantile(*marker, *q)
        }
        Predicate::ScoreAtLeast(t) => ctx.score() >= *t,
        Predicate::ScoreAbovePopQuantile(q) => ctx.score() > ctx.score_quantile(*q),
    }
}

/// A [`Snapshot`]-scoped view: marker/drift reads come from the snapshot, the rest delegates to
/// the parent context. Lets [`eval_condition`] re-run an inner condition over a past tick.
struct SnapCtx<'a> {
    snap: &'a Snapshot,
    parent: &'a dyn EvalCtx,
}

impl EvalCtx for SnapCtx<'_> {
    fn marker(&self, idx: usize) -> f64 {
        self.snap.markers.get(idx).copied().unwrap_or(0.0)
    }
    fn drift_rising(&self) -> bool {
        self.snap.drift_rising
    }
    fn quantile(&self, idx: usize, q: f64) -> f64 {
        self.parent.quantile(idx, q)
    }
    fn now_seconds(&self) -> i64 {
        self.snap.seconds
    }
    fn score(&self) -> f64 {
        self.parent.score()
    }
    fn score_quantile(&self, q: f64) -> f64 {
        self.parent.score_quantile(q)
    }
}

/// `inner` must hold across the ticks the span covers: the last N consecutive ticks for
/// `Events`/`Days`, every tick within the duration for `Seconds`. Reuses the sustained
/// mechanism. With too little history to fill an `Events`/`Days` window, the condition is false.
fn eval_windowed(inner: &Condition<Resolved>, span: Span, ctx: &dyn EvalCtx) -> bool {
    let window = ctx.window();
    match span {
        Span::Events(k) | Span::Days(k) => {
            let k = k as usize;
            if k == 0 {
                return true;
            }
            if window.len() < k {
                return false;
            }
            window
                .iter()
                .rev()
                .take(k)
                .all(|snap| eval_condition(inner, &SnapCtx { snap, parent: ctx }))
        }
        Span::Seconds(s) => {
            let cutoff = ctx.now_seconds() - s as i64;
            let covered: Vec<&Snapshot> = window
                .iter()
                .filter(|snap| snap.seconds >= cutoff)
                .collect();
            !covered.is_empty()
                && covered
                    .iter()
                    .all(|snap| eval_condition(inner, &SnapCtx { snap, parent: ctx }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::{parser::parse, resolve::*};

    struct Toy {
        markers: Vec<f64>,
        window: Vec<Snapshot>,
        drift: bool,
        score: f64,
    }
    impl Default for Toy {
        fn default() -> Self {
            Toy {
                markers: vec![0.0, 0.0, 0.0],
                window: Vec::new(),
                drift: false,
                score: 0.0,
            }
        }
    }
    impl EvalCtx for Toy {
        fn marker(&self, idx: usize) -> f64 {
            self.markers.get(idx).copied().unwrap_or(0.0)
        }
        fn drift_rising(&self) -> bool {
            self.drift
        }
        fn window(&self) -> &[Snapshot] {
            &self.window
        }
        fn score(&self) -> f64 {
            self.score
        }
    }
    struct Reg;
    impl IndicatorRegistry for Reg {
        fn marker_index(&self, name: &str) -> Option<usize> {
            match name {
                "a" => Some(0),
                "b" => Some(1),
                "c" => Some(2),
                _ => None,
            }
        }
        fn marker_count(&self) -> usize {
            3
        }
    }

    fn pack(src: &str) -> CompiledPack {
        compile(&resolve(&parse(src).unwrap(), &Reg).unwrap())
    }

    #[test]
    fn single_threshold_add_becomes_a_simple_rule() {
        let p = pack("rule r:\n when a above 0.7\n then add 9 points\n because \"x\"\n");
        assert_eq!(p.simple.len(), 1);
        assert!(p.compiled.is_empty());
        assert_eq!(p.simple[0].threshold, 0.7);
        assert_eq!(p.simple[0].bonus, 9.0);
    }

    #[test]
    fn compound_rule_fires_and_caps_bonus() {
        let p = pack(
            "bonus cap 10\n\
             rule s:\n when a above 0.5\n then add 8 points\n because \"a\"\n\
             rule t:\n when a above 0.4 and b above 0.4\n then add 8 points\n because \"both\"\n",
        );
        assert_eq!(p.simple.len(), 1);
        assert_eq!(p.compiled.len(), 1);
        let mut ctx = Toy::default();
        ctx.markers = vec![0.9, 0.9, 0.0];
        let out = p.evaluate(&ctx);
        // 8 (simple) + 8 (compound) = 16, capped to 10.
        assert_eq!(out.bonus, 10.0);
        assert_eq!(out.fired.len(), 2);
    }

    #[test]
    fn dampen_applies_separately_from_bonus() {
        let p = pack(
            "rule d:\n when any of g is high and none of t is high\n then dampen by 0.7\n because \"level only\"\n\
             group g = [a, b]\ngroup t = [c]\n",
        );
        let mut ctx = Toy::default();
        ctx.markers = vec![0.8, 0.0, 0.1]; // a high (level), c low (trajectory) -> level only
        let out = p.evaluate(&ctx);
        assert_eq!(out.dampen, 0.7);
        // A trajectory marker present -> not damped.
        ctx.markers = vec![0.8, 0.0, 0.8];
        assert_eq!(p.evaluate(&ctx).dampen, 1.0);
    }

    #[test]
    fn windowed_requires_the_condition_across_the_window() {
        let p = pack(
            "rule w:\n when a high sustained over 3 days\n then add 5 points\n because \"x\"\n",
        );
        let mut ctx = Toy::default();
        let snap = |a: f64| Snapshot {
            seconds: 0,
            markers: vec![a, 0.0, 0.0],
            drift_rising: false,
        };
        // Only two qualifying ticks: window not satisfied.
        ctx.window = vec![snap(0.1), snap(0.5), snap(0.5)];
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        // Three consecutive qualifying ticks: satisfied.
        ctx.window = vec![snap(0.5), snap(0.5), snap(0.5)];
        assert_eq!(p.evaluate(&ctx).bonus, 5.0);
    }

    #[test]
    fn drift_rising_and_score_predicates() {
        let p = pack("rule r:\n when drift rising\n then add 2 points\n because \"x\"\n");
        let mut ctx = Toy::default();
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        ctx.drift = true;
        assert_eq!(p.evaluate(&ctx).bonus, 2.0);
    }
}
