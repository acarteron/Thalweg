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
//!   2. the caller forms `raw = clamp(base*100 + bonus, 0, 100)` (base = weighted marker sum)
//!      and EMA-smooths it;
//!   3. multiply by the product of all fired `Dampen` factors, clamp to `0..=100`;
//!   4. band.
//!
//! [`Outcome`] returns the bonus and the dampen product so the caller composes steps 2-4, with
//! `tw_core::fuse_parts` then `tw_core::Fused::scale` (the same formula `fuse` uses). A
//! `Flag` does not touch the score; it appears in [`Outcome::flags`].

use super::ast::*;
use core::cell::RefCell;
use core::num::NonZeroU32;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, DefaultHasher};

/// One tick's already-computed marker values, plus the bits the windowed/drift/quantile
/// predicates need. Built by the domain from its indicator vector and history.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// The host's timestamp for this tick, in the pack's [`Timebase`] units (used by
    /// `Span::Units` windows and by every temporal bound).
    pub seconds: i64,
    /// Marker values indexed exactly as the registry indexes them.
    pub markers: Vec<f64>,
    /// Whether the drift detector was signalling at this tick.
    pub drift_rising: bool,
    /// For each `occurs while` and `no .. during` of the pack, whether its event has fired in the
    /// state's current run, up to and including this tick ([`CompiledPack::fired_in_run`]). It is
    /// what a run longer than the retained window needs: the event may have left the window while
    /// the state it fired in goes on. Empty for a host that does not record it: the evaluator then
    /// reads the window alone, and forgets such an event.
    pub fired_in_run: Vec<bool>,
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
    /// The host's timestamp for the current tick, in the pack's [`Timebase`] units.
    fn now_seconds(&self) -> i64 {
        0
    }
    /// Whether [`EvalCtx::window`] holds the subject's WHOLE history, nothing having been trimmed
    /// before its oldest tick. It decides whether a state already on at the oldest tick is an edge
    /// there (the rule is stated once, at `eval_becomes`): with the whole history in view that
    /// tick is the first observation, hence an edge; with a trimmed window it cannot be told from
    /// a state that was on before the window, and reading it as an edge made it rise again on
    /// every tick.
    ///
    /// `true` by default, which is what every operator assumed before this method existed. A host
    /// that caps or trims its window MUST override it (`tw-markers`: its tick count against the
    /// window length), or every `becomes` of a plateau older than the window fires again at the
    /// window's edge once the real edge has slid out, and the gaps, overlaps and absences built on
    /// it are wrong.
    fn window_is_complete(&self) -> bool {
        true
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
    /// `for <duration>` ([`Rule::hold`]): how long, in timebase units, an event rule keeps firing
    /// after its event.
    pub hold: Option<u32>,
    pub because: String,
}

/// The result of compiling a program: the simple fast-path rules, the compiled rules, the cap.
#[derive(Clone, Debug)]
pub struct CompiledPack {
    pub simple: Vec<SimpleRule>,
    pub compiled: Vec<CompiledRule>,
    pub bonus_cap: f64,
    /// The unit every temporal quantity in this pack is expressed in (the `timebase` directive).
    /// Carried so a HOST can check that what it stamps its events with is what the pack was
    /// written against, and so provenance renders in the unit the author wrote.
    pub timebase: Timebase,
    /// Marker names by index (see [`crate::ast::Program::marker_names`]), used only to render
    /// provenance. Carried from the resolver so [`CompiledPack::explain`] can name what matched.
    pub marker_names: Vec<String>,
    /// The value set of each categorical marker (see
    /// [`crate::ast::Program::marker_values`]), used only to render provenance: a witness
    /// reads `state is engaged`, not the code.
    pub marker_values: Vec<Vec<String>>,
    /// What the pack declares that [`compile`] validated but [`CompiledPack::evaluate`] does not
    /// act on (see [`CompileWarning`]). Empty for a pack whose every statement takes effect.
    pub warnings: Vec<CompileWarning>,
    /// How many `occurs while` and `no .. during` the compiled rules hold.
    runs: usize,
}

/// A statement that compiled clean but has no runtime effect in this build.
///
/// Channels and the alert are parsed and resolved (weights, ids, conditions are all checked) but
/// the evaluator does not run them: the live channel split still lives in the domain code (see the
/// implementation status in `docs/rules-dsl.md`). Not an error, because the reference packs carry
/// channels as forward-looking sketches; surfaced so a host that authors a channel can see that it
/// does nothing yet instead of finding out in production.
#[derive(Clone, Debug, PartialEq)]
pub enum CompileWarning {
    /// Channel `id` is validated but not evaluated.
    ChannelNotEvaluated(String),
    /// The `alert` directive is validated but not evaluated.
    AlertNotEvaluated,
}

impl core::fmt::Display for CompileWarning {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            CompileWarning::ChannelNotEvaluated(c) => {
                write!(f, "channel '{c}' is validated but not evaluated")
            }
            CompileWarning::AlertNotEvaluated => write!(f, "alert is validated but not evaluated"),
        }
    }
}

/// What the provenance renderers need to turn a compiled rule back into words: the pack's own
/// vocabulary. Bundled rather than passed as two arguments because it is threaded through every
/// renderer, and because these two are the same kind of thing - compile-time data whose only job is
/// to keep an internal representation out of the one output meant to be read.
///
/// It also carries the context the rule fired against, so a quantified `any` can say WHICH members
/// matched at the tick being explained (`... (matched d3.state)`), not only which it ranges over.
#[derive(Clone, Copy)]
struct Vocab<'a> {
    names: &'a [String],
    values: &'a [Vec<String>],
    timebase: Timebase,
    ctx: &'a dyn EvalCtx,
}

/// WHY a rule fired, one level below the rule's `reason`: the matched operand/branch path and the
/// tick it fired at. For a plain level rule this is the condition rendered; for the temporal layer
/// it names the branch of an `or`/`and` that fired and the operator structure. Rebuilt on demand by
/// [`CompiledPack::explain`], only when a caller actually wants provenance, so evaluation never
/// renders it (O1).
#[derive(Clone, Debug, PartialEq)]
pub struct Witness {
    /// A compact render of the matched (sub-)expression, e.g. `or#1(becomes under-fire>=0.35)`.
    /// Markers are named from the pack's own vocabulary (see [`CompiledPack::marker_names`]).
    pub detail: String,
    /// The current tick's timestamp (seconds), or `None` if the domain keeps no window.
    pub at_seconds: Option<i64>,
}

/// Identifies which rule of a [`CompiledPack`] fired: an index into `simple` or `compiled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleRef {
    Simple(usize),
    Compiled(usize),
}

/// A fired rule, recorded as just its [`RuleRef`] - no owned strings, so recording it costs no
/// allocation (O1). The human-facing provenance (id, reason, witness) is rebuilt on demand via
/// [`CompiledPack::explain`]; a run that never asks for an explanation pays nothing beyond pushing
/// this index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fired {
    pub rule: RuleRef,
}

/// The materialised provenance of a fired rule: its id and reason (borrowed from the pack) plus its
/// [`Witness`] (rendered on demand). Produced by [`CompiledPack::explain`].
#[derive(Clone, Debug, PartialEq)]
pub struct Explanation<'a> {
    pub id: &'a str,
    pub reason: &'a str,
    pub witness: Witness,
}

/// The combined effect of a pack on one tick.
#[derive(Clone, Debug)]
pub struct Outcome {
    /// The capped sum of all fired `Add` bonuses.
    pub bonus: f64,
    /// The product of all fired `Dampen` factors (1.0 if none fired).
    pub dampen: f64,
    /// Every rule that fired (simple then compiled, in declaration order), by reference. Turn a
    /// [`Fired`] into human-facing provenance with [`CompiledPack::explain`].
    pub fired: Vec<Fired>,
    /// Channel/label names from fired `flag` effects.
    pub flags: Vec<String>,
    /// Named numbers from fired `set` effects, in the order their rules fired.
    /// Kept raw rather than folded into a map: the order IS the provenance, and
    /// a rule that fires is a fact worth keeping even when a later one overrides
    /// its name. Read one out with [`Outcome::directive`].
    pub directives: Vec<(String, f64)>,
}

impl Outcome {
    /// The value published for `name` on this tick, or `None` if no fired rule
    /// set it.
    ///
    /// LAST WRITER WINS, in pack declaration order. The alternative - refusing
    /// the second write, or summing - would make a pack's meaning depend on rule
    /// order in a way nobody could read off the page. This way the rule
    /// FURTHEST DOWN the file wins, which is the same convention a reader
    /// already applies to overrides everywhere else.
    pub fn directive(&self, name: &str) -> Option<f64> {
        self.directives
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| *v)
    }
}

/// Splits a resolved program into the fast path and the tree-walked path.
pub fn compile(prog: &Program<Resolved>) -> CompiledPack {
    let mut simple = Vec::new();
    let mut compiled = Vec::new();
    for r in &prog.rules {
        match (&r.when, &r.then) {
            // The fast path is a `>=` threshold; `below` takes the tree-walked path.
            (
                Trigger::Level(Condition::Pred(Predicate::Marker { marker, cmp })),
                Effect::Add(bonus),
            ) if !matches!(cmp, Comparator::Below(_)) && r.hold.is_none() => {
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
                hold: r.hold,
                because: r.because.clone(),
            }),
        }
    }
    let mut warnings: Vec<CompileWarning> = prog
        .channels
        .iter()
        .map(|c| CompileWarning::ChannelNotEvaluated(c.id.clone()))
        .collect();
    if prog.alert.is_some() {
        warnings.push(CompileWarning::AlertNotEvaluated);
    }
    let mut runs = 0;
    for r in &mut compiled {
        if let Trigger::Event(e) = &mut r.when {
            number_runs(e, &mut runs);
        }
    }
    CompiledPack {
        simple,
        compiled,
        bonus_cap: prog.bonus_cap,
        timebase: prog.timebase,
        marker_names: prog.marker_names.clone(),
        marker_values: prog.marker_values.clone(),
        warnings,
        runs,
    }
}

/// Numbers the nodes that remember a run ([`Snapshot::fired_in_run`]), an inner one before the one
/// around it: an outer event is judged from what the inner node remembers of the same tick.
fn number_runs(e: &mut EventExpr<Resolved>, next: &mut usize) {
    match e {
        EventExpr::Occurs { event, run, .. } | EventExpr::Absent { event, run, .. } => {
            number_runs(event, next);
            *run = *next;
            *next += 1;
        }
        EventExpr::During { event, .. } => number_runs(event, next),
        EventExpr::Precedes { first, then, .. } => {
            number_runs(first, next);
            number_runs(then, next);
        }
        EventExpr::Or(v) | EventExpr::And(v) => v.iter_mut().for_each(|e| number_runs(e, next)),
        EventExpr::Becomes(_) | EventExpr::OccursState { .. } | EventExpr::Overlapping { .. } => {}
        EventExpr::BecomesSelected { selector, .. } => match *selector {},
    }
}

/// The nodes [`number_runs`] numbered, in the same order.
fn collect_runs<'a>(e: &'a EventExpr<Resolved>, out: &mut Vec<&'a EventExpr<Resolved>>) {
    match e {
        EventExpr::Occurs { event, .. } | EventExpr::Absent { event, .. } => {
            collect_runs(event, out);
            out.push(e);
        }
        EventExpr::During { event, .. } => collect_runs(event, out),
        EventExpr::Precedes { first, then, .. } => {
            collect_runs(first, out);
            collect_runs(then, out);
        }
        EventExpr::Or(v) | EventExpr::And(v) => v.iter().for_each(|e| collect_runs(e, out)),
        EventExpr::Becomes(_) | EventExpr::OccursState { .. } | EventExpr::Overlapping { .. } => {}
        EventExpr::BecomesSelected { selector, .. } => match *selector {},
    }
}

impl CompiledPack {
    /// Evaluates the pack against `ctx`, applying the effect-composition order documented above.
    ///
    /// Generic over the context type (O2): monomorphised per concrete `C`, so the fast-path
    /// `ctx.marker(...)` is a static, inlinable call rather than a virtual one through `&dyn`. The
    /// compiled/temporal tail still coerces to `&dyn EvalCtx` for the tree-walker (its cost is the
    /// walk, not the dispatch). `explain` stays `&dyn` - it is the cold, provenance-on-demand path.
    pub fn evaluate<C: EvalCtx>(&self, ctx: &C) -> Outcome {
        let mut bonus = 0.0;
        let mut dampen = 1.0;
        let mut fired = Vec::new();
        let mut flags = Vec::new();
        let mut directives = Vec::new();

        // Fast path: record only the rule index on a match - no per-fire string/format! (O1). The
        // id/reason/witness are rebuilt on demand by `explain`.
        for (i, r) in self.simple.iter().enumerate() {
            if ctx.marker(r.marker) >= r.threshold {
                bonus += r.bonus;
                fired.push(Fired {
                    rule: RuleRef::Simple(i),
                });
            }
        }
        for (i, r) in self.compiled.iter().enumerate() {
            let fires = match (&r.when, r.hold) {
                (Trigger::Event(e), Some(hold)) => held_since(e, hold, ctx).is_some(),
                _ => eval_trigger(&r.when, ctx),
            };
            if fires {
                match &r.then {
                    Effect::Add(n) => bonus += n,
                    Effect::Dampen(f) => dampen *= f,
                    Effect::Flag(t) => flags.push(t.clone()),
                    Effect::Set { name, value } => directives.push((name.clone(), *value)),
                }
                fired.push(Fired {
                    rule: RuleRef::Compiled(i),
                });
            }
        }

        Outcome {
            bonus: bonus.min(self.bonus_cap),
            dampen,
            fired,
            flags,
            directives,
        }
    }

    /// The pack's own vocabulary, for the provenance renderers, with the context the rule fired
    /// against (to name the members of an `any` that matched).
    fn vocab<'a>(&'a self, ctx: &'a dyn EvalCtx) -> Vocab<'a> {
        Vocab {
            names: &self.marker_names,
            values: &self.marker_values,
            timebase: self.timebase,
            ctx,
        }
    }

    /// Rebuilds the human-facing provenance of a fired rule ON DEMAND: its id and reason (borrowed
    /// from the pack, no allocation) and its [`Witness`] (rendered here - the one allocation, paid
    /// only when a caller wants an explanation). `ctx` must be the context the rule fired against,
    /// so the witness names the matched branch and tick exactly as an eager render would have.
    pub fn explain(&self, fired: &Fired, ctx: &dyn EvalCtx) -> Explanation<'_> {
        let at = ctx.window().last().map(|s| s.seconds);
        match fired.rule {
            RuleRef::Simple(i) => {
                let r = &self.simple[i];
                Explanation {
                    id: &r.id,
                    reason: &r.reason,
                    witness: Witness {
                        detail: format!(
                            // `{}` is the shortest round-trip form, as in the compiled path:
                            // `{:.2}` would render a threshold of 0.349 as 0.35.
                            "{} >= {}",
                            marker_label(&self.marker_names, r.marker),
                            r.threshold
                        ),
                        at_seconds: at,
                    },
                }
            }
            RuleRef::Compiled(i) => {
                let r = &self.compiled[i];
                // A held rule is explained as of the tick its event fired: that is where its
                // branches matched, and the time worth naming.
                if let (Trigger::Event(e), Some(hold)) = (&r.when, r.hold) {
                    let w = ctx.window();
                    if let Some(t) = held_since(e, hold, ctx) {
                        let past = PrefixCtx { w, t, parent: ctx };
                        return Explanation {
                            id: &r.id,
                            reason: &r.because,
                            witness: Witness {
                                detail: format!(
                                    "{} held {hold}{}",
                                    explain_trigger(&r.when, &past, self.vocab(&past)),
                                    self.timebase.suffix()
                                ),
                                at_seconds: Some(w[t].seconds),
                            },
                        };
                    }
                }
                Explanation {
                    id: &r.id,
                    reason: &r.because,
                    witness: Witness {
                        detail: explain_trigger(&r.when, ctx, self.vocab(ctx)),
                        at_seconds: at,
                    },
                }
            }
        }
    }
}

impl CompiledPack {
    /// What the last tick of `ctx.window()` must remember of the runs in progress, to store in its
    /// [`Snapshot::fired_in_run`]. A host calls it once a tick, after pushing the snapshot and
    /// BEFORE trimming the window (the previous tick carries the memory over), then evaluates.
    ///
    /// Empty when the pack has no `occurs while` nor `no .. during`: nothing to store.
    pub fn fired_in_run(&self, ctx: &dyn EvalCtx) -> Vec<bool> {
        let w = ctx.window();
        let (Some(now), true) = (w.len().checked_sub(1), self.runs > 0) else {
            return Vec::new();
        };
        let mut nodes = Vec::with_capacity(self.runs);
        for r in &self.compiled {
            if let Trigger::Event(e) = &r.when {
                collect_runs(e, &mut nodes);
            }
        }
        let mut tl = Timeline::new(w, ctx);
        for node in nodes {
            let fired = tl.fired_in_run(node, now);
            tl.current.push(fired);
        }
        tl.current
    }

    /// The first rule that tests a population quantile. A host without a calibrated table
    /// ([`EvalCtx::quantile`]) refuses the pack on it: the rule could never fire.
    pub fn rule_on_population_quantile(&self) -> Option<&str> {
        self.compiled
            .iter()
            .find(|r| crate::refs::reads_population_quantile(&r.when))
            .map(|r| r.id.as_str())
    }

    /// The flags the pack can raise (`then flag on <name>`), sorted, each once. A host checks
    /// them against the flags it reads, so a misspelt flag fails at load instead of doing
    /// nothing.
    pub fn flag_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .compiled
            .iter()
            .filter_map(|r| match &r.then {
                Effect::Flag(name) => Some(name.as_str()),
                _ => None,
            })
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// The longest `for <duration>` of the pack, in timebase units: a window must cover it (plus
    /// the one tick before an edge) or a held effect is cut short.
    pub fn max_hold(&self) -> Option<u32> {
        self.compiled.iter().filter_map(|r| r.hold).max()
    }

    /// The furthest back in time any rule of the pack needs the history to reach, in timebase
    /// units: the retained history must cover it (plus the ticks before the cutoff that
    /// `tw-markers` keeps) or the rule can never hold, or lies. Every duration-bearing construct
    /// counts, not only the windows: a duration window (`over the last <duration>`, `at least once
    /// over the last <duration>`), a state's run-length filter (`for at least t` needs a run that
    /// long to be seen; `less than t` needs it to tell a short run from one the window trimmed),
    /// an operator's lower bound (`precedes by t`, `occurs for t while`, `overlapping for t`) and
    /// the rule's own hold (`then ... for t`).
    ///
    /// Constructs that sit one BEHIND the other add up: `(x high over the last 10 seconds) over
    /// the last 10 seconds` judges the inner window as of a tick 10 s back, so it reads 20 s.
    /// Constructs side by side (the branches of `and` / `or`) take the longest. An upper bound
    /// (`within t`) asks for nothing. `None` when nothing reaches back by a duration (a window
    /// counted in ticks or days does not: see [`Self::max_ticks`]). The pack's channels are not
    /// counted: they are not evaluated.
    pub fn max_units_span(&self) -> Option<u64> {
        let units = |leaf: Leaf| match leaf {
            Leaf::Ticks(_) => 0,
            Leaf::Units(u) | Leaf::Hold(u) => u64::from(u),
        };
        self.max_reach(&units).filter(|&u| u > 0)
    }

    /// How many ticks of history, the current one included, the pack needs a host to retain: its
    /// windows counted in `events` or `days`, and the tick before each edge. At least 1.
    ///
    /// Durations count only when the host's cadence is known: `units_per_tick` is then the length
    /// of one tick on the host's axis (`Some(86_400)` for a host that stamps seconds and closes one
    /// tick a day). With `None` they are left out, so the figure is a floor.
    pub fn max_ticks(&self, units_per_tick: Option<NonZeroU32>) -> u64 {
        let ticks = |leaf: Leaf| match (leaf, units_per_tick) {
            (Leaf::Ticks(n), _) => u64::from(n),
            (Leaf::Units(_) | Leaf::Hold(_), None) => 0,
            (Leaf::Units(u), Some(per)) => u64::from(u.div_ceil(per.get())),
            // The hold covers the ticks LESS than its length after the edge.
            (Leaf::Hold(u), Some(per)) => u64::from(u.saturating_sub(1) / per.get()),
        };
        1 + self.max_reach(&ticks).unwrap_or(0)
    }

    fn max_reach(&self, cost: Cost) -> Option<u64> {
        self.compiled
            .iter()
            .map(|r| {
                let hold = r.hold.map_or(0, |h| cost(Leaf::Hold(h)));
                hold + match &r.when {
                    Trigger::Level(c) => cond_reach(c, cost),
                    Trigger::Event(e) => event_reach(e, cost),
                }
            })
            .max()
    }
}

/// One thing a rule looks back over, as the reach walk meets it.
#[derive(Clone, Copy)]
enum Leaf {
    /// That many ticks before the one evaluated.
    Ticks(u32),
    /// A duration, in timebase units.
    Units(u32),
    /// A rule's `for <duration>`, in timebase units.
    Hold(u32),
}

/// What a [`Leaf`] costs in the quantity being measured (units, or ticks). One walk serves both, so
/// the two cannot disagree on which constructs add up.
type Cost<'a> = &'a dyn Fn(Leaf) -> u64;

fn cond_reach(c: &Condition<Resolved>, cost: Cost) -> u64 {
    match c {
        Condition::All(v) | Condition::Any(v) => {
            v.iter().map(|c| cond_reach(c, cost)).max().unwrap_or(0)
        }
        Condition::Not(inner) => cond_reach(inner, cost),
        // The inner condition is read as of the oldest tick covered: its own reach adds to the span.
        Condition::Windowed { inner, span, .. } => {
            let own = match span {
                Span::Units(u) => cost(Leaf::Units(*u)),
                // The current tick is one of the N.
                Span::Events(n) | Span::Days(n) => cost(Leaf::Ticks(n.saturating_sub(1))),
            };
            own + cond_reach(inner, cost)
        }
        Condition::Pred(_) => 0,
    }
}

/// A state's run-length filter: either kind measures the run back to its onset.
fn filter_reach(s: &StateExpr<Resolved>, cost: Cost) -> u64 {
    match s.duration {
        Some(Duration::AtLeast(t) | Duration::LessThan(t)) => cost(Leaf::Units(t)),
        None => 0,
    }
}

/// A state's reach: its filter, then whatever its condition reads as of the run's onset.
fn state_reach(s: &StateExpr<Resolved>, cost: Cost) -> u64 {
    filter_reach(s, cost) + cond_reach(&s.cond, cost)
}

/// A bound's reach: a lower bound needs a gap or an overlap that long in view, an upper bound
/// needs nothing.
fn bound_reach(b: Option<Bound>, cost: Cost) -> u64 {
    match b {
        Some(Bound::AtLeast(t)) => cost(Leaf::Units(t)),
        Some(Bound::Within(_)) | None => 0,
    }
}

fn event_reach(e: &EventExpr<Resolved>, cost: Cost) -> u64 {
    let tick = |n| cost(Leaf::Ticks(n));
    match e {
        // An edge is judged against the tick before it.
        EventExpr::Becomes(s) => tick(1) + state_reach(s, cost),
        EventExpr::BecomesSelected { selector, .. } => match *selector {},
        EventExpr::Occurs { event, state, .. } | EventExpr::During { event, state } => {
            event_reach(event, cost).max(state_reach(state, cost))
        }
        // The event must stay away from the onset of the run on, so it is read as of that onset.
        EventExpr::Absent { event, state, .. } => {
            filter_reach(state, cost) + cond_reach(&state.cond, cost).max(event_reach(event, cost))
        }
        // The onset of the overlap, and the tick before it that shows it is one.
        EventExpr::OccursState {
            first,
            second,
            bound,
        } => {
            bound_reach(*bound, cost)
                + tick(1)
                + state_reach(first, cost).max(state_reach(second, cost))
        }
        // As above, the overlap ending one tick before now.
        EventExpr::Overlapping {
            first,
            second,
            bound,
        } => {
            bound_reach(*bound, cost)
                + tick(2)
                + state_reach(first, cost).max(state_reach(second, cost))
        }
        // `first` fired at least one tick, and at least the bound, before `then`; and `then` must be
        // judged over that whole gap too, since an earlier firing of it breaks the precedence.
        EventExpr::Precedes { first, then, bound } => {
            let gap = bound_reach(*bound, cost).max(tick(1));
            gap + event_reach(first, cost).max(event_reach(then, cost))
        }
        EventExpr::Or(v) | EventExpr::And(v) => {
            v.iter().map(|e| event_reach(e, cost)).max().unwrap_or(0)
        }
    }
}

/// The tick at which event `e` last fired less than `hold` timebase units before now, scanning the
/// window back from now: `Some(now)` when it fires now. `None` if it did not fire in that span.
///
/// The edge at the oldest tick follows the one rule of [`eval_becomes`]: in a trimmed window it is
/// none, so a window must cover the hold plus one tick for a hold to reach its whole span;
/// `tw-markers` keeps that tick when its window is a duration, and refuses a span shorter than the
/// hold.
fn held_since(e: &EventExpr<Resolved>, hold: u32, ctx: &dyn EvalCtx) -> Option<usize> {
    let w = ctx.window();
    let now = w.len().checked_sub(1)?;
    let now_s = w[now].seconds;
    let tl = Timeline::new(w, ctx);
    for t in (0..=now).rev() {
        if now_s.saturating_sub(w[t].seconds) >= i64::from(hold) {
            break;
        }
        if tl.event_at(e, t) {
            return Some(t);
        }
    }
    None
}

/// Evaluates a rule's trigger: a level condition (fires WHILE it holds) or a Maloya event
/// expression (fires on the INSTANT it fires).
pub fn eval_trigger(t: &Trigger<Resolved>, ctx: &dyn EvalCtx) -> bool {
    match t {
        Trigger::Level(c) => eval_condition(c, ctx),
        Trigger::Event(e) => eval_event(e, ctx),
    }
}

/// Evaluates a Maloya event expression against `ctx` (over the snapshot window). "Fires at the
/// current tick" (the last snapshot) - the operators derive from Allen's interval algebra. An empty
/// window fires nothing.
pub fn eval_event(e: &EventExpr<Resolved>, ctx: &dyn EvalCtx) -> bool {
    let w = ctx.window();
    match w.len().checked_sub(1) {
        Some(now) => Timeline::new(w, ctx).fires(e, now),
        None => false,
    }
}

// ---- provenance -----------------------------------------------------------------------------
// Rendered only for rules that FIRED (see `evaluate`), so it never slows the boolean path. It is a
// structural render of the matched (sub-)expression, PLUS - for `or`/`and` - the branch that fired
// (chosen via `eval_event`). Leaves are NAMED from the table the resolver built (`marker_names`),
// so a witness is readable on its own; the rule's `id`/`reason` supply the human meaning, the
// witness supplies the WHERE. The table is compile-time data - the eval path never touches it.

fn explain_trigger(t: &Trigger<Resolved>, ctx: &dyn EvalCtx, voc: Vocab) -> String {
    match t {
        Trigger::Level(c) => render_condition(c, voc),
        Trigger::Event(e) => explain_event(e, ctx, voc),
    }
}

fn explain_event(e: &EventExpr<Resolved>, ctx: &dyn EvalCtx, voc: Vocab) -> String {
    match e {
        EventExpr::Becomes(s) => format!("becomes {}", render_state(s, voc)),
        EventExpr::BecomesSelected { selector, .. } => match *selector {},
        EventExpr::Occurs { event, state, .. } => {
            format!(
                "{} occurs while {}",
                explain_event(event, ctx, voc),
                render_state(state, voc)
            )
        }
        EventExpr::OccursState {
            first,
            second,
            bound,
        } => format!(
            "{} occurs{} while {}",
            render_state(first, voc),
            bound_suffix(*bound, voc.timebase),
            render_state(second, voc)
        ),
        EventExpr::During { event, state } => {
            format!(
                "{} during {}",
                explain_event(event, ctx, voc),
                render_state(state, voc)
            )
        }
        EventExpr::Absent { event, state, .. } => {
            format!(
                "no {} during {}",
                explain_event(event, ctx, voc),
                render_state(state, voc)
            )
        }
        EventExpr::Precedes { first, then, bound } => format!(
            "{} precedes{} {}",
            explain_event(first, ctx, voc),
            bound_suffix(*bound, voc.timebase),
            explain_event(then, ctx, voc)
        ),
        EventExpr::Overlapping {
            first,
            second,
            bound,
        } => format!(
            "{} overlapping{} {}",
            render_state(first, voc),
            bound_suffix(*bound, voc.timebase),
            render_state(second, voc)
        ),
        // Every branch that fired, not only the first: two entities of a `<kind>(any)` edge on one
        // tick fire the rule once, and the witness names both (`or#1,2(becomes d1.state is
        // destroyed; becomes d2.state is destroyed)`).
        EventExpr::Or(items) => {
            let fired: Vec<usize> = (0..items.len())
                .filter(|&i| eval_event(&items[i], ctx))
                .collect();
            if fired.is_empty() {
                return "or(no branch fired)".to_string();
            }
            let ids: Vec<String> = fired.iter().map(usize::to_string).collect();
            let details: Vec<String> = fired
                .iter()
                .map(|&i| explain_event(&items[i], ctx, voc))
                .collect();
            format!("or#{}({})", ids.join(","), details.join("; "))
        }
        EventExpr::And(items) => match items.iter().position(|x| eval_event(x, ctx)) {
            Some(i) => format!(
                "and[completed by #{i}: {}]",
                explain_event(&items[i], ctx, voc)
            ),
            None => "and(incomplete)".to_string(),
        },
    }
}

fn render_state(s: &StateExpr<Resolved>, voc: Vocab) -> String {
    let base = render_condition(&s.cond, voc);
    let unit = voc.timebase.suffix();
    match s.duration {
        None => base,
        Some(Duration::AtLeast(t)) => format!("{base} for>={t}{unit}"),
        Some(Duration::LessThan(t)) => format!("{base} for<{t}{unit}"),
    }
}

fn render_condition(c: &Condition<Resolved>, voc: Vocab) -> String {
    // The level `any` of a filtered selector: its branches, then the entities whose branch holds
    // at the tick explained, named by the slot the selector tests (as a quantified `any` does).
    if let Some(branches) = c.as_per_entity_any() {
        let base = format!(
            "({})",
            branches
                .iter()
                .map(|c| render_condition(c, voc))
                .collect::<Vec<_>>()
                .join(" or ")
        );
        let matched: Vec<String> = branches
            .iter()
            .filter(|b| eval_condition(b, voc.ctx))
            .map(|b| match b {
                // A branch is `F_i and T_i`: name T_i's slot.
                Condition::All(items) => match items.last() {
                    Some(Condition::Pred(
                        Predicate::Marker { marker, .. } | Predicate::Is { marker, .. },
                    )) => marker_label(voc.names, *marker),
                    _ => render_condition(b, voc),
                },
                _ => render_condition(b, voc),
            })
            .collect();
        if matched.is_empty() {
            return base;
        }
        return format!("{base} (matched {})", matched.join(", "));
    }
    match c {
        Condition::All(items) => format!(
            "({})",
            items
                .iter()
                .map(|c| render_condition(c, voc))
                .collect::<Vec<_>>()
                .join(" and ")
        ),
        Condition::Any(items) => format!(
            "({})",
            items
                .iter()
                .map(|c| render_condition(c, voc))
                .collect::<Vec<_>>()
                .join(" or ")
        ),
        Condition::Not(i) => format!("not {}", render_condition(i, voc)),
        Condition::Windowed {
            inner,
            span,
            quantifier,
        } => {
            let scope = match quantifier {
                WindowQuantifier::Each => "over",
                WindowQuantifier::AtLeastOnce => "once over",
            };
            format!(
                "{} {scope} {}",
                render_condition(inner, voc),
                render_span(*span, voc.timebase)
            )
        }
        Condition::Pred(p) => render_pred(p, voc),
    }
}

fn render_pred(p: &Predicate<Resolved>, voc: Vocab) -> String {
    match p {
        Predicate::Marker { marker, cmp } => {
            format!("{}{}", marker_label(voc.names, *marker), render_cmp(*cmp))
        }
        Predicate::Is { marker, value } => format!(
            "{} is {}",
            marker_label(voc.names, *marker),
            value_label(voc.values, *marker, *value)
        ),
        Predicate::AnyHigh(idxs) => format!("any[{}]>=0.35", marker_list(voc.names, idxs)),
        Predicate::AllHigh(idxs) => format!("all[{}]>=0.35", marker_list(voc.names, idxs)),
        Predicate::NoneHigh(idxs) => format!("none[{}]<0.35", marker_list(voc.names, idxs)),
        Predicate::Quantified {
            quant,
            members,
            test,
        } => {
            let q = match quant {
                Quantifier::Any => "any",
                Quantifier::All => "all",
                Quantifier::None => "none",
            };
            let test_text = match test {
                Test::Cmp(cmp) => render_cmp(*cmp),
                Test::Is(code) => format!(
                    " is {}",
                    members
                        .first()
                        .map_or(format!("#{code}"), |&m| value_label(voc.values, m, *code))
                ),
            };
            let base = format!("{q}[{}]{test_text}", marker_list(voc.names, members));
            // For `any`, name the members that hold at the tick explained: the entity that matched.
            // (`all` holds for every member and `none` for no member, so the list says it all.)
            if *quant != Quantifier::Any {
                return base;
            }
            let matched: Vec<usize> = members
                .iter()
                .copied()
                .filter(|&i| test_holds(test, voc.ctx.marker(i)))
                .collect();
            if matched.is_empty() {
                base
            } else {
                format!("{base} (matched {})", marker_list(voc.names, &matched))
            }
        }
        Predicate::Select { selector, .. } => match *selector {},
        Predicate::DriftRising => "drift-rising".to_string(),
        Predicate::AbovePopQuantile { marker, q } => {
            format!("{}>quantile{q}", marker_label(voc.names, *marker))
        }
        Predicate::ScoreAtLeast(t) => format!("score>={t}"),
        Predicate::ScoreAbovePopQuantile(q) => format!("score>quantile{q}"),
    }
}

/// Human label of a marker: the NAME the pack used, or `m{idx}` when the table has no entry (a
/// pack compiled before the table existed, or a marker the pack never referenced).
///
/// This is the whole point of carrying the table: a witness reading `rapid-losses >= 0.7` can be
/// checked against the rule that produced it, while `m3 >= 0.7` asks the reader to hold the
/// registry's index order in their head - which stops being possible at all around twenty markers.
fn marker_label(names: &[String], idx: usize) -> String {
    match names.get(idx) {
        Some(name) if !name.is_empty() => name.clone(),
        _ => format!("m{idx}"),
    }
}

/// Human label of value `code` of categorical marker `idx`: its declared NAME, or `#{code}` when
/// the table has no entry (as `marker_label` falls back to `m{idx}`).
fn value_label(values: &[Vec<String>], idx: usize, code: usize) -> String {
    match values.get(idx).and_then(|vs| vs.get(code)) {
        Some(name) => name.clone(),
        None => format!("#{code}"),
    }
}

/// Comma-separated labels for a group predicate's members.
fn marker_list(names: &[String], idxs: &[usize]) -> String {
    idxs.iter()
        .map(|i| marker_label(names, *i))
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_cmp(c: Comparator) -> String {
    match c {
        Comparator::High => ">=0.35".to_string(),
        Comparator::Strong => ">=0.70".to_string(),
        Comparator::Above(t) => format!(">={t}"),
        Comparator::Below(t) => format!("<{t}"),
    }
}

fn render_span(s: Span, tb: Timebase) -> String {
    match s {
        Span::Events(n) => format!("{n} events"),
        Span::Days(n) => format!("{n} days"),
        Span::Units(n) => format!("{n}{}", tb.suffix()),
    }
}

fn bound_suffix(b: Option<Bound>, tb: Timebase) -> String {
    let unit = tb.suffix();
    match b {
        None => String::new(),
        Some(Bound::Within(t)) => format!(" within {t}{unit}"),
        Some(Bound::AtLeast(t)) => format!(" >={t}{unit}"),
    }
}

/// Walks a resolved (level) condition against `ctx`. Reads only already-computed values.
pub fn eval_condition(c: &Condition<Resolved>, ctx: &dyn EvalCtx) -> bool {
    match c {
        Condition::All(v) => v.iter().all(|c| eval_condition(c, ctx)),
        Condition::Any(v) => v.iter().any(|c| eval_condition(c, ctx)),
        Condition::Not(inner) => !eval_condition(inner, ctx),
        Condition::Pred(p) => eval_predicate(p, ctx),
        Condition::Windowed {
            inner,
            span,
            quantifier,
        } => eval_windowed(inner, *span, *quantifier, ctx),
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
    // A prefix keeps the window's oldest tick, so it is as complete as the whole window.
    fn window_is_complete(&self) -> bool {
        self.parent.window_is_complete()
    }
    fn score(&self) -> f64 {
        self.parent.score()
    }
    fn score_quantile(&self, q: f64) -> f64 {
        self.parent.score_quantile(q)
    }
}

/// One event evaluation's view of the window, with a memo of the sub-results worth keeping.
///
/// A sub-expression's value as-of tick `t` depends only on the sub-expression and `w[..=t]` (the
/// root context is consulted only for the population quantiles and the score, which do not change
/// within one evaluation). The operators re-ask the same questions many times over - `precedes`,
/// `occurs` and `no .. during` walk back over the window, `{ .. and .. }` scans every prefix - so
/// without the memo each level of nesting multiplied the work by the window length. With it, each
/// (sub-event, tick) pair is computed once per evaluation, and the result is bit-identical to
/// computing it afresh because it is the same pure function of the same inputs.
///
/// What is memoised is what can be asked twice at a cost: sub-events (not the root, asked once),
/// and duration-filtered states (whose run walk is linear in the window). A plain state costs no
/// more than a lookup would, so it is evaluated directly: a pack of plain `becomes` rules never
/// touches the memo and pays nothing for it. The worst case is then O(nodes x window^2) - a memoised
/// node may walk the window once - where it was window^depth.
///
/// Nodes are keyed by address, stable for the evaluation since the tree is borrowed. Events and
/// states live in separate maps, as an event may sit at the same address as the state it holds.
struct Timeline<'a> {
    w: &'a [Snapshot],
    root: &'a dyn EvalCtx,
    /// Whether `w` is the whole history ([`EvalCtx::window_is_complete`]), read once: it decides
    /// whether what precedes `w` matters (see [`eval_becomes`]).
    complete: bool,
    events: RefCell<Memo<bool>>,
    states: RefCell<Memo<bool>>,
    /// The three-valued reading of the filtered states ([`Timeline::state_known`]).
    known: RefCell<Memo<Option<bool>>>,
    /// The memory of the last tick while [`CompiledPack::fired_in_run`] builds it, before the
    /// snapshot holds it.
    current: Vec<bool>,
}

/// (node address, tick) -> value. The fixed-key hasher skips seeding a random state per
/// evaluation; the keys are addresses, not attacker-chosen strings.
type Memo<V> = HashMap<(usize, usize), V, BuildHasherDefault<DefaultHasher>>;

/// Looks `key` up in `memo`, computing and recording it on a miss. The borrow is released before
/// `compute` runs, since computing a node consults the memo for its children.
fn memoised<V: Copy>(
    memo: &RefCell<Memo<V>>,
    key: (usize, usize),
    compute: impl FnOnce() -> V,
) -> V {
    if let Some(&v) = memo.borrow().get(&key) {
        return v;
    }
    let v = compute();
    memo.borrow_mut().insert(key, v);
    v
}

impl<'a> Timeline<'a> {
    fn new(w: &'a [Snapshot], root: &'a dyn EvalCtx) -> Self {
        Timeline {
            w,
            root,
            complete: root.window_is_complete(),
            events: RefCell::default(),
            states: RefCell::default(),
            known: RefCell::default(),
            current: Vec::new(),
        }
    }

    /// Does sub-event `e` fire as-of tick `t` (with `w[t]` as "now")? Memoised.
    fn event_at(&self, e: &EventExpr<Resolved>, t: usize) -> bool {
        memoised(&self.events, (e as *const _ as usize, t), || {
            self.fires(e, t)
        })
    }

    /// Does event `e` fire as-of tick `t`, computed here (its sub-events go through the memo).
    fn fires(&self, e: &EventExpr<Resolved>, t: usize) -> bool {
        match e {
            EventExpr::Becomes(state) => eval_becomes(state, self, t),
            EventExpr::BecomesSelected { selector, .. } => match *selector {},
            EventExpr::Occurs { event, state, run } => eval_occurs(event, state, *run, self, t),
            EventExpr::OccursState {
                first,
                second,
                bound,
            } => eval_occurs_state(first, second, *bound, self, t),
            EventExpr::During { event, state } => eval_during(event, state, self, t),
            EventExpr::Absent { event, state, run } => eval_absent(event, state, *run, self, t),
            EventExpr::Precedes { first, then, bound } => {
                eval_precedes(first, then, *bound, self, t)
            }
            EventExpr::Overlapping {
                first,
                second,
                bound,
            } => eval_overlapping(first, second, *bound, self, t),
            EventExpr::Or(items) => items.iter().any(|e| self.event_at(e, t)),
            EventExpr::And(items) => eval_and(items, self, t),
        }
    }

    /// What tick `t` remembers of node `run` ([`Snapshot::fired_in_run`]), if the host records it.
    fn remembered(&self, run: usize, t: usize) -> Option<bool> {
        let own = self.w[t].fired_in_run.get(run);
        own.or_else(|| self.current.get(run).filter(|_| t + 1 == self.w.len()))
            .copied()
    }

    /// The memory of `node` at tick `t`: its event has fired in the state's run in progress, at `t`
    /// or, as the tick before remembers, earlier in the same run. The run is the one the operator
    /// inspects: the filtered state for `occurs`, the raw level for `no .. during`.
    fn fired_in_run(&self, node: &EventExpr<Resolved>, t: usize) -> bool {
        let (event, run, on) = match node {
            EventExpr::Occurs { event, state, run } => (event, *run, self.state_at(state, t)),
            EventExpr::Absent { event, state, run } => (event, *run, self.cond_at(&state.cond, t)),
            _ => return false,
        };
        on && (self.event_at(event, t) || (t > 0 && self.remembered(run, t - 1) == Some(true)))
    }

    /// Does the level condition `c` hold as-of tick `t` (see [`PrefixCtx`])?
    fn cond_at(&self, c: &Condition<Resolved>, t: usize) -> bool {
        eval_condition(
            c,
            &PrefixCtx {
                w: self.w,
                t,
                parent: self.root,
            },
        )
    }

    /// Does STATE `s` hold as-of tick `t`: its level condition holds AND (if a duration filter is
    /// set) its current run satisfies the filter (`for at least t` = run length >= t; `less than t`
    /// = run length < t). Run length is measured from snapshot `seconds`.
    fn state_at(&self, s: &StateExpr<Resolved>, t: usize) -> bool {
        let Some(filter) = s.duration else {
            return self.cond_at(&s.cond, t);
        };
        memoised(&self.states, (s as *const _ as usize, t), || {
            if !self.cond_at(&s.cond, t) {
                return false;
            }
            match filter {
                Duration::AtLeast(secs) => self.cond_run_secs(&s.cond, t) >= secs as i64,
                Duration::LessThan(secs) => self.cond_run_secs(&s.cond, t) < secs as i64,
            }
        })
    }

    /// The start index of the contiguous run of `cond` (the raw level, ignoring any duration
    /// filter) ending at tick `t`. Assumes `cond` holds at `t`.
    fn cond_run_start(&self, cond: &Condition<Resolved>, t: usize) -> usize {
        let mut start = t;
        while start > 0 && self.cond_at(cond, start - 1) {
            start -= 1;
        }
        start
    }

    /// The length in seconds of the contiguous run of `cond` (the raw level, ignoring any duration
    /// filter) ending at tick `t`: `seconds[t] - seconds[run_start]`. Assumes `cond` holds at `t`.
    fn cond_run_secs(&self, cond: &Condition<Resolved>, t: usize) -> i64 {
        self.w[t]
            .seconds
            .saturating_sub(self.w[self.cond_run_start(cond, t)].seconds)
    }

    /// What the window SHOWS of the level condition `c` as-of tick `t`: `Some(v)` when the retained
    /// ticks settle it, `None` when the answer depends on ticks a trimmed window has lost.
    ///
    /// [`Timeline::cond_at`] answers false for a span the history does not fill, which is the right
    /// reading of a level ("not established") and the wrong one of the tick before an edge: there,
    /// false means "was off", and a plateau older than the window would seem to rise.
    fn cond_known(&self, c: &Condition<Resolved>, t: usize) -> Option<bool> {
        if self.complete {
            return Some(self.cond_at(c, t));
        }
        match c {
            Condition::Pred(_) => Some(self.cond_at(c, t)),
            Condition::Not(inner) => self.cond_known(inner, t).map(|v| !v),
            Condition::All(v) => settle(v.iter().map(|c| self.cond_known(c, t)), false, true),
            Condition::Any(v) => settle(v.iter().map(|c| self.cond_known(c, t)), true, true),
            Condition::Windowed {
                inner,
                span,
                quantifier,
            } => {
                let each = matches!(quantifier, WindowQuantifier::Each);
                // The oldest tick the span may cover, the stamp it starts at, and whether the
                // window reaches that far (the same tests as `eval_windowed`).
                let (from, cutoff, reached) = match *span {
                    // No tick covered: true of each, false of one.
                    Span::Events(0) | Span::Days(0) | Span::Units(0) => return Some(each),
                    Span::Events(k) | Span::Days(k) => {
                        let k = k as usize;
                        ((t + 1).saturating_sub(k), i64::MIN, t + 1 >= k)
                    }
                    Span::Units(s) => {
                        let cutoff = self.w[t].seconds.saturating_sub(i64::from(s));
                        (0, cutoff, self.w[0].seconds <= cutoff)
                    }
                };
                let covered = (from..=t)
                    .filter(|&i| self.w[i].seconds >= cutoff)
                    .map(|i| self.cond_known(inner, i));
                settle(covered, !each, reached)
            }
        }
    }

    /// What the window shows of state `s` as-of tick `t` (see [`Timeline::cond_known`]). A run
    /// whose onset is out of view lasted AT LEAST what is visible, so it settles a filter only once
    /// the visible part alone is long enough.
    fn state_known(&self, s: &StateExpr<Resolved>, t: usize) -> Option<bool> {
        if self.complete {
            return Some(self.state_at(s, t));
        }
        let Some(filter) = s.duration else {
            return self.cond_known(&s.cond, t);
        };
        memoised(&self.known, (s as *const _ as usize, t), || {
            if !self.cond_known(&s.cond, t)? {
                return Some(false);
            }
            let (start, onset_seen) = self.known_run(t, |i| self.cond_known(&s.cond, i));
            let secs = self.w[t].seconds.saturating_sub(self.w[start].seconds);
            let (Duration::AtLeast(bound) | Duration::LessThan(bound)) = filter;
            let long = secs >= i64::from(bound);
            (long || onset_seen).then_some(long == matches!(filter, Duration::AtLeast(_)))
        })
    }

    /// The oldest tick of the run of `holds` ending at `t` as far as the window shows it, and
    /// whether that tick is the run's true onset: the tick before it is known to be off, or there
    /// is none in the whole history. Assumes `holds` at `t`.
    fn known_run(&self, t: usize, holds: impl Fn(usize) -> Option<bool>) -> (usize, bool) {
        let mut start = t;
        while start > 0 {
            match holds(start - 1) {
                Some(true) => start -= 1,
                before => return (start, before.is_some()),
            }
        }
        (0, self.complete)
    }
}

/// Three-valued `any` (`decisive` true) or `all` (`decisive` false): one part equal to `decisive`
/// settles it whatever the others are; otherwise every part must be known, and `all_seen` says
/// whether there are parts out of view.
fn settle(
    parts: impl Iterator<Item = Option<bool>>,
    decisive: bool,
    all_seen: bool,
) -> Option<bool> {
    let mut known = all_seen;
    for part in parts {
        match part {
            Some(v) if v == decisive => return Some(decisive),
            Some(_) => {}
            None => known = false,
        }
    }
    known.then_some(!decisive)
}

/// Does `dur_secs` satisfy an optional bound? `Within(t)` = `<= t`; `AtLeast(t)` = `>= t`.
fn bound_ok(bound: Option<Bound>, dur_secs: i64) -> bool {
    match bound {
        None => true,
        Some(Bound::Within(t)) => dur_secs <= t as i64,
        Some(Bound::AtLeast(t)) => dur_secs >= t as i64,
    }
}

/// `becomes state`: the rising edge. True iff `state` holds at the current tick (the last snapshot)
/// and did NOT hold at the previous tick. Empty window -> false. The window is most-recent-last, as
/// the domain builds it (the current tick is its last entry, matching `eval_windowed`).
///
/// THE RULE AT THE WINDOW'S EDGE, stated here because every operator takes its edges from here
/// (`precedes`, `occurs`, `no .. during`, `{ and }` ask for sub-events at past ticks, and
/// [`held_since`] scans back for one): an edge must be SEEN. When the window holds the whole history
/// ([`EvalCtx::window_is_complete`]) the first observation is one (undefined -> true) and every
/// tick is settled. When it was trimmed, both the state now and the state at the tick before must
/// be settled by the ticks that remain ([`Timeline::state_known`]).
///
/// The oldest tick is the plain case: its predecessor is gone. A windowed or duration-filtered
/// state has the same trouble further in: `a high for at least 2 seconds` cannot be told on the
/// ticks less than 2 s from the window's edge. Reading "cannot tell" as "off" made a plateau older
/// than the window rise again on every tick, so a hold never ended, `precedes` measured its gap from
/// there, `no .. during` broke on it and `occurs` found it first.
fn eval_becomes(state: &StateExpr<Resolved>, tl: &Timeline, now: usize) -> bool {
    if now == 0 {
        return tl.complete && tl.state_at(state, now);
    }
    tl.state_known(state, now) == Some(true) && tl.state_known(state, now - 1) == Some(false)
}

/// `event occurs while state`: fires on the FIRST tick, within the current contiguous run of
/// `state`, at which `event` fires (cf. the thesis `Occurs(e, s)`). Requires: `state` holds now,
/// `event` fires now, and `event` did NOT fire at any earlier tick of the current `state` run.
fn eval_occurs(
    event: &EventExpr<Resolved>,
    state: &StateExpr<Resolved>,
    run: usize,
    tl: &Timeline,
    now: usize,
) -> bool {
    if !tl.state_at(state, now) || !tl.event_at(event, now) {
        return false;
    }
    // The tick before remembers whether the event fired in the run, even out of the window.
    if let Some(fired) = now.checked_sub(1).and_then(|t| tl.remembered(run, t)) {
        return !fired;
    }
    // Walk back over the maximal run of `state` ending at `now`; if `event` already fired earlier
    // in that run, `now` is not the first occurrence.
    let mut i = now;
    while i > 0 && tl.state_at(state, i - 1) {
        i -= 1;
        if tl.event_at(event, i) {
            return false;
        }
    }
    true
}

/// `event during state` (`During`): fires EACH tick `event` fires while `state` holds (no "first"
/// restriction, unlike `Occurs`).
fn eval_during(
    event: &EventExpr<Resolved>,
    state: &StateExpr<Resolved>,
    tl: &Timeline,
    now: usize,
) -> bool {
    tl.state_at(state, now) && tl.event_at(event, now)
}

/// `no event during state` (absence, the DUAL of `During`): fires while `state` holds (with its
/// optional duration filter) and `event` fired at NO tick of `state`'s current run. Where `During`
/// asks "did the event fire here while the state holds?", this asks "has the event stayed away for
/// the whole run of the state so far?".
///
/// The absence is inspected over the state's RAW level run - `cond_run_start` walks back over the
/// unfiltered `state.cond`, ignoring any duration filter - so `for at least N seconds` only gates
/// WHEN the rule may fire (the state must have held that long) without shrinking the interval the
/// event must be absent from. Fires on EVERY qualifying tick (like a level rule): absence is a
/// durative property, and effects such as `dampen` are meant to hold for as long as it does.
fn eval_absent(
    event: &EventExpr<Resolved>,
    state: &StateExpr<Resolved>,
    run: usize,
    tl: &Timeline,
    now: usize,
) -> bool {
    // The (possibly duration-filtered) state gates whether we may fire at all.
    if !tl.state_at(state, now) {
        return false;
    }
    if let Some(fired) = tl.remembered(run, now) {
        return !fired;
    }
    // Inspect the event over the whole raw run of the state's level, from its onset to now.
    let start = tl.cond_run_start(&state.cond, now);
    !(start..=now).any(|i| tl.event_at(event, i))
}

/// `first occurs while second` with two STATES (`Occurs(s1, s2)`): the FIRST tick of the current
/// mutual-overlap run at which the bound is met. Bound applies to the overlap length so far
/// (`for t` = fire once it reaches t; `within t` = fire at onset while <= t; none = onset).
fn eval_occurs_state(
    first: &StateExpr<Resolved>,
    second: &StateExpr<Resolved>,
    bound: Option<Bound>,
    tl: &Timeline,
    now: usize,
) -> bool {
    let w = tl.w;
    let both = |i: usize| {
        settle(
            [tl.state_known(first, i), tl.state_known(second, i)].into_iter(),
            false,
            true,
        )
    };
    if both(now) != Some(true) {
        return false;
    }
    // Onset of the current mutual-overlap run. Out of view, the first tick at which the bound was
    // met cannot be told: it would seem to be met anew as the window slides.
    let (start, onset_seen) = tl.known_run(now, both);
    if !onset_seen {
        return false;
    }
    let ok_at = |i: usize| bound_ok(bound, w[i].seconds.saturating_sub(w[start].seconds));
    // First tick of the run at which the bound holds.
    ok_at(now) && !(now > start && (start..now).any(ok_at))
}

/// `first overlapping second` (`Overlapping`): fires when `first` ENDS while `second` still holds,
/// `second` having started strictly after `first`. Optional bound on the overlap length.
fn eval_overlapping(
    first: &StateExpr<Resolved>,
    second: &StateExpr<Resolved>,
    bound: Option<Bound>,
    tl: &Timeline,
    now: usize,
) -> bool {
    let w = tl.w;
    // `first` just ended (held at now-1, not at now) and `second` holds now.
    if now == 0
        || tl.state_known(first, now) != Some(false)
        || tl.state_known(first, now - 1) != Some(true)
        || tl.state_known(second, now) != Some(true)
    {
        return false;
    }
    let (t2, onset_seen) = tl.known_run(now, |i| tl.state_known(second, i)); // second runs [t2, now]
    // `second` must have started DURING `first`: the two co-hold for at least one tick, so it
    // started by `now - 1`. A `second` that starts on the tick `first` ends is Allen "meets", not
    // "overlaps", and its overlap [t2, now-1] would have a negative length (which an absent or
    // `for` bound reads as satisfied).
    if !onset_seen || t2 == 0 || t2 == now {
        return false;
    }
    // And strictly AFTER it (Allen "overlaps"): `first` already held on the tick before.
    if !(t2 - 1..now - 1).all(|i| tl.state_known(first, i) == Some(true)) {
        return false;
    }
    // Overlap = [t2, now-1]; its length in seconds.
    bound_ok(bound, w[now - 1].seconds.saturating_sub(w[t2].seconds))
}

/// `first precedes then` (`Precedes`): `then` fires now and the most recent earlier firing of
/// either event was a `first` (immediate precedence). Optional bound on the gap.
fn eval_precedes(
    first: &EventExpr<Resolved>,
    then: &EventExpr<Resolved>,
    bound: Option<Bound>,
    tl: &Timeline,
    now: usize,
) -> bool {
    let w = tl.w;
    if !tl.event_at(then, now) {
        return false;
    }
    let mut i = now;
    while i > 0 {
        i -= 1;
        let f1 = tl.event_at(first, i);
        let f2 = tl.event_at(then, i);
        if f1 || f2 {
            // Most recent earlier firing: it must be `first` for immediate precedence.
            return f1 && bound_ok(bound, w[now].seconds.saturating_sub(w[i].seconds));
        }
    }
    false // no earlier event: nothing preceded
}

/// `{ e1 and ... and en }` (`And`): fires the first tick at which every sub-event has fired at
/// least once within the retained window.
fn eval_and(items: &[EventExpr<Resolved>], tl: &Timeline, now: usize) -> bool {
    let all_fired_by = |upto: usize| items.iter().all(|e| (0..=upto).any(|k| tl.event_at(e, k)));
    all_fired_by(now) && (now == 0 || !all_fired_by(now - 1))
}

/// One member's value under a quantified test: the magnitude comparison of [`Predicate::Marker`]
/// or the exact code equality of [`Predicate::Is`].
fn test_holds(test: &Test<Resolved>, value: f64) -> bool {
    match test {
        Test::Cmp(cmp) => cmp.holds(value),
        Test::Is(code) => value == *code as f64,
    }
}

fn eval_predicate(p: &Predicate<Resolved>, ctx: &dyn EvalCtx) -> bool {
    match p {
        Predicate::Marker { marker, cmp } => cmp.holds(ctx.marker(*marker)),
        // Exact equality on the code. NaN equals nothing and a non-integral value equals no
        // integer, so a slot the host left undefined or filled with a stray magnitude matches no
        // value at all, rather than the nearest one.
        Predicate::Is { marker, value } => ctx.marker(*marker) == *value as f64,
        Predicate::AnyHigh(idxs) => idxs.iter().any(|&i| ctx.marker(i) >= 0.35),
        Predicate::AllHigh(idxs) => !idxs.is_empty() && idxs.iter().all(|&i| ctx.marker(i) >= 0.35),
        // Defined as the negation of `AnyHigh`, not as "every marker is below 0.35": a NaN marker
        // is not high (NaN >= 0.35 is false), so it must not make `none of` false either.
        Predicate::NoneHigh(idxs) => !idxs.iter().any(|&i| ctx.marker(i) >= 0.35),
        Predicate::Quantified {
            quant,
            members,
            test,
        } => {
            let pass = |&i: &usize| test_holds(test, ctx.marker(i));
            match quant {
                Quantifier::Any => members.iter().any(pass),
                Quantifier::All => !members.is_empty() && members.iter().all(pass),
                // The negation of `Any`, as `NoneHigh` is of `AnyHigh`.
                Quantifier::None => !members.iter().any(pass),
            }
        }
        Predicate::Select { selector, .. } => match *selector {},
        Predicate::DriftRising => ctx.drift_rising(),
        Predicate::AbovePopQuantile { marker, q } => {
            ctx.marker(*marker) > ctx.quantile(*marker, *q)
        }
        Predicate::ScoreAtLeast(t) => ctx.score() >= *t,
        Predicate::ScoreAbovePopQuantile(q) => ctx.score() > ctx.score_quantile(*q),
    }
}

/// `inner` must hold across the ticks the span covers: the last N consecutive ticks for
/// `Events`/`Days`, every tick within the duration for `Units`. Reuses the sustained
/// mechanism. With too little history to fill the window, the condition is false: for
/// `Events`/`Days` that is fewer than N ticks, for `Units` it is a history whose oldest retained
/// tick is younger than the cutoff (`now - span`), whether because the session is young or
/// because the host's window cap trimmed the older ticks away.
///
/// `inner` is evaluated as-of each covered tick through a [`PrefixCtx`], so a window nested in
/// `inner` sees the history up to that tick, not an empty one.
///
/// With [`WindowQuantifier::AtLeastOnce`] the quantifier flips to existential, and so do the two
/// edge cases, each for the same reason - a window nothing can be true in is false, not vacuously
/// true:
/// - a zero-length window is FALSE (universally it is true: nothing to contradict it);
/// - a partly filled `Events`/`Days` window is evaluated over the ticks that DO exist instead of
///   refusing. "Has this happened lately" is answerable from a short history, and answering it
///   with the available ticks keeps the predicate monotone as the session fills up - a rule that
///   fired at tick 3 does not un-fire at tick 4.
fn eval_windowed(
    inner: &Condition<Resolved>,
    span: Span,
    quantifier: WindowQuantifier,
    ctx: &dyn EvalCtx,
) -> bool {
    let w = ctx.window();
    let holds = |t: usize| eval_condition(inner, &PrefixCtx { w, t, parent: ctx });
    match span {
        Span::Events(k) | Span::Days(k) => {
            let k = k as usize;
            match quantifier {
                WindowQuantifier::Each => {
                    if k == 0 {
                        return true;
                    }
                    if w.len() < k {
                        return false;
                    }
                    (w.len() - k..w.len()).all(holds)
                }
                WindowQuantifier::AtLeastOnce => {
                    if k == 0 {
                        return false;
                    }
                    (w.len().saturating_sub(k)..w.len()).any(holds)
                }
            }
        }
        Span::Units(s) => {
            // A zero-length span covers no tick, as `0 events` covers none: without this the ticks
            // stamped `now` would be judged, and neither constant of the table above would hold.
            if s == 0 {
                return matches!(quantifier, WindowQuantifier::Each);
            }
            let cutoff = ctx.now_seconds().saturating_sub(i64::from(s));
            let mut covered = (0..w.len()).filter(|&t| w[t].seconds >= cutoff).peekable();
            match quantifier {
                WindowQuantifier::Each => {
                    // The history must reach back to the cutoff, or the span is only partly seen.
                    let reaches_cutoff = w.first().is_some_and(|oldest| oldest.seconds <= cutoff);
                    reaches_cutoff && covered.peek().is_some() && covered.all(holds)
                }
                WindowQuantifier::AtLeastOnce => covered.any(holds),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parser::parse, resolve::*};

    struct Toy {
        markers: Vec<f64>,
        window: Vec<Snapshot>,
        drift: bool,
        score: f64,
        /// Whether `window` is the whole history (the default) or a host's trimmed view of it.
        complete: bool,
    }
    impl Default for Toy {
        fn default() -> Self {
            Toy {
                markers: vec![0.0, 0.0, 0.0],
                window: Vec::new(),
                drift: false,
                score: 0.0,
                complete: true,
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
        // As the FFI host does: the current tick is the last snapshot of the window.
        fn now_seconds(&self) -> i64 {
            self.window.last().map(|s| s.seconds).unwrap_or(0)
        }
        fn window_is_complete(&self) -> bool {
            self.complete
        }
        fn score(&self) -> f64 {
            self.score
        }
    }

    /// A host's trimmed view: `window` lost the ticks before its oldest one.
    fn trimmed(window: Vec<Snapshot>) -> Toy {
        Toy {
            window,
            complete: false,
            ..Default::default()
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

    /// A pack lists the flags it can raise, sorted and once each, whatever effect its other
    /// rules have.
    #[test]
    fn a_pack_lists_the_flags_it_can_raise() {
        let p = pack(
            "rule r1:\n when a above 0.7\n then flag on retreat\n because \"x\"\n\
             rule r2:\n when b above 0.5\n then flag on alarm\n because \"x\"\n\
             rule r3:\n when c above 0.5\n then flag on retreat\n because \"x\"\n\
             rule r4:\n when a above 0.2\n then add 5 points\n because \"x\"\n\
             rule r5:\n when a above 0.1\n then set delay to 3\n because \"x\"\n",
        );
        assert_eq!(p.flag_names(), ["alarm", "retreat"]);
        let none = pack("rule r:\n when a above 0.7\n then add 9 points\n because \"x\"\n");
        assert!(
            none.flag_names().is_empty(),
            "un pack sans drapeau n'en liste aucun"
        );
    }

    #[test]
    fn single_threshold_add_becomes_a_simple_rule() {
        let p = pack("rule r:\n when a above 0.7\n then add 9 points\n because \"x\"\n");
        assert_eq!(p.simple.len(), 1);
        assert!(p.compiled.is_empty());
        assert_eq!(p.simple[0].threshold, 0.7);
        assert_eq!(p.simple[0].bonus, 9.0);
        assert!(
            p.warnings.is_empty(),
            "a rules-only pack has nothing to warn about"
        );
    }

    /// Channels and the alert compile but do not run: the pack says so instead of dropping them.
    #[test]
    fn channels_and_alert_are_reported_as_not_evaluated() {
        let p = pack(
            "channel c:\n weights { a 0.5, b 0.5 }\n actionable when score >= 45\n\
             channel d:\n weights { c 1.0 }\n actionable when score >= 45\n\
             alert = c or d\n",
        );
        assert_eq!(
            p.warnings,
            vec![
                CompileWarning::ChannelNotEvaluated("c".into()),
                CompileWarning::ChannelNotEvaluated("d".into()),
                CompileWarning::AlertNotEvaluated,
            ]
        );
        assert_eq!(
            p.warnings[0].to_string(),
            "channel 'c' is validated but not evaluated"
        );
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
            fired_in_run: Vec::new(),
        };
        // Only two qualifying ticks: window not satisfied.
        ctx.window = vec![snap(0.1), snap(0.5), snap(0.5)];
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        // Three consecutive qualifying ticks: satisfied.
        ctx.window = vec![snap(0.5), snap(0.5), snap(0.5)];
        assert_eq!(p.evaluate(&ctx).bonus, 5.0);
    }

    /// The existential window answers "has this happened lately", which the universal one cannot:
    /// one qualifying tick anywhere in the span is enough, and a window too short to fill is
    /// answered from the ticks that exist instead of refusing.
    #[test]
    fn existential_window_needs_one_qualifying_tick() {
        let p = pack(
            "rule w:\n when a high at least once over the last 3 events\n then add 5 points\n because \"x\"\n",
        );
        let mut ctx = Toy::default();
        let snap = |a: f64| Snapshot {
            seconds: 0,
            markers: vec![a, 0.0, 0.0],
            drift_rising: false,
            fired_in_run: Vec::new(),
        };
        // Nothing qualifying in the window.
        ctx.window = vec![snap(0.1), snap(0.2), snap(0.1)];
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        // One qualifying tick, and not the most recent one: the universal reading would refuse.
        ctx.window = vec![snap(0.1), snap(0.9), snap(0.1)];
        assert_eq!(p.evaluate(&ctx).bonus, 5.0);
        // Partly filled window: answerable, unlike the universal reading which needs a full one.
        ctx.window = vec![snap(0.9)];
        assert_eq!(p.evaluate(&ctx).bonus, 5.0);
        // Beyond the span: the older tick is out of reach.
        ctx.window = vec![snap(0.9), snap(0.1), snap(0.1), snap(0.1)];
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    /// A directive publishes a named number and leaves the score alone; when two rules set the
    /// same name, the one further down the pack wins.
    #[test]
    fn directives_publish_numbers_without_touching_the_score() {
        let p = pack(
            "rule d1:\n when a high\n then set wave_delay to 6\n because \"first\"\n\
             rule d2:\n when b high\n then set wave_delay to 12\n because \"second\"\n\
             rule d3:\n when c high\n then set spawn_bias to 0.5\n because \"other\"\n",
        );
        // Only the first fires.
        let ctx = Toy {
            markers: vec![0.9, 0.0, 0.0],
            ..Default::default()
        };
        let out = p.evaluate(&ctx);
        assert_eq!(out.directive("wave_delay"), Some(6.0));
        assert_eq!(out.directive("spawn_bias"), None);
        assert_eq!(out.bonus, 0.0, "a directive is not a score effect");
        assert_eq!(out.dampen, 1.0);

        // Both set the same name: the later rule wins, and both stay on the record.
        let ctx = Toy {
            markers: vec![0.9, 0.9, 0.9],
            ..Default::default()
        };
        let out = p.evaluate(&ctx);
        assert_eq!(out.directive("wave_delay"), Some(12.0));
        assert_eq!(out.directive("spawn_bias"), Some(0.5));
        assert_eq!(out.directives.len(), 3);
        assert_eq!(out.fired.len(), 3);
    }

    #[test]
    fn drift_rising_and_score_predicates() {
        let p = pack("rule r:\n when drift rising\n then add 2 points\n because \"x\"\n");
        let mut ctx = Toy::default();
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        ctx.drift = true;
        assert_eq!(p.evaluate(&ctx).bonus, 2.0);
    }

    /// A snapshot with an explicit timestamp and markers `a`, `b`, `c`.
    fn snap_s(sec: i64, a: f64, b: f64, c: f64) -> Snapshot {
        Snapshot {
            seconds: sec,
            markers: vec![a, b, c],
            drift_rising: false,
            fired_in_run: Vec::new(),
        }
    }
    fn win(window: Vec<Snapshot>) -> Toy {
        Toy {
            window,
            ..Default::default()
        }
    }

    /// `a` turns high at 2000 ms and stays high, sampled `hz` times a second for five seconds: the
    /// timestamps at which `p` adds its points.
    fn add_ticks(p: &CompiledPack, hz: i64) -> Vec<i64> {
        let ticks: Vec<Snapshot> = (0..=5 * hz)
            .map(|i| {
                let ms = i * 1000 / hz;
                snap_s(ms, if ms >= 2000 { 0.9 } else { 0.0 }, 0.0, 0.0)
            })
            .collect();
        (0..ticks.len())
            .filter(|&n| p.evaluate(&win(ticks[..=n].to_vec())).bonus > 0.0)
            .map(|n| ticks[n].seconds)
            .collect()
    }

    const HELD: &str = "timebase milliseconds\n\
        rule r:\n when becomes a high\n then add 20 points for 1 second\n because \"x\"\n";

    /// `for <duration>` keeps an event rule's effect for a duration, not a tick: once at 1 Hz,
    /// four times at 4 Hz, so the weight on the score does not depend on the cadence. Without it,
    /// the edge adds its points on one tick at either rate.
    #[test]
    fn a_held_event_rule_fires_for_its_duration_whatever_the_cadence() {
        let held = pack(HELD);
        assert!(held.simple.is_empty());
        assert_eq!(held.max_hold(), Some(1000));
        assert_eq!(add_ticks(&held, 1), [2000]);
        assert_eq!(add_ticks(&held, 4), [2000, 2250, 2500, 2750]);
        let edge = pack(&HELD.replace(" for 1 second", ""));
        assert_eq!(edge.max_hold(), None);
        assert_eq!(add_ticks(&edge, 1), [2000]);
        assert_eq!(add_ticks(&edge, 4), [2000]);
    }

    /// The longest duration window a pack reads, wherever it sits: a level rule, a state under an
    /// event operator, a branch of `{ or }`. A window in ticks or days does not count, and a pack
    /// with none reports `None`.
    #[test]
    fn the_longest_duration_window_of_a_pack_is_known() {
        let src = "timebase milliseconds\n\
            rule lvl:\n when a high over the last 2 seconds\n then add 1 points\n because \"x\"\n\
            rule ev:\n when becomes (b high at least once over the last 3 seconds) \
            occurs while c high over the last 500 milliseconds\n then add 1 points\n because \"x\"\n\
            rule ticks:\n when a high over the last 10 events\n then add 1 points\n because \"x\"\n";
        assert_eq!(pack(src).max_units_span(), Some(3000));
        let ticks_only = "rule t:\n when a high over the last 10 events\n then add 1 points\n \
            because \"x\"\n";
        assert_eq!(pack(ticks_only).max_units_span(), None);
    }

    /// The reach of a pack is not only its windows: a run-length filter and a lower bound demand a
    /// run or a gap that long, which a shorter window can never show (or, for `less than`, cannot
    /// tell from a run it trimmed). An upper bound demands nothing. Without this a pack could ask
    /// the domain for more history than its window keeps and stay false forever.
    #[test]
    fn the_reach_of_a_pack_counts_filters_and_lower_bounds() {
        let reach = |when: &str| {
            pack(&format!(
                "rule r:\n when {when}\n then add 1 points\n because \"x\"\n"
            ))
            .max_units_span()
        };
        assert_eq!(
            reach("becomes b high during a high for at least 40 seconds"),
            Some(40)
        );
        assert_eq!(
            reach("becomes b high during a high less than 30 seconds"),
            Some(30)
        );
        assert_eq!(
            reach("no becomes b high during a high for at least 25 seconds"),
            Some(25)
        );
        assert_eq!(
            reach("becomes a high precedes by 20 seconds becomes b high"),
            Some(20)
        );
        assert_eq!(reach("a high occurs for 15 seconds while b high"), Some(15));
        assert_eq!(reach("a high overlapping for 10 seconds b high"), Some(10));
        // An upper bound asks for nothing the window must reach.
        assert_eq!(
            reach("becomes a high precedes within 50 seconds becomes b high"),
            None
        );
        assert_eq!(reach("a high overlapping within 50 seconds b high"), None);
        assert_eq!(reach("a high occurs within 50 seconds while b high"), None);
        // The longest path of all, wherever it sits: `first` is judged as of the tick it fired,
        // 3 s back, and its run is 8 s long there.
        assert_eq!(
            reach(
                "becomes a high for at least 8 seconds precedes by 3 seconds \
                 becomes b high over the last 5 seconds"
            ),
            Some(11)
        );
        assert_eq!(
            reach("{ becomes a high or becomes b high less than 12 seconds }"),
            Some(12)
        );
    }

    /// Constructs one behind the other add up, in units and in ticks: the inner one is read as of
    /// the oldest tick the outer one visits. Taking the longest accepted packs whose rules could
    /// never fire.
    #[test]
    fn the_reach_of_nested_constructs_adds_up() {
        let rule = |when: &str, then: &str| {
            pack(&format!(
                "rule r:\n when {when}\n then {then}\n because \"x\"\n"
            ))
        };
        let units = |when: &str| rule(when, "add 1 points").max_units_span();
        assert_eq!(
            units("(a high over the last 10 seconds) over the last 10 seconds"),
            Some(20)
        );
        assert_eq!(
            units("becomes a high over the last 5 seconds for at least 4 seconds"),
            Some(9)
        );
        assert_eq!(
            units(
                "no (becomes b high for at least 3 seconds) during a high for at least 5 seconds"
            ),
            Some(8)
        );
        assert_eq!(
            units(
                "becomes a high precedes by 4 seconds \
                 becomes (b high at least once over the last 6 seconds)"
            ),
            Some(10)
        );
        let held = rule(
            "becomes a high for at least 2 seconds",
            "flag on x for 3 seconds",
        );
        assert_eq!((held.max_hold(), held.max_units_span()), (Some(3), Some(5)));

        let ticks = |when: &str| rule(when, "add 1 points").max_ticks(None);
        assert_eq!(ticks("a high and b high"), 1);
        assert_eq!(ticks("a high over the last 10 events"), 10);
        assert_eq!(
            ticks("(a high over the last 2 events) over the last 3 events"),
            4
        );
        assert_eq!(ticks("becomes a high"), 2);
        assert_eq!(ticks("becomes a high precedes becomes b high"), 3);
        // Durations count once the cadence is known: one tick a day here.
        let day = std::num::NonZeroU32::new(86_400);
        let two_days = rule("a high over the last 48 hours", "add 1 points");
        assert_eq!((two_days.max_ticks(None), two_days.max_ticks(day)), (1, 3));
        let held = rule("becomes a high", "add 1 points for 48 hours");
        assert_eq!(held.max_ticks(day), 3);
    }

    /// A state that needs history to be judged (a run-length filter, a window) is not an edge while
    /// the trimmed window cannot show that it was off before: a plateau older than the window rose
    /// again on every tick, one filter length from the window's edge, and a hold never ended.
    #[test]
    fn a_plateau_older_than_the_window_never_rises_again() {
        let quiet = [
            "becomes a high for at least 2 seconds",
            "becomes (a high over the last 2 seconds)",
            "becomes (a high over the last 3 events)",
            "becomes not (a below 0.35 at least once over the last 2 seconds)",
            "a high occurs for 2 seconds while c high",
            "a high for at least 2 seconds occurs while c high",
            "a high occurs while c high",
        ];
        for when in quiet {
            let p = pack(&format!(
                "rule r:\n when {when}\n then flag on x for 3 seconds\n because \"x\"\n"
            ));
            // `a` and `c` rise at 5 s and stay on; the host keeps `keep` ticks.
            let history: Vec<Snapshot> = (0..60)
                .map(|s| {
                    let v = if s >= 5 { 0.9 } else { 0.0 };
                    snap_s(s, v, 0.0, v)
                })
                .collect();
            let fired = |keep: usize| -> Vec<usize> {
                (0..history.len())
                    .filter(|&n| {
                        let from = (n + 1).saturating_sub(keep);
                        let ctx = Toy {
                            window: history[from..=n].to_vec(),
                            complete: from == 0,
                            ..Default::default()
                        };
                        !p.evaluate(&ctx).fired.is_empty()
                    })
                    .collect()
            };
            // The truth is what the whole history says; a window that covers the reach agrees with
            // it, and a shorter one may miss ticks but never invents any.
            let truth = fired(usize::MAX);
            assert_eq!(truth.len(), 3, "{when}: {truth:?}");
            assert_eq!(fired(8), truth, "{when}");
            for keep in 1..8 {
                let seen = fired(keep);
                assert!(
                    seen.iter().all(|n| truth.contains(n)),
                    "{when}, {keep} ticks kept: {seen:?} against {truth:?}"
                );
            }
        }
    }

    /// With the memory of each run recorded tick by tick, a window that covers the pack's reach
    /// answers as the whole history does, nested operators included, however long a run lasts.
    #[test]
    fn a_run_longer_than_the_window_is_remembered() {
        for when in [
            "no becomes b high during a high",
            "becomes b high occurs while a high",
            "no (becomes b high occurs while c high) during a high",
            "{ becomes b high occurs while a high or no becomes c high during a high }",
        ] {
            let p = pack(&format!(
                "rule r:\n when {when}\n then flag on x\n because \"x\"\n"
            ));
            let keep = p.max_ticks(None) as usize;
            let on = |ranges: &[std::ops::Range<i64>], s: i64| {
                f64::from(u8::from(ranges.iter().any(|r| r.contains(&s))))
            };
            let (mut full, mut window) = (Vec::new(), Vec::new());
            let (mut truth, mut seen) = (Vec::new(), Vec::new());
            for s in 0..60 {
                let snap = snap_s(
                    s,
                    on(&[3..30, 35..60], s),
                    on(&[6..7, 12..13, 41..42, 50..51], s),
                    on(&[10..25, 40..55], s),
                );
                full.push(snap.clone());
                window.push(snap);
                let ctx = |window: &[Snapshot]| Toy {
                    window: window.to_vec(),
                    complete: window.len() == full.len(),
                    ..Default::default()
                };
                let memory = p.fired_in_run(&ctx(&window));
                window.last_mut().unwrap().fired_in_run = memory;
                window.drain(..window.len().saturating_sub(keep));
                if !p.evaluate(&ctx(&window)).fired.is_empty() {
                    seen.push(s);
                }
                if !p.evaluate(&ctx(&full)).fired.is_empty() {
                    truth.push(s);
                }
            }
            assert!(!truth.is_empty() && truth.len() < 50, "{when}: {truth:?}");
            assert_eq!(seen, truth, "{when}, {keep} ticks kept");
        }
        // Nothing to remember, nothing stored.
        let plain = pack("rule r:\n when becomes a high\n then flag on x\n because \"x\"\n");
        assert!(plain.fired_in_run(&win(vec![at(0, 0.9)])).is_empty());
    }

    /// A zero-length span covers no tick whatever its unit: the universal reading is true over
    /// nothing and the existential one false, as the documented table says. The duration form
    /// used to judge the ticks stamped `now` instead, so it depended on the markers.
    #[test]
    fn a_zero_length_window_follows_its_quantifier_in_every_unit() {
        let rule = |window: &str| {
            pack(&format!(
                "rule w:\n when a high {window}\n then add 5 points\n because \"x\"\n"
            ))
        };
        let each_events = rule("over the last 0 events");
        let once_events = rule("at least once over the last 0 events");
        let each_secs = rule("over the last 0 seconds");
        let once_secs = rule("at least once over the last 0 seconds");
        // Whether the tick stamped now is high or low changes nothing.
        for ctx in [win(vec![at(10, 0.1)]), win(vec![at(10, 0.9)])] {
            assert_eq!(each_events.evaluate(&ctx).bonus, 5.0);
            assert_eq!(each_secs.evaluate(&ctx).bonus, 5.0);
            assert_eq!(once_events.evaluate(&ctx).bonus, 0.0);
            assert_eq!(once_secs.evaluate(&ctx).bonus, 0.0);
        }
    }

    /// `less than t` is the other run-length filter: the state holds only while its run is still
    /// shorter than t, so an event inside a young run passes and one inside an older run does not.
    #[test]
    fn a_less_than_filter_admits_only_a_young_run() {
        let p = pack(
            "rule young:\n when becomes b high during a high less than 2 seconds\n then add 7 points\n because \"x\"\n",
        );
        // a has held 1 s when b edges: the run is younger than 2 s -> fires.
        let ctx = win(vec![snap_s(0, 0.9, 0.0, 0.0), snap_s(1, 0.9, 0.9, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 7.0);
        // a has held 2 s: no longer younger than 2 s -> no fire.
        let ctx = win(vec![
            snap_s(0, 0.9, 0.0, 0.0),
            snap_s(1, 0.9, 0.0, 0.0),
            snap_s(2, 0.9, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        // a starts with b: a run of 0 s is younger than anything.
        let ctx = win(vec![snap_s(0, 0.0, 0.0, 0.0), snap_s(1, 0.9, 0.9, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 7.0);
    }

    /// A held flag is raised on EVERY tick of the hold, not only on the edge: a host that acts on
    /// each verdict carrying it acts that many times, which is why the docs say to hold a flag
    /// only where the host reads it as a level.
    #[test]
    fn a_held_flag_is_raised_on_every_tick_of_the_hold() {
        let p = pack(
            "timebase milliseconds\n\
             rule r:\n when becomes a high\n then flag on alarm for 1 second\n because \"x\"\n",
        );
        // a turns high at 2000 ms, sampled at 4 Hz.
        let ticks: Vec<Snapshot> = (0..=20)
            .map(|i| {
                let ms = i * 250;
                snap_s(ms, if ms >= 2000 { 0.9 } else { 0.0 }, 0.0, 0.0)
            })
            .collect();
        let raised: Vec<i64> = (0..ticks.len())
            .filter(|&n| p.evaluate(&win(ticks[..=n].to_vec())).flags == ["alarm"])
            .map(|n| ticks[n].seconds)
            .collect();
        assert_eq!(raised, [2000, 2250, 2500, 2750]);
    }

    /// Two fired dampeners multiply: the outcome carries their product, not the last or the
    /// smallest, so the caller scales the score once by it.
    #[test]
    fn fired_dampen_factors_multiply() {
        let p = pack(
            "rule d1:\n when a high\n then dampen by 0.5\n because \"x\"\n\
             rule d2:\n when b high\n then dampen by 0.8\n because \"y\"\n",
        );
        let both = Toy {
            markers: vec![0.9, 0.9, 0.0],
            ..Default::default()
        };
        let out = p.evaluate(&both);
        assert_eq!(out.dampen, 0.5 * 0.8);
        assert_eq!(out.fired.len(), 2);
        let one = Toy {
            markers: vec![0.9, 0.0, 0.0],
            ..Default::default()
        };
        assert_eq!(p.evaluate(&one).dampen, 0.5);
    }

    /// On a `timebase units` axis a hold is counted in the host's own counter: `for 3 units`
    /// keeps firing while fewer than three units have passed since the edge, whatever the number
    /// of ticks that takes.
    #[test]
    fn a_hold_in_units_counts_the_hosts_counter() {
        let p = pack(
            "timebase units\n\
             rule r:\n when becomes a high\n then add 2 points for 3 units\n because \"x\"\n",
        );
        assert_eq!(p.max_hold(), Some(3));
        assert_eq!(p.timebase, Timebase::Units);
        let adds = |step: i64| {
            // The edge at unit 10, the counter stepping by `step`.
            let ticks: Vec<Snapshot> = (0..=6)
                .map(|i| {
                    let u = 8 + i * step;
                    snap_s(u, if u >= 10 { 0.9 } else { 0.0 }, 0.0, 0.0)
                })
                .collect();
            (0..ticks.len())
                .filter(|&n| p.evaluate(&win(ticks[..=n].to_vec())).bonus > 0.0)
                .map(|n| ticks[n].seconds)
                .collect::<Vec<i64>>()
        };
        assert_eq!(adds(1), [10, 11, 12]);
        // A counter that steps by two: the hold is units, not ticks.
        assert_eq!(adds(2), [10, 12]);
    }

    /// A hold takes its edges from the same rule as every operator: at the oldest tick of a
    /// trimmed window a state already on is no edge, so the hold does not reach it; as the whole
    /// history, that tick is the first observation and the hold runs from it.
    #[test]
    fn a_hold_reads_an_edge_at_the_oldest_tick_of_a_whole_history_only() {
        let p = pack(HELD);
        let on = |ms| snap_s(ms, 0.9, 0.0, 0.0);
        assert_eq!(p.evaluate(&trimmed(vec![on(0), on(250)])).bonus, 0.0);
        assert_eq!(p.evaluate(&trimmed(vec![on(0)])).bonus, 0.0);
        assert_eq!(p.evaluate(&win(vec![on(0), on(250)])).bonus, 20.0);
        assert_eq!(p.evaluate(&win(vec![on(0)])).bonus, 20.0);
    }

    /// A window that lost its older ticks cannot show an edge at its oldest one: a plateau older
    /// than the window is not a rise, however many times the window slides over it. The same ticks
    /// read as the whole history do show one, since the state's first observation is its edge.
    #[test]
    fn a_trimmed_window_has_no_edge_at_its_oldest_tick() {
        // `a` on at the oldest tick, `b` rises now: a 1 s gap in the window, a 10 s gap in truth.
        let p = pack(
            "rule pr:\n when becomes a high precedes within 1 second becomes b high\n then add 6 points\n because \"x\"\n",
        );
        let truth: Vec<Snapshot> = (0..=10)
            .map(|s| snap_s(s, 0.9, if s == 10 { 0.9 } else { 0.0 }, 0.0))
            .collect();
        assert_eq!(p.evaluate(&win(truth.clone())).bonus, 0.0);
        // The host caps its window at 2 ticks: the phantom edge of `a` at 9 s must not fire it.
        assert_eq!(p.evaluate(&trimmed(truth[9..].to_vec())).bonus, 0.0);
        // The same two ticks as the whole history: `a` rose at 9 s, the gap is 1 s.
        assert_eq!(p.evaluate(&win(truth[9..].to_vec())).bonus, 6.0);

        // `b`'s old plateau slides to the oldest tick: an edge there would break the absence.
        let p = pack(
            "rule s:\n when no becomes b high during a high\n then add 3 points\n because \"clean\"\n",
        );
        let slid = vec![
            snap_s(3, 0.9, 0.9, 0.0),
            snap_s(4, 0.9, 0.0, 0.0),
            snap_s(5, 0.9, 0.0, 0.0),
        ];
        assert_eq!(p.evaluate(&trimmed(slid.clone())).bonus, 3.0);
        // As the whole history, b's first observation IS its edge, inside a's run: broken.
        assert_eq!(p.evaluate(&win(slid)).bonus, 0.0);

        // ...and would make a real edge later in the run "not the first".
        let p = pack(
            "rule o:\n when becomes b high occurs while a high\n then add 5 points\n because \"x\"\n",
        );
        let again = vec![
            snap_s(3, 0.9, 0.9, 0.0),
            snap_s(4, 0.9, 0.0, 0.0),
            snap_s(5, 0.9, 0.9, 0.0),
        ];
        assert_eq!(p.evaluate(&trimmed(again.clone())).bonus, 5.0);
        assert_eq!(p.evaluate(&win(again)).bonus, 0.0);
    }

    /// A held rule is explained as of the tick its event fired: the branch that matched then, at
    /// that time, and the hold.
    #[test]
    fn a_held_rule_names_the_tick_its_event_fired() {
        let p = pack(HELD);
        let ctx = win(vec![
            snap_s(1750, 0.0, 0.0, 0.0),
            snap_s(2000, 0.9, 0.0, 0.0),
            snap_s(2250, 0.9, 0.0, 0.0),
            snap_s(2500, 0.9, 0.0, 0.0),
        ]);
        let out = p.evaluate(&ctx);
        assert_eq!(out.fired.len(), 1);
        let e = p.explain(&out.fired[0], &ctx);
        assert_eq!(e.witness.at_seconds, Some(2000));
        assert!(
            e.witness.detail.starts_with("becomes a") && e.witness.detail.contains("held 1000"),
            "{}",
            e.witness.detail
        );
    }

    /// `for` holds an EVENT's effect only, and must last.
    #[test]
    fn a_hold_needs_an_event_and_a_duration() {
        let level =
            parse("rule r:\n when a high\n then add 2 points for 1 second\n because \"x\"\n");
        assert!(
            level
                .unwrap_err()
                .to_string()
                .contains("level rule already fires"),
        );
        let zero = parse(
            "rule r:\n when becomes a high\n then add 2 points for 0 seconds\n because \"x\"\n",
        );
        assert!(zero.unwrap_err().to_string().contains("above 0"));
        // Any effect may be held: a flag stays raised for the duration too.
        let flag = pack(
            "rule r:\n when becomes a high\n then flag on alarm for 2 seconds\n because \"x\"\n",
        );
        assert_eq!(flag.max_hold(), Some(2));
    }

    #[test]
    fn during_fires_every_time_not_just_first() {
        let p = pack(
            "rule d:\n when becomes b high during a high\n then add 4 points\n because \"x\"\n",
        );
        // a holds throughout; b edges at tick 1 and again at tick 3 -> During fires on the SECOND
        // edge too (Occurs would not).
        let ctx = win(vec![
            snap3(0.9, 0.0, 0.0),
            snap3(0.9, 0.9, 0.0),
            snap3(0.9, 0.0, 0.0),
            snap3(0.9, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 4.0);
        // a not holding now -> no fire even though b edges.
        let ctx = win(vec![snap3(0.9, 0.0, 0.0), snap3(0.1, 0.9, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    #[test]
    fn occurs_of_two_states_fires_at_overlap_onset() {
        let p =
            pack("rule o:\n when a high occurs while b high\n then add 3 points\n because \"x\"\n");
        // Onset of the mutual overlap (a already held, b just joined).
        let ctx = win(vec![snap3(0.9, 0.0, 0.0), snap3(0.9, 0.9, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 3.0);
        // Already overlapping at the previous tick -> not the onset.
        let ctx = win(vec![
            snap3(0.9, 0.0, 0.0),
            snap3(0.9, 0.9, 0.0),
            snap3(0.9, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    #[test]
    fn occurs_of_two_states_with_min_overlap_bound() {
        let p = pack(
            "rule o:\n when a high occurs for 2 seconds while b high\n then add 3 points\n because \"x\"\n",
        );
        // Overlap begins at 1 s; fires only once it has lasted >= 2 s (i.e. at 3 s).
        let full = vec![
            snap_s(0, 0.9, 0.0, 0.0),
            snap_s(1, 0.9, 0.9, 0.0),
            snap_s(2, 0.9, 0.9, 0.0),
            snap_s(3, 0.9, 0.9, 0.0),
        ];
        assert_eq!(p.evaluate(&win(full.clone())).bonus, 3.0); // now = 3 s, overlap 2 s
        assert_eq!(p.evaluate(&win(full[..3].to_vec())).bonus, 0.0); // now = 2 s, overlap 1 s
    }

    #[test]
    fn overlapping_fires_when_first_ends_inside_second() {
        let p =
            pack("rule ov:\n when a high overlapping b high\n then add 5 points\n because \"x\"\n");
        // a runs [0,1], b runs [1,2]: b started after a, a ends while b still holds -> fires at 2.
        let ctx = win(vec![
            snap3(0.9, 0.0, 0.0),
            snap3(0.9, 0.9, 0.0),
            snap3(0.0, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 5.0);
        // b started with a (not strictly after) -> not an "overlaps" relation.
        let ctx = win(vec![
            snap3(0.9, 0.9, 0.0),
            snap3(0.9, 0.9, 0.0),
            snap3(0.0, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    /// `overlapping` needs the two states to co-hold for a tick. A `second` that starts on the
    /// tick `first` ends is Allen "meets", not "overlaps": it used to fire, the overlap `[t2,
    /// now-1]` being empty and its negative length passing an absent bound.
    #[test]
    fn overlapping_needs_a_tick_of_co_holding() {
        let p =
            pack("rule ov:\n when a high overlapping b high\n then add 5 points\n because \"x\"\n");
        // a runs [0,1], b starts at 2 as a ends: meets, no overlap.
        let ctx = win(vec![
            snap3(0.9, 0.0, 0.0),
            snap3(0.9, 0.0, 0.0),
            snap3(0.0, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        // b starts at 1 while a still holds, a ends at 3: overlaps.
        let ctx = win(vec![
            snap3(0.9, 0.0, 0.0),
            snap3(0.9, 0.9, 0.0),
            snap3(0.9, 0.9, 0.0),
            snap3(0.0, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 5.0);
        // With a lower bound, the empty overlap must not pass it either.
        let p = pack(
            "rule ov:\n when a high overlapping for 1 second b high\n then add 5 points\n because \"x\"\n",
        );
        let ctx = win(vec![
            snap_s(0, 0.9, 0.0, 0.0),
            snap_s(1, 0.9, 0.0, 0.0),
            snap_s(2, 0.0, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    #[test]
    fn precedes_immediate_with_gap_bound() {
        let p = pack(
            "rule pr:\n when becomes a high precedes within 5 seconds becomes b high\n then add 6 points\n because \"x\"\n",
        );
        // a edges at 1 s, b edges at 3 s: immediate, gap 2 s <= 5 s -> fires.
        let ctx = win(vec![
            snap_s(0, 0.0, 0.0, 0.0),
            snap_s(1, 0.9, 0.0, 0.0),
            snap_s(3, 0.0, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 6.0);
        // Same order but b edges at 10 s: gap 9 s > 5 s -> the bound fails.
        let ctx = win(vec![
            snap_s(0, 0.0, 0.0, 0.0),
            snap_s(1, 0.9, 0.0, 0.0),
            snap_s(10, 0.0, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    #[test]
    fn state_duration_filter_gates_a_during() {
        let p = pack(
            "rule dur:\n when becomes b high during a high for at least 2 seconds\n then add 7 points\n because \"x\"\n",
        );
        // a has held 3 s when b edges -> the filtered state holds -> fires.
        let ctx = win(vec![
            snap_s(0, 0.9, 0.0, 0.0),
            snap_s(1, 0.9, 0.0, 0.0),
            snap_s(3, 0.9, 0.9, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 7.0);
        // a has held only 1 s -> the filtered state does NOT hold yet -> no fire.
        let ctx = win(vec![snap_s(0, 0.9, 0.0, 0.0), snap_s(1, 0.9, 0.9, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    #[test]
    fn or_fires_on_any_and_and_on_completion() {
        let or = pack(
            "rule o:\n when { becomes a high or becomes b high }\n then add 1 points\n because \"x\"\n",
        );
        assert_eq!(
            or.evaluate(&win(vec![snap3(0.0, 0.0, 0.0), snap3(0.9, 0.0, 0.0)]))
                .bonus,
            1.0 // a edges now
        );
        assert_eq!(
            or.evaluate(&win(vec![snap3(0.9, 0.0, 0.0), snap3(0.9, 0.0, 0.0)]))
                .bonus,
            0.0 // no edge now
        );

        let and = pack(
            "rule a:\n when { becomes a high and becomes b high }\n then add 2 points\n because \"x\"\n",
        );
        // a edges at tick 1, b at tick 2: And completes (and fires) at tick 2.
        assert_eq!(
            and.evaluate(&win(vec![
                snap3(0.0, 0.0, 0.0),
                snap3(0.9, 0.0, 0.0),
                snap3(0.9, 0.9, 0.0),
            ]))
            .bonus,
            2.0
        );
        // Only a has edged so far -> not complete.
        assert_eq!(
            and.evaluate(&win(vec![snap3(0.0, 0.0, 0.0), snap3(0.9, 0.0, 0.0)]))
                .bonus,
            0.0
        );
    }

    #[test]
    fn provenance_names_the_matched_branch_and_time() {
        let p = pack(
            "rule o:\n when { becomes a high or becomes b high }\n then add 1 points\n because \"x\"\n",
        );
        // b edges at t = 5 s (a does not) -> the witness points to branch #1, at 5 s.
        let ctx = win(vec![snap_s(0, 0.0, 0.0, 0.0), snap_s(5, 0.0, 0.9, 0.0)]);
        let out = p.evaluate(&ctx);
        assert_eq!(out.fired.len(), 1);
        let w = p.explain(&out.fired[0], &ctx).witness;
        assert!(w.detail.contains("or#1"), "detail: {}", w.detail);
        assert!(w.detail.contains("becomes"), "detail: {}", w.detail);
        assert_eq!(w.at_seconds, Some(5));
    }

    #[test]
    fn provenance_renders_the_operator_and_simple_marker() {
        // Compiled (temporal) rule: the witness renders the operator.
        let d = pack(
            "rule d:\n when becomes b high during a high\n then add 4 points\n because \"x\"\n",
        );
        let ctx = win(vec![snap3(0.9, 0.0, 0.0), snap3(0.9, 0.9, 0.0)]);
        let out = d.evaluate(&ctx);
        let w = d.explain(&out.fired[0], &ctx).witness;
        assert!(w.detail.contains("during"), "detail: {}", w.detail);

        // Simple (fast-path) rule: the witness names the marker and threshold. (A simple rule reads
        // `ctx.marker`, not the window, so set the markers directly.)
        let s = pack("rule s:\n when a above 0.7\n then add 9 points\n because \"x\"\n");
        let ctx = Toy {
            markers: vec![0.9, 0.0, 0.0],
            ..Default::default()
        };
        let out = s.evaluate(&ctx);
        let w = s.explain(&out.fired[0], &ctx).witness;
        assert!(w.detail.contains("a >= 0.7"), "detail: {}", w.detail);

        // The threshold is rendered exactly, never rounded: 0.349 is not 0.35.
        let s = pack("rule s:\n when a above 0.349\n then add 9 points\n because \"x\"\n");
        let out = s.evaluate(&ctx);
        let w = s.explain(&out.fired[0], &ctx).witness;
        assert_eq!(w.detail, "a >= 0.349");
    }

    /// A witness names its markers, and never falls back to an index when the pack named them.
    ///
    /// This is the property the whole `marker_names` table exists for: the witness is the output
    /// whose entire purpose is to be read, so leaking the compiled index there defeats it. The
    /// negative assertion is the one that matters - it is what would catch a future renderer added
    /// without the table.
    #[test]
    fn provenance_names_markers_rather_than_indices() {
        // Level rule over a boolean combination: every leaf must be named.
        let p =
            pack("rule combo:\n when a high and not b high\n then add 3 points\n because \"x\"\n");
        let ctx = Toy {
            markers: vec![0.9, 0.0, 0.0],
            ..Default::default()
        };
        let out = p.evaluate(&ctx);
        let detail = p.explain(&out.fired[0], &ctx).witness.detail;
        assert!(
            detail.contains('a') && detail.contains('b'),
            "detail: {detail}"
        );
        assert!(
            !detail.contains("m0") && !detail.contains("m1"),
            "aucun indice compile ne doit fuir dans la provenance: {detail}"
        );

        // Temporal rule: the operands of a Maloya operator are named too.
        let t = pack(
            "rule temporal:\n when becomes b high during a high\n then add 4 points\n because \"x\"\n",
        );
        let ctx = win(vec![snap3(0.9, 0.0, 0.0), snap3(0.9, 0.9, 0.0)]);
        let out = t.evaluate(&ctx);
        let detail = t.explain(&out.fired[0], &ctx).witness.detail;
        assert!(
            detail.contains("becomes b") && detail.contains("during a"),
            "les operandes sont nommees: {detail}"
        );
        assert!(
            !detail.contains("m0") && !detail.contains("m1"),
            "aucun indice compile ne doit fuir: {detail}"
        );
    }

    /// A group predicate names its members instead of dumping a vector of indices.
    #[test]
    fn provenance_names_group_members() {
        let p = pack(
            "group pair = [a, b]\n\nrule g:\n when any of pair is high\n then add 2 points\n because \"x\"\n",
        );
        let ctx = Toy {
            markers: vec![0.9, 0.0, 0.0],
            ..Default::default()
        };
        let out = p.evaluate(&ctx);
        let detail = p.explain(&out.fired[0], &ctx).witness.detail;
        assert!(detail.contains("any[a, b]"), "detail: {detail}");
    }

    /// A marker the pack never mentions has no name to render, so the witness falls back to the
    /// index rather than to an empty string. Guards the `m{idx}` path staying correct.
    #[test]
    fn an_unreferenced_marker_falls_back_to_its_index() {
        let p = pack("rule s:\n when a above 0.7\n then add 9 points\n because \"x\"\n");
        // `a` is referenced, `b`/`c` are not: only `a` has a name in the table.
        assert_eq!(p.marker_names[0], "a");
        assert!(p.marker_names[1].is_empty(), "b n'est jamais reference");
        assert_eq!(marker_label(&p.marker_names, 1), "m1", "repli sur l'indice");
        assert_eq!(marker_label(&[], 7), "m7", "table absente: repli aussi");
    }

    /// A snapshot with markers `a`, `b`, `c` (indices 0, 1, 2).
    fn snap3(a: f64, b: f64, c: f64) -> Snapshot {
        Snapshot {
            seconds: 0,
            markers: vec![a, b, c],
            drift_rising: false,
            fired_in_run: Vec::new(),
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
        // ...but not when the host trimmed the ticks before it: it may have been on all along.
        assert_eq!(p.evaluate(&trimmed(vec![snap3(0.9, 0.0, 0.0)])).bonus, 0.0);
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

    #[test]
    fn absent_fires_when_the_event_never_occurs_in_the_bounded_state_run() {
        // "b never edged while a has held for >= 2 s." (Cf. tw-space "no kill while under fire".)
        let p = pack(
            "rule s:\n when no becomes b high during a high for at least 2 seconds\n then add 5 points\n because \"suppressed\"\n",
        );
        // a holds from 0 s, b never rises; at 2 s the a-run has lasted 2 s with no b edge -> fires.
        let full = vec![
            snap_s(0, 0.9, 0.0, 0.0),
            snap_s(1, 0.9, 0.0, 0.0),
            snap_s(2, 0.9, 0.0, 0.0),
        ];
        assert_eq!(p.evaluate(&win(full.clone())).bonus, 5.0);
        // Only 1 s of a so far: the duration filter gate is not met -> no fire.
        assert_eq!(p.evaluate(&win(full[..2].to_vec())).bonus, 0.0);
        // b DID edge inside the a-run (tick 1): absence broken over the whole run -> no fire,
        // even though the gate (a held 2 s) is met and b is low again now.
        let broken = vec![
            snap_s(0, 0.9, 0.0, 0.0),
            snap_s(1, 0.9, 0.9, 0.0),
            snap_s(2, 0.9, 0.0, 0.0),
        ];
        assert_eq!(p.evaluate(&win(broken)).bonus, 0.0);
    }

    #[test]
    fn absent_without_bound_holds_from_onset_until_the_event_occurs() {
        let p = pack(
            "rule s:\n when no becomes b high during a high\n then add 3 points\n because \"clean run\"\n",
        );
        // a holds, b has not edged in the run -> fires.
        assert_eq!(
            p.evaluate(&win(vec![snap3(0.9, 0.0, 0.0), snap3(0.9, 0.0, 0.0)]))
                .bonus,
            3.0
        );
        // b edged earlier in the SAME a-run -> broken, no fire even though b is low now.
        assert_eq!(
            p.evaluate(&win(vec![
                snap3(0.9, 0.0, 0.0),
                snap3(0.9, 0.9, 0.0),
                snap3(0.9, 0.0, 0.0),
            ]))
            .bonus,
            0.0
        );
        // a not holding now: the gate fails, no fire.
        assert_eq!(
            p.evaluate(&win(vec![snap3(0.9, 0.0, 0.0), snap3(0.1, 0.0, 0.0)]))
                .bonus,
            0.0
        );
        // the b edge was in a PREVIOUS a-run (a fell in between): the current run is clean -> fires.
        assert_eq!(
            p.evaluate(&win(vec![
                snap3(0.9, 0.9, 0.0),
                snap3(0.1, 0.0, 0.0),
                snap3(0.9, 0.0, 0.0),
            ]))
            .bonus,
            3.0
        );
    }

    /// A context that counts how often the evaluator reaches the root for a population quantile:
    /// every evaluation of an `above population quantile` leaf does, so the count is the number of
    /// leaf evaluations one `evaluate` performed, independent of the machine it runs on.
    struct Counting {
        window: Vec<Snapshot>,
        calls: core::cell::Cell<u64>,
    }
    impl EvalCtx for Counting {
        fn marker(&self, idx: usize) -> f64 {
            self.window.last().map_or(0.0, |s| s.markers[idx])
        }
        fn quantile(&self, _idx: usize, _q: f64) -> f64 {
            self.calls.set(self.calls.get() + 1);
            f64::INFINITY
        }
        fn window(&self) -> &[Snapshot] {
            &self.window
        }
    }

    fn leaf_evaluations(p: &CompiledPack, ticks: usize) -> u64 {
        let ctx = Counting {
            window: (0..ticks)
                .map(|i| snap_s(i as i64, 0.9, 0.9, 0.0))
                .collect(),
            calls: core::cell::Cell::new(0),
        };
        p.evaluate(&ctx);
        ctx.calls.get()
    }

    /// Nested temporal operators re-evaluated each sub-event at every past tick from scratch, so a
    /// few levels of `{ .. and .. }` cost window^depth for ONE tick (1 s at 200 ticks, 10 min at 1000). With the
    /// per-evaluation memo each (sub-expression, tick) pair is computed once: doubling the window
    /// must no more than roughly double the work, and the absolute count stays small.
    #[test]
    fn nested_temporal_operators_evaluate_in_polynomial_time() {
        let leaf = "becomes c above population quantile 0.5";
        let mut e = leaf.to_string();
        for _ in 0..4 {
            e = format!("{{ {e} and {leaf} }}");
        }
        let p = pack(&format!(
            "rule r:\n when {e}\n then add 1 points\n because \"x\"\n"
        ));
        let at_100 = leaf_evaluations(&p, 100);
        let at_200 = leaf_evaluations(&p, 200);
        assert!(at_200 <= 3 * at_100, "{at_100} -> {at_200}");
        // 5 leaves, each read at most at every tick of the window.
        assert!(at_200 <= 2 * 5 * 200, "{at_200}");
    }

    /// The same shape under `no .. during`, which walks back over the state run and evaluates its
    /// event at every tick of it: without the memo each of those re-ran the whole `and` from scratch.
    #[test]
    fn absence_over_nested_events_does_not_compound() {
        let leaf = "becomes c above population quantile 0.5";
        let mut e = leaf.to_string();
        for _ in 0..3 {
            e = format!("{{ {e} and {leaf} }}");
        }
        let p = pack(&format!(
            "rule r:\n when no {e} during b high\n then add 1 points\n because \"x\"\n"
        ));
        let at_100 = leaf_evaluations(&p, 100);
        let at_200 = leaf_evaluations(&p, 200);
        assert!(at_200 <= 3 * at_100, "{at_100} -> {at_200}");
        assert!(at_200 <= 2 * 4 * 200, "{at_200}");
    }

    /// A parenthesised event at the head of a trigger means the same as the bare event.
    #[test]
    fn a_leading_parenthesised_event_evaluates_like_the_bare_one() {
        let p = pack(
            "rule d:\n when (becomes a high) during b high\n then add 4 points\n because \"x\"\n",
        );
        // b holds, a edges now -> fires.
        let ctx = win(vec![snap3(0.0, 0.9, 0.0), snap3(0.9, 0.9, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 4.0);
        // a edges but b does not hold -> no fire.
        let ctx = win(vec![snap3(0.0, 0.0, 0.0), snap3(0.9, 0.0, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    /// Absences and parenthesised events are group members like any other, in any position.
    #[test]
    fn later_group_members_evaluate_as_events() {
        let p = pack(
            "rule g:\n when { becomes a high or no becomes b high during c high }\n then add 2 points\n because \"x\"\n",
        );
        // The first member: a edges now.
        let ctx = win(vec![snap3(0.0, 0.9, 0.0), snap3(0.9, 0.0, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 2.0);
        // The absence: c holds and b never edged in its run, a does not edge.
        let ctx = win(vec![snap3(0.0, 0.0, 0.9), snap3(0.0, 0.0, 0.9)]);
        assert_eq!(p.evaluate(&ctx).bonus, 2.0);
        // Neither: b edged inside the c-run and a does not edge.
        let ctx = win(vec![
            snap3(0.0, 0.0, 0.9),
            snap3(0.0, 0.9, 0.9),
            snap3(0.0, 0.0, 0.9),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);

        let p = pack(
            "rule g:\n when { becomes a high or (becomes b high) }\n then add 1 points\n because \"x\"\n",
        );
        // Only b edges: the parenthesised second member fires the group.
        let ctx = win(vec![snap3(0.0, 0.0, 0.0), snap3(0.0, 0.9, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 1.0);
        let ctx = win(vec![snap3(0.0, 0.9, 0.0), snap3(0.0, 0.9, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    /// A snapshot of marker `a` at time `seconds`.
    fn at(seconds: i64, a: f64) -> Snapshot {
        Snapshot {
            seconds,
            markers: vec![a, 0.0, 0.0],
            drift_rising: false,
            fired_in_run: Vec::new(),
        }
    }

    #[test]
    fn universal_time_window_refuses_a_partial_history() {
        let p = pack(
            "rule w:\n when a high over the last 3 hours\n then add 5 points\n because \"x\"\n",
        );
        // A single snapshot: the span is not covered, so the universal window refuses, exactly as
        // `over the last 3 events` does with one tick.
        assert_eq!(p.evaluate(&win(vec![at(20_000, 0.9)])).bonus, 0.0);
        // History younger than 3 hours, every tick high: still only part of the span.
        assert_eq!(
            p.evaluate(&win(vec![
                at(10_000, 0.9),
                at(15_000, 0.9),
                at(20_000, 0.9)
            ]))
            .bonus,
            0.0
        );
        // History reaching back past the cutoff (20000 - 10800 = 9200): the span is covered and
        // every tick inside it is high. The older tick only proves coverage; it is not judged.
        assert_eq!(
            p.evaluate(&win(vec![
                at(0, 0.1),
                at(10_000, 0.9),
                at(15_000, 0.9),
                at(20_000, 0.9),
            ]))
            .bonus,
            5.0
        );
        // A tick exactly at the cutoff covers the span, and is judged.
        assert_eq!(
            p.evaluate(&win(vec![at(9_200, 0.9), at(20_000, 0.9)]))
                .bonus,
            5.0
        );
        assert_eq!(
            p.evaluate(&win(vec![at(9_200, 0.1), at(20_000, 0.9)]))
                .bonus,
            0.0
        );
        // Covered, but one tick in the span is low.
        assert_eq!(
            p.evaluate(&win(vec![at(0, 0.9), at(10_000, 0.1), at(20_000, 0.9)]))
                .bonus,
            0.0
        );
    }

    #[test]
    fn existential_time_window_answers_from_a_partial_history() {
        let p = pack(
            "rule w:\n when a high at least once over the last 3 hours\n then add 5 points\n because \"x\"\n",
        );
        assert_eq!(p.evaluate(&win(vec![at(20_000, 0.9)])).bonus, 5.0);
        assert_eq!(
            p.evaluate(&win(vec![at(15_000, 0.9), at(20_000, 0.1)]))
                .bonus,
            5.0
        );
        // The only high tick is older than the span: it does not count.
        assert_eq!(
            p.evaluate(&win(vec![at(0, 0.9), at(20_000, 0.1)])).bonus,
            0.0
        );
    }

    #[test]
    fn nested_windows_see_the_history_as_of_each_tick() {
        let always = || win((0..5).map(|t| at(t, 0.9)).collect());
        let p = pack(
            "rule n:\n when (a high over the last 2 events) over the last 2 events\n then add 5 points\n because \"x\"\n",
        );
        assert_eq!(p.evaluate(&always()).bonus, 5.0);
        // The inner window needs 2 ticks as of the OLDER of the two outer ticks: 3 in all.
        assert_eq!(p.evaluate(&win(vec![at(0, 0.9), at(1, 0.9)])).bonus, 0.0);
        assert_eq!(
            p.evaluate(&win(vec![at(0, 0.9), at(1, 0.9), at(2, 0.9)]))
                .bonus,
            5.0
        );
        // The inner window at the older outer tick reaches a low tick: false.
        assert_eq!(
            p.evaluate(&win(vec![at(0, 0.1), at(1, 0.9), at(2, 0.9)]))
                .bonus,
            0.0
        );
        let p = pack(
            "rule n:\n when (a high over the last 2 events) at least once over the last 2 events\n then add 5 points\n because \"x\"\n",
        );
        assert_eq!(p.evaluate(&always()).bonus, 5.0);
        assert_eq!(
            p.evaluate(&win(vec![at(0, 0.1), at(1, 0.9), at(2, 0.9)]))
                .bonus,
            5.0
        );
    }

    #[test]
    fn none_high_is_the_negation_of_any_high_even_with_nan() {
        let any = pack(
            "rule r:\n when any of g is high\n then add 1 points\n because \"x\"\n\
             group g = [a, b]\n",
        );
        let none = pack(
            "rule r:\n when none of g is high\n then add 1 points\n because \"x\"\n\
             group g = [a, b]\n",
        );
        for markers in [
            vec![f64::NAN, 0.0, 0.0],
            vec![f64::NAN, 0.9, 0.0],
            vec![f64::NAN, f64::NAN, 0.0],
            vec![0.1, 0.1, 0.0],
            vec![0.9, 0.1, 0.0],
        ] {
            let ctx = Toy {
                markers: markers.clone(),
                ..Default::default()
            };
            assert_ne!(
                any.evaluate(&ctx).bonus,
                none.evaluate(&ctx).bonus,
                "any/none disagree on {markers:?}"
            );
        }
        // NaN is not high: with the other marker low, `none of` holds.
        let ctx = Toy {
            markers: vec![f64::NAN, 0.0, 0.0],
            ..Default::default()
        };
        assert_eq!(none.evaluate(&ctx).bonus, 1.0);
    }

    // ---- categorical markers ----------------------------------------------------------------

    /// `a` numeric (0), `state` categorical (1), `radio` categorical (2).
    struct Squad;
    impl IndicatorRegistry for Squad {
        fn marker_index(&self, name: &str) -> Option<usize> {
            ["a", "state", "radio"].iter().position(|m| *m == name)
        }
        fn marker_count(&self) -> usize {
            3
        }
        fn marker_values(&self, idx: usize) -> Option<Vec<&str>> {
            match idx {
                1 => Some(vec!["searching", "engaged", "fleeing", "destroyed"]),
                2 => Some(vec!["off", "on"]),
                _ => None,
            }
        }
    }

    const SEARCHING: f64 = 0.0;
    const ENGAGED: f64 = 1.0;
    const FLEEING: f64 = 2.0;
    const DESTROYED: f64 = 3.0;

    fn squad(when: &str) -> CompiledPack {
        let src = format!("rule r:\n when {when}\n then add 1 points\n because \"x\"\n");
        compile(&resolve(&parse(&src).unwrap(), &Squad).unwrap())
    }

    /// A tick at `sec` with `state` and `radio` codes (and `a` at 0).
    fn sq(sec: i64, state: f64, radio: f64) -> Snapshot {
        snap_s(sec, 0.0, state, radio)
    }

    fn fires_now(p: &CompiledPack, state: f64) -> bool {
        p.evaluate(&Toy {
            markers: vec![0.0, state, 0.0],
            ..Default::default()
        })
        .bonus
            == 1.0
    }

    #[test]
    fn is_matches_the_exact_code_only() {
        let p = squad("state is engaged");
        // Never the fast path: that one is a `>=` threshold.
        assert!(p.simple.is_empty());
        assert!(fires_now(&p, ENGAGED));
        for other in [SEARCHING, FLEEING, DESTROYED] {
            assert!(!fires_now(&p, other), "{other}");
        }
        // The first value is code 0, and -0.0 is 0.0.
        assert!(fires_now(&squad("state is searching"), SEARCHING));
        assert!(fires_now(&squad("state is searching"), -0.0));
    }

    /// NaN and non-integral values match nothing, rather than the nearest value.
    #[test]
    fn nan_and_non_integral_codes_match_no_value() {
        for v in ["searching", "engaged", "fleeing", "destroyed"] {
            let p = squad(&format!("state is {v}"));
            for bad in [
                f64::NAN,
                0.5,
                1.0 + f64::EPSILON,
                1.0 - f64::EPSILON / 2.0,
                2.999,
                f64::INFINITY,
                -1.0,
                4.0,
            ] {
                assert!(!fires_now(&p, bad), "{v} matched {bad}");
            }
        }
        // ...so `not` of a test on such a slot holds: it is not engaged.
        assert!(fires_now(&squad("not state is engaged"), f64::NAN));
        assert!(fires_now(&squad("not state is engaged"), 1.5));
    }

    #[test]
    fn becomes_is_the_rising_edge_of_a_value() {
        let p = squad("becomes state is engaged");
        let run = |codes: &[f64]| {
            p.evaluate(&win(codes
                .iter()
                .enumerate()
                .map(|(i, c)| sq(i as i64, *c, 0.0))
                .collect()))
                .bonus
                == 1.0
        };
        assert!(run(&[SEARCHING, ENGAGED]));
        assert!(!run(&[ENGAGED, ENGAGED]));
        assert!(!run(&[ENGAGED, FLEEING]));
        assert!(run(&[ENGAGED, FLEEING, ENGAGED]));
        // No predecessor: a holding state counts as an edge, as for any state.
        assert!(run(&[ENGAGED]));
        // From an undefined code to engaged is an edge too: NaN was not engaged.
        assert!(run(&[f64::NAN, ENGAGED]));
        assert!(!run(&[]));
    }

    #[test]
    fn a_categorical_state_over_a_window() {
        let p = squad("state is engaged over the last 3 events");
        let w = |codes: &[f64]| {
            win(codes
                .iter()
                .enumerate()
                .map(|(i, c)| sq(i as i64, *c, 0.0))
                .collect())
        };
        assert_eq!(
            p.evaluate(&w(&[SEARCHING, ENGAGED, ENGAGED, ENGAGED]))
                .bonus,
            1.0
        );
        assert_eq!(p.evaluate(&w(&[ENGAGED, FLEEING, ENGAGED])).bonus, 0.0);
        assert_eq!(p.evaluate(&w(&[ENGAGED, f64::NAN, ENGAGED])).bonus, 0.0);
        let p = squad("state is destroyed at least once over the last 3 events");
        assert_eq!(
            p.evaluate(&w(&[DESTROYED, SEARCHING, SEARCHING])).bonus,
            1.0
        );
        assert_eq!(
            p.evaluate(&w(&[DESTROYED, SEARCHING, SEARCHING, SEARCHING]))
                .bonus,
            0.0
        );
    }

    #[test]
    fn a_categorical_state_under_a_duration_filter() {
        let p = squad("becomes radio is on during state is engaged for at least 2 seconds");
        // Engaged since 0 s, radio comes on at 3 s: the filtered state holds.
        let ctx = win(vec![
            sq(0, ENGAGED, 0.0),
            sq(1, ENGAGED, 0.0),
            sq(3, ENGAGED, 1.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 1.0);
        // Engaged for 1 s only.
        let ctx = win(vec![
            sq(0, SEARCHING, 0.0),
            sq(2, ENGAGED, 0.0),
            sq(3, ENGAGED, 1.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        // A switch of value breaks the run, as a numeric state dropping would.
        let ctx = win(vec![
            sq(0, ENGAGED, 0.0),
            sq(1, FLEEING, 0.0),
            sq(3, ENGAGED, 1.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    #[test]
    fn categorical_edges_feed_precedes() {
        let p =
            squad("becomes state is engaged precedes within 5 seconds becomes state is destroyed");
        let ctx = win(vec![
            sq(0, SEARCHING, 0.0),
            sq(1, ENGAGED, 0.0),
            sq(4, DESTROYED, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 1.0);
        // Too late.
        let ctx = win(vec![
            sq(0, SEARCHING, 0.0),
            sq(1, ENGAGED, 0.0),
            sq(9, DESTROYED, 0.0),
        ]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
        // Destroyed straight from searching: nothing preceded it.
        let ctx = win(vec![sq(0, SEARCHING, 0.0), sq(1, DESTROYED, 0.0)]);
        assert_eq!(p.evaluate(&ctx).bonus, 0.0);
    }

    /// The witness names the value, never its code.
    #[test]
    fn provenance_names_the_value_not_its_code() {
        let p = squad("becomes state is engaged during radio is on");
        let ctx = win(vec![sq(0, SEARCHING, 1.0), sq(5, ENGAGED, 1.0)]);
        let out = p.evaluate(&ctx);
        assert_eq!(out.fired.len(), 1);
        let w = p.explain(&out.fired[0], &ctx).witness;
        assert_eq!(w.detail, "becomes state is engaged during radio is on");
        assert_eq!(w.at_seconds, Some(5));

        let p = squad("not state is destroyed and a high");
        let ctx = Toy {
            markers: vec![0.9, FLEEING, 0.0],
            ..Default::default()
        };
        let out = p.evaluate(&ctx);
        let detail = p.explain(&out.fired[0], &ctx).witness.detail;
        assert_eq!(detail, "(not state is destroyed and a>=0.35)");
        // No table (a pack built by hand): the code, marked as one.
        assert_eq!(value_label(&[], 1, 2), "#2");
    }
}
