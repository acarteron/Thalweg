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
    pub when: Trigger<Resolved>,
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
            (
                Trigger::Level(Condition::Pred(Predicate::Marker { marker, cmp })),
                Effect::Add(bonus),
            ) => {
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
            if eval_trigger(&r.when, ctx) {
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

/// Evaluates a rule's trigger: a level condition (fires WHILE it holds) or a Maloya event
/// expression (fires on the INSTANT it fires).
pub fn eval_trigger(t: &Trigger<Resolved>, ctx: &dyn EvalCtx) -> bool {
    match t {
        Trigger::Level(c) => eval_condition(c, ctx),
        Trigger::Event(e) => eval_event(e, ctx),
    }
}

/// Evaluates a Maloya event expression against `ctx` (over the snapshot window).
pub fn eval_event(e: &EventExpr<Resolved>, ctx: &dyn EvalCtx) -> bool {
    match e {
        EventExpr::Becomes(state) => eval_becomes(state, ctx),
        EventExpr::Occurs { event, state } => eval_occurs(event, state, ctx),
    }
}

/// Walks a resolved (level) condition against `ctx`. Reads only already-computed values.
pub fn eval_condition(c: &Condition<Resolved>, ctx: &dyn EvalCtx) -> bool {
    match c {
        Condition::All(v) => v.iter().all(|c| eval_condition(c, ctx)),
        Condition::Any(v) => v.iter().any(|c| eval_condition(c, ctx)),
        Condition::Not(inner) => !eval_condition(inner, ctx),
        Condition::Pred(p) => eval_predicate(p, ctx),
        Condition::Windowed { inner, span } => eval_windowed(inner, *span, ctx),
    }
}

/// A window-PREFIX view: evaluates a condition as-of tick `t`, so temporal sub-conditions
/// ([`Condition::Windowed`], [`Condition::Becomes`], [`Condition::Occurs`]) see only the history
/// up to that tick (`w[..=t]`) and read markers/drift from `w[t]`. This is what lets `becomes` and
/// `occurs` be evaluated at an ARBITRARY past tick of the run, not just "now".
struct PrefixCtx<'a> {
    w: &'a [Snapshot],
    t: usize,
    parent: &'a dyn EvalCtx,
}

impl EvalCtx for PrefixCtx<'_> {
    fn marker(&self, idx: usize) -> f64 {
        self.w[self.t].markers.get(idx).copied().unwrap_or(0.0)
    }
    fn drift_rising(&self) -> bool {
        self.w[self.t].drift_rising
    }
    fn quantile(&self, idx: usize, q: f64) -> f64 {
        self.parent.quantile(idx, q)
    }
    fn window(&self) -> &[Snapshot] {
        &self.w[..=self.t]
    }
    fn now_seconds(&self) -> i64 {
        self.w[self.t].seconds
    }
    fn score(&self) -> f64 {
        self.parent.score()
    }
    fn score_quantile(&self, q: f64) -> f64 {
        self.parent.score_quantile(q)
    }
}

/// Evaluates a STATE as-of tick `t` of window `w` (see [`PrefixCtx`]): does its level condition hold?
fn eval_state_at(s: &StateExpr<Resolved>, w: &[Snapshot], t: usize, parent: &dyn EvalCtx) -> bool {
    eval_condition(&s.cond, &PrefixCtx { w, t, parent })
}

/// Evaluates an EVENT as-of tick `t` of window `w`: does it fire at that tick?
fn eval_event_at(e: &EventExpr<Resolved>, w: &[Snapshot], t: usize, parent: &dyn EvalCtx) -> bool {
    eval_event(e, &PrefixCtx { w, t, parent })
}

/// `becomes state`: the rising edge. True iff `state` holds at the current tick (the last snapshot)
/// and did NOT hold at the previous tick. With a single snapshot (no predecessor) a holding `state`
/// counts as an edge (undefined -> true). Empty window -> false. The window is most-recent-last, as
/// the domain builds it (the current tick is its last entry, matching `eval_windowed`).
fn eval_becomes(state: &StateExpr<Resolved>, ctx: &dyn EvalCtx) -> bool {
    let w = ctx.window();
    let Some(now) = w.len().checked_sub(1) else {
        return false;
    };
    let holds_now = eval_state_at(state, w, now, ctx);
    let holds_prev = now > 0 && eval_state_at(state, w, now - 1, ctx);
    holds_now && !holds_prev
}

/// `event occurs while state`: fires on the FIRST tick, within the current contiguous run of
/// `state`, at which `event` fires (cf. the thesis `Occurs(e, s)`). Requires: `state` holds now,
/// `event` fires now, and `event` did NOT fire at any earlier tick of the current `state` run.
fn eval_occurs(
    event: &EventExpr<Resolved>,
    state: &StateExpr<Resolved>,
    ctx: &dyn EvalCtx,
) -> bool {
    let w = ctx.window();
    let Some(now) = w.len().checked_sub(1) else {
        return false;
    };
    if !eval_state_at(state, w, now, ctx) || !eval_event_at(event, w, now, ctx) {
        return false;
    }
    // Walk back over the maximal run of `state` ending at `now`; if `event` already fired earlier
    // in that run, `now` is not the first occurrence.
    let mut i = now;
    while i > 0 && eval_state_at(state, w, i - 1, ctx) {
        i -= 1;
        if eval_event_at(event, w, i, ctx) {
            return false;
        }
    }
    true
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
        let ctx = Toy {
            markers: vec![0.9, 0.9, 0.0],
            ..Default::default()
        };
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
        let mut ctx = Toy {
            markers: vec![0.8, 0.0, 0.1], // a high (level), c low (trajectory) -> level only
            ..Default::default()
        };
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

    /// A snapshot with markers `a`, `b`, `c` (indices 0, 1, 2).
    fn snap3(a: f64, b: f64, c: f64) -> Snapshot {
        Snapshot {
            seconds: 0,
            markers: vec![a, b, c],
            drift_rising: false,
        }
    }

    #[test]
    fn becomes_fires_only_on_the_rising_edge() {
        let p = pack("rule e:\n when becomes a high\n then add 3 points\n because \"edge\"\n");
        // low -> high: rising edge, fires.
        let mut ctx = Toy {
            window: vec![snap3(0.1, 0.0, 0.0), snap3(0.9, 0.0, 0.0)],
            ..Default::default()
        };
        assert_eq!(p.evaluate(&ctx).bonus, 3.0);
        // high -> high: no edge.
        ctx.window = vec![snap3(0.9, 0.0, 0.0), snap3(0.9, 0.0, 0.0)];
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        // low -> low: no edge.
        ctx.window = vec![snap3(0.1, 0.0, 0.0), snap3(0.1, 0.0, 0.0)];
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        // first ever observation already high: undefined -> true counts as an edge.
        ctx.window = vec![snap3(0.9, 0.0, 0.0)];
        assert_eq!(p.evaluate(&ctx).bonus, 3.0);
        // empty window: nothing to compare, no edge.
        ctx.window = vec![];
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    #[test]
    fn occurs_while_fires_on_the_first_event_of_the_state_run() {
        // event = `becomes b high`, state = `a high`. (Cf. the tw-space "gunfire during search".)
        let p = pack(
            "rule o:\n when becomes b high occurs while a high\n then add 5 points\n because \"shot during search\"\n",
        );
        // a-high runs across three ticks; b rises (0->1) at the last tick: first occurrence -> fires.
        let mut ctx = Toy {
            window: vec![
                snap3(0.9, 0.0, 0.0),
                snap3(0.9, 0.0, 0.0),
                snap3(0.9, 0.9, 0.0),
            ],
            ..Default::default()
        };
        assert_eq!(p.evaluate(&ctx).bonus, 5.0);

        // b already rose earlier in the SAME a-run (tick1) then rises again (tick3): not the first.
        ctx.window = vec![
            snap3(0.9, 0.0, 0.0),
            snap3(0.9, 0.9, 0.0),
            snap3(0.9, 0.0, 0.0),
            snap3(0.9, 0.9, 0.0),
        ];
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);

        // the earlier rise was in a PREVIOUS run (a fell in between): new run, fires again.
        ctx.window = vec![
            snap3(0.9, 0.9, 0.0),
            snap3(0.1, 0.0, 0.0),
            snap3(0.9, 0.0, 0.0),
            snap3(0.9, 0.9, 0.0),
        ];
        assert_eq!(p.evaluate(&ctx).bonus, 5.0);

        // state not holding now: no fire even though b rises.
        ctx.window = vec![snap3(0.9, 0.0, 0.0), snap3(0.1, 0.9, 0.0)];
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);

        // event does not fire now (b steady high): no fire.
        ctx.window = vec![snap3(0.9, 0.9, 0.0), snap3(0.9, 0.9, 0.0)];
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }
}
