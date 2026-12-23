//! The GENERIC marker-driven domain: a [`Domain`] whose behaviour is configured with data instead
//! of written in Rust.
//!
//! Every domain so far (gambling, fraud, and the tw-space game director) is a hand-written Rust
//! implementation of the [`Domain`] trait. That is the right shape for a domain with real
//! arithmetic of its own, but it puts a floor under who can use the core: a host that cannot
//! compile Rust cannot bring a domain at all, so it is limited to whatever someone compiled for it
//! in advance. This crate removes that floor. The host declares its markers and how each one is
//! maintained (raw, or smoothed by an [`Ema`]), points one of them at a [`PageHinkley`] detector,
//! and supplies a `.rules` pack. The core keeps the state and does the detecting; the host only
//! pushes numbers.
//!
//! It is a domain like `tw-gambling` and `tw-fraud`, so it sits next to them on top of `tw-core`,
//! not inside it: the core keeps the stream and the primitives, `tw-lang` the languages (the
//! `.domain` parser included), and this crate wires them from a declaration. A Rust host depends on it directly; a C or
//! C++ host reaches the same code through `tw-ffi`, which re-exports it as `tw_ffi::domain`.
//!
//! What stays in the core, and this is the point: the PRIMITIVES. Smoothing, drift detection,
//! windowing and banding are core-owned and stay core-owned - only their WIRING becomes data. A
//! host that pushed pre-smoothed values would be reimplementing the core in C++, badly, and the
//! determinism guarantee would leave with it.
//!
//! Arithmetic between markers is declared, not pushed: a `.domain` may compute a marker from the
//! ones declared above it (`marker ping = pings > 0`, `marker sweep = sum of pings over 20
//! seconds`, see `tw_lang::formula`). The host pushes its raw observations, the pushed slots; the
//! computed markers take the indices after them and this crate evaluates them each tick, in file
//! order, before their own smoothing, so the whole derivation lives in the reviewed text and the
//! explanation can print it.

use std::collections::HashMap;

use tw_core::{
    Domain, Ema, Event, PageHinkley, WindowSum, fuse_parts, half_life_alpha, level_with,
};
use tw_lang::{
    AxisLength, CompiledPack, DomainSpec, EvalCtx, IndicatorRegistry, MarkerType, Snapshot,
    Timebase,
};
use tw_lang::{Formula, RuleRef, eval_expr, trigger_markers};

/// How the core maintains one marker across the stream.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Smoothing {
    /// The pushed value is used as-is. For impulses (1.0 on the tick something happened) and for
    /// values the host already derives itself.
    Raw,
    /// The core keeps an [`Ema`] for this marker and the rules see the SMOOTHED value. This is the
    /// usual choice for a rate or a level: it is what turns a jittery per-event signal into a state
    /// an interval operator can reason about. The alpha is per TICK, so its speed depends on the
    /// push cadence.
    Ema { alpha: f64 },
    /// An [`Ema`] on the host's AXIS: the weight of a value halves every `half_life` (seconds, or
    /// units on a `timebase units` axis), whatever the push
    /// cadence (the alpha of each tick comes from the time since the previous one,
    /// [`half_life_alpha`]). A host can change its cadence without retuning the marker.
    HalfLife { half_life: AxisLength },
}

/// One declared marker: the name the `.rules` pack refers to, how it is maintained, and its share
/// of the weighted base score.
#[derive(Clone, Debug)]
pub struct MarkerSpec {
    pub name: String,
    pub smoothing: Smoothing,
    /// Share of the base score (before the rule bonus). `0.0` means the marker exists only for the
    /// rules to reason about and contributes nothing to the score - the normal case for impulses.
    pub weight: f64,
}

impl MarkerSpec {
    /// A raw, unweighted marker: the default shape for an impulse.
    pub fn raw(name: impl Into<String>) -> Self {
        MarkerSpec {
            name: name.into(),
            smoothing: Smoothing::Raw,
            weight: 0.0,
        }
    }

    /// A smoothed marker carrying `weight` of the base score.
    pub fn smoothed(name: impl Into<String>, alpha: f64, weight: f64) -> Self {
        MarkerSpec {
            name: name.into(),
            smoothing: Smoothing::Ema { alpha },
            weight,
        }
    }
}

/// Which marker feeds the drift detector, and how sensitive it is.
#[derive(Clone, Copy, Debug)]
pub struct DriftSpec {
    /// Index into [`Config::markers`]. The detector reads this marker's MAINTAINED value (post-Ema
    /// if it is smoothed), which is normally what you want: drift on a raw impulse series is noise.
    /// Must name an existing marker: [`MarkerDomain::new`] refuses an index past the table, which
    /// would otherwise feed the detector a silent 0 on every tick.
    pub marker: usize,
    pub delta: f64,
    pub lambda: f64,
    /// Whether a declared change point re-bases the detector on the regime it just found
    /// ([`PageHinkley::with_restart`]).
    ///
    /// `true` is what the core itself defaults to, and what a host reading `drift rising` as a
    /// per-tick boolean needs: one break, one signal. `false` keeps the whole history as the
    /// reference, so the same break keeps tripping the detector and the rules see a flickering
    /// STATE where the pack says EVENT - useful only if the question really is "has this subject
    /// ever escalated".
    pub restart_on_signal: bool,
}

/// The tick cap of a window declared as a duration (`window 96 seconds`): the span decides what the
/// window holds, and this only bounds memory if a host pushes far faster than its pack expects.
pub const SPAN_TICK_CAP: usize = 65_536;

/// Everything the host declares. One `Config` plus one `.rules` pack is a complete domain.
#[derive(Clone, Debug)]
pub struct Config {
    pub markers: Vec<MarkerSpec>,
    /// The single drift channel the DSL exposes as `drift_rising`. `None` disables it.
    pub drift: Option<DriftSpec>,
    /// How many ticks of history the windowed and temporal operators can see. Must cover the widest
    /// window any rule in the pack asks for, or those rules can never match: [`MarkerDomain::new`]
    /// refuses a pack that COUNTS more ticks than this ([`CompiledPack::max_ticks`]), and cannot
    /// check its durations without knowing the cadence. At least 1:
    /// [`MarkerDomain::new`] refuses 0, which would trim away the tick just recorded and hand the
    /// pack an empty window every time (the C setter never writes 0, the `.domain` parser refuses
    /// it, and a Rust host gets the same answer here).
    pub window_cap: usize,
    /// Smoothing of the fused score itself: how fast the verdict is allowed to move, per tick.
    pub score_alpha: f64,
    /// The same smoothing on the host's axis: when set, it replaces `score_alpha`.
    pub score_half_life: Option<AxisLength>,
    /// How much of the host's axis the windowed and temporal operators can see: when set, the
    /// window keeps the ticks within the span of the PREVIOUS tick plus the one before them (an edge
    /// compares two ticks, and each must be judged over the whole span), and `window_cap` only bounds memory (a host pushing far faster
    /// than expected cannot grow the window without limit). [`MarkerDomain::new`] refuses a pack
    /// that reaches back further than the span ([`CompiledPack::max_units_span`]).
    pub window_span: Option<AxisLength>,
    /// The `.domain` declaration this config was built from ([`Config::from_domain`]), or `None`
    /// for a config declared marker by marker. When present, `markers` mirrors its slot table one
    /// for one, the pack is compiled against it (so selectors such as `drone(any) state` and
    /// categorical tests such as `d1.state is engaged` resolve), and its categorical slots only
    /// accept the codes of their value sets ([`Config::value_count`]).
    pub domain: Option<DomainSpec>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            markers: Vec::new(),
            drift: None,
            window_cap: 64,
            score_alpha: 0.25,
            score_half_life: None,
            window_span: None,
            domain: None,
        }
    }
}

impl Config {
    /// A config built from a parsed `.domain`: one marker per slot, in [`DomainSpec::slots`] order
    /// (the order the host pushes values in), maintained as the domain declares it. A numeric
    /// marker with `smoothed by` is smoothed with that alpha per tick, one with `smoothed with
    /// half-life` on the time axis ([`Smoothing::HalfLife`]), raw otherwise, and carries its
    /// `weight` (0 by default); a categorical marker is raw with weight 0, since its value is a
    /// code, not a magnitude. The slot declaring `drift` (the parser allows at most one) feeds the
    /// drift detector, restarting on signal unless the text says `no restart` (`restart`, or
    /// nothing, keeps the core's default). Host metadata (`with`, `host`) stays in the spec and
    /// changes nothing here: the core never reads it. The domain-level
    /// settings `window <ticks>` and `score smoothed by <alpha>` set [`Config::window_cap`] and
    /// [`Config::score_alpha`]; their duration forms, `window <duration>` and `score smoothed with
    /// half-life <duration>`, set [`Config::window_span`] (with [`SPAN_TICK_CAP`] as the tick cap)
    /// and [`Config::score_half_life`]; a text that does not declare them keeps the defaults (64
    /// ticks, 0.25). The parser has already checked them, with the bounds the C setters apply, and the
    /// setters still override them.
    pub fn from_domain(spec: DomainSpec) -> Self {
        let mut markers = Vec::with_capacity(spec.index_count());
        let mut drift = None;
        // The pushed slots, then the computed markers: one `MarkerSpec` per index.
        for i in 0..spec.index_count() {
            let decl = spec.slot_marker(i).expect("chaque indice a sa declaration");
            let name = spec.marker_name(i).expect("chaque indice a son nom");
            markers.push(match &decl.ty {
                MarkerType::Categorical(_) => MarkerSpec::raw(name),
                MarkerType::Numeric(n) => {
                    if let Some(d) = n.drift {
                        drift = Some(DriftSpec {
                            marker: i,
                            delta: d.delta,
                            lambda: d.lambda,
                            restart_on_signal: d.restart.unwrap_or(true),
                        });
                    }
                    let smoothing = match (n.alpha, n.half_life) {
                        (Some(alpha), _) => Smoothing::Ema { alpha },
                        (None, Some(half_life)) => Smoothing::HalfLife { half_life },
                        (None, None) => Smoothing::Raw,
                    };
                    MarkerSpec {
                        name: name.to_string(),
                        smoothing,
                        weight: n.weight,
                    }
                }
            });
        }
        let defaults = Config::default();
        let window_cap = match (spec.window, spec.window_span) {
            (Some(ticks), _) => ticks,
            (None, Some(_)) => SPAN_TICK_CAP,
            (None, None) => defaults.window_cap,
        };
        Config {
            markers,
            drift,
            window_cap,
            score_alpha: spec.score_alpha.unwrap_or(defaults.score_alpha),
            score_half_life: spec.score_half_life,
            window_span: spec.window_span,
            domain: Some(spec),
        }
    }

    /// How many values a host pushes each tick: the pushed slots of the `.domain`, or every marker
    /// of a config declared marker by marker. The computed markers of a `.domain` are the indices
    /// from here to `markers.len()`.
    pub fn pushed_count(&self) -> usize {
        self.domain
            .as_ref()
            .map_or(self.markers.len(), DomainSpec::pushed_count)
    }

    /// The size of the value set of marker `idx` if it is categorical, `None` if it is numeric or
    /// the config has no domain. A categorical marker takes the codes `0..n`: its value's index in
    /// the set, as an `f64`.
    pub fn value_count(&self, idx: usize) -> Option<usize> {
        self.domain
            .as_ref()?
            .slot_marker(idx)?
            .values()
            .map(<[_]>::len)
    }

    /// Checks every parameter the core primitives assert on: each alpha in `(0, 1]` ([`Ema`]),
    /// each half-life and the window span finite and above 0 ([`half_life_alpha`]), and the drift
    /// detector's `delta >= 0` and `lambda > 0`, both finite ([`PageHinkley`]). Also the shape
    /// of the table itself, which the C ABI checks setter by setter and a Rust host building a
    /// `Config` by hand (tw-scaphe, tw-space) would otherwise get no answer on: a `window_cap` of
    /// at least 1, each marker name declared once (the pack binds names to indices, so a name
    /// twice means a rule reading the wrong slot), each weight finite and not negative (a NaN
    /// weight poisons every score, a negative one subtracts evidence), and a drift index inside
    /// the table.
    fn validate(&self) -> Result<(), String> {
        let alpha_ok = |a: f64| a > 0.0 && a <= 1.0;
        let duration_ok = |d: f64| d.is_finite() && d > 0.0;
        if self.window_cap == 0 {
            return Err("window_cap doit etre >= 1, recu 0".to_string());
        }
        for (i, m) in self.markers.iter().enumerate() {
            if let Some(j) = self.markers[..i].iter().position(|p| p.name == m.name) {
                return Err(format!(
                    "le marqueur {} est declare deux fois (indices {j} et {i})",
                    m.name
                ));
            }
            if !(m.weight.is_finite() && m.weight >= 0.0) {
                return Err(format!(
                    "le poids du marqueur {} doit etre fini et >= 0, recu {}",
                    m.name, m.weight
                ));
            }
        }
        if let Some(d) = &self.drift
            && d.marker >= self.markers.len()
        {
            return Err(format!(
                "l'indice de derive {} est hors de la table ({} marqueurs)",
                d.marker,
                self.markers.len()
            ));
        }
        if !alpha_ok(self.score_alpha) {
            return Err(format!(
                "score_alpha doit etre dans ]0, 1], recu {}",
                self.score_alpha
            ));
        }
        if let Some(h) = self.score_half_life
            && !duration_ok(h.value())
        {
            return Err(format!(
                "la demi-vie du score doit etre finie et > 0, recu {h:?}"
            ));
        }
        if let Some(w) = self.window_span
            && !duration_ok(w.value())
        {
            return Err(format!(
                "la duree de la fenetre doit etre finie et > 0, recu {w:?}"
            ));
        }
        for m in &self.markers {
            match m.smoothing {
                Smoothing::Ema { alpha } if !alpha_ok(alpha) => {
                    return Err(format!(
                        "l'alpha du marqueur {} doit etre dans ]0, 1], recu {alpha}",
                        m.name
                    ));
                }
                Smoothing::HalfLife { half_life } if !duration_ok(half_life.value()) => {
                    return Err(format!(
                        "la demi-vie du marqueur {} doit etre finie et > 0, recu {half_life:?}",
                        m.name
                    ));
                }
                _ => {}
            }
        }
        if let Some(spec) = &self.domain {
            let mirrors = spec.index_count() == self.markers.len()
                && self
                    .markers
                    .iter()
                    .enumerate()
                    .all(|(i, m)| spec.marker_name(i) == Some(m.name.as_str()));
            if !mirrors {
                return Err(
                    "les marqueurs ne correspondent plus aux emplacements du domaine".to_string(),
                );
            }
            for (i, m) in self.markers.iter().enumerate() {
                if self.value_count(i).is_some()
                    && (m.smoothing != Smoothing::Raw || m.weight != 0.0)
                {
                    return Err(format!(
                        "le marqueur categoriel {} doit rester brut et de poids nul",
                        m.name
                    ));
                }
            }
            if let Some(d) = &self.drift
                && self.value_count(d.marker).is_some()
            {
                return Err(format!(
                    "la derive ne peut pas suivre le marqueur categoriel {}",
                    self.markers[d.marker].name
                ));
            }
        }
        if let Some(d) = &self.drift {
            if !(d.delta.is_finite() && d.delta >= 0.0) {
                return Err(format!("delta doit etre fini et >= 0, recu {}", d.delta));
            }
            if !(d.lambda.is_finite() && d.lambda > 0.0) {
                return Err(format!("lambda doit etre fini et > 0, recu {}", d.lambda));
            }
        }
        Ok(())
    }

    /// Index of a marker by name, for the DSL registry.
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.markers.iter().position(|m| m.name == name)
    }
}

/// The registry that binds `.rules` marker names to indices. Built from [`Config`], so the pack and
/// the host agree on names by construction. A config built from a `.domain` also reports its value
/// sets and its domain, so categorical tests and selectors compile; a config declared marker by
/// marker has neither, and a selector in its pack is the core's "needs a domain" error.
pub struct Registry<'a>(pub &'a Config);

impl IndicatorRegistry for Registry<'_> {
    fn marker_index(&self, name: &str) -> Option<usize> {
        self.0.index_of(name)
    }
    fn marker_count(&self) -> usize {
        self.0.markers.len()
    }
    fn marker_values(&self, idx: usize) -> Option<Vec<&str>> {
        self.0.domain.as_ref()?.marker_values(idx)
    }
    fn domain(&self) -> Option<&DomainSpec> {
        self.0.domain.as_ref()
    }
}

/// One tick pushed by the host: the raw value of every PUSHED marker, for one subject
/// ([`Config::pushed_count`] values, in slot order; the computed markers are not pushed).
#[derive(Clone, Debug)]
pub struct Sample {
    pub subject: String,
    /// Host time, in the unit the pack declared with `timebase` (seconds unless it says otherwise).
    /// The temporal operators' bounds live on this axis, so it must advance for `precedes within N
    /// seconds` and `during ... for at least N seconds` to mean anything - and it must advance in
    /// the DECLARED unit, or those bounds quietly mean something else. Compare
    /// [`MarkerDomain::timebase`] against what you actually stamp.
    pub ts: i64,
    pub raw: Vec<f64>,
}

impl Event for Sample {
    fn account(&self) -> &str {
        &self.subject
    }
    fn timestamp(&self) -> i64 {
        self.ts
    }
}

/// What the host gets back for a tick.
#[derive(Clone, Debug, Default)]
pub struct Verdict {
    /// Weighted sum of the maintained marker values, before the rule bonus (`0..=1` if the weights
    /// sum to 1 and the markers are normalised - the host's responsibility, not the core's).
    pub base: f64,
    /// Capped bonus contributed by the rules that fired.
    pub bonus: f64,
    /// Product of the dampening factors of the rules that fired (1.0 if none).
    pub dampen: f64,
    /// The fused, smoothed, dampened score, `0..=100`.
    pub score: f64,
    /// The banding of `score`: [`tw_core::level_of`], or the domain's own `bands` with their
    /// hysteresis ([`tw_core::level_with`]).
    pub level: u8,
    /// The drift detector fired on this tick.
    pub drift: bool,
    /// How many rules fired. Counted from the outcome itself rather than re-derived from `why`,
    /// whose rendering is for humans and carries no guarantee about its separators.
    pub fired: usize,
    /// Channel names raised by fired `flag` effects: the host's decision hooks.
    pub flags: Vec<String>,
    /// Named numbers published by fired `set` effects: the QUANTIFIED decision hooks. Same
    /// contract as `flags` - the core does not know what any of them mean.
    pub directives: Vec<(String, f64)>,
    /// Rendered provenance of every rule that fired: `id[witness @ Ns]`, joined. Empty if none.
    pub why: String,
}

/// Per-subject state. The core owns all of it; the host never sees it.
#[derive(Default)]
pub struct State {
    /// One [`Ema`] per marker (unused entries stay idle for raw markers).
    emas: Vec<Ema>,
    /// One [`WindowSum`] per marker (idle for every marker that is not a `sum ... over`).
    sums: Vec<WindowSum>,
    drift: Option<PageHinkley>,
    score_ema: Ema,
    /// Maintained (post-smoothing) values of the current tick.
    values: Vec<f64>,
    /// Recent ticks. A `Vec`, not a `VecDeque`, deliberately: [`EvalCtx::window`] hands out a
    /// contiguous slice, so a deque would force a full copy of the window on EVERY tick just to
    /// make it contiguous. Trimming a `Vec` from the front is one memmove of the tail and copies no
    /// snapshot at all.
    window: Vec<Snapshot>,
    tick: i64,
    /// The previous tick's timestamp: the time a half-life smoothing decays over, and the floor
    /// the next stamp must not go under (see [`State::late_events`]).
    last_ts: Option<i64>,
    /// Samples refused because their stamp was older than the subject's previous one. The window
    /// is kept sorted by stamp (the trim and every temporal operator assume it), so an
    /// out-of-order tick is dropped rather than slotted in, and counted here instead, as
    /// `GamblingState::late_events` does: a non-zero value means the host's feed is not ordered
    /// per subject. An equal stamp is accepted, as the C ABI accepts it.
    pub late_events: u64,
    /// Samples refused because they carried the wrong number of values: not
    /// [`Config::pushed_count`]. Padding a short sample with zeros, or ignoring the tail of a
    /// long one, would score a tick the host never meant to push; a non-zero value means the
    /// host's push and the `.domain` it loaded disagree on the slot table.
    pub malformed_events: u64,
    /// The last verdict, kept so the host can read it back after the fact without holding a
    /// pointer into Rust memory.
    pub last: Verdict,
}

impl State {
    /// The timestamp of the last sample this subject took, `None` before its first. [`ingest`]
    /// refuses a sample older than it (the engine requires non-decreasing timestamps per subject,
    /// or the window would hold its ticks out of order) and counts the refusal in
    /// [`State::late_events`]; the C ABI reads it to refuse the same sample before the call, so
    /// its return value says so. A host that wants to warn before pushing can compare against
    /// it too.
    ///
    /// [`ingest`]: Domain::ingest
    pub fn last_ts(&self) -> Option<i64> {
        self.last_ts
    }
}

/// The evaluation context handed to the DSL for one tick.
struct Ctx<'a> {
    values: &'a [f64],
    drift_rising: bool,
    window: &'a [Snapshot],
    /// Whether `window` still holds every tick of the subject's history. Once the cap or the
    /// span has trimmed it, the oldest tick has a predecessor the evaluator cannot see, so a
    /// state holding there is not an edge (see `EvalCtx::window_is_complete`): without this a
    /// marker high since before the window "rose" again at the oldest tick on every tick.
    complete: bool,
}

impl EvalCtx for Ctx<'_> {
    fn window_is_complete(&self) -> bool {
        self.complete
    }
    fn marker(&self, idx: usize) -> f64 {
        self.values.get(idx).copied().unwrap_or(0.0)
    }
    fn drift_rising(&self) -> bool {
        self.drift_rising
    }
    fn window(&self) -> &[Snapshot] {
        self.window
    }
    fn now_seconds(&self) -> i64 {
        self.window.last().map(|s| s.seconds).unwrap_or(0)
    }
}

/// The configured domain: a [`Config`] and the pack compiled against it.
pub struct MarkerDomain {
    config: Config,
    pack: CompiledPack,
    /// Each marker's half-life in the units the host stamps (from the pack's `timebase`), `None`
    /// for a marker not smoothed on the axis.
    half_lives: Vec<Option<f64>>,
    /// The window span and the score half-life, in the units the host stamps.
    span: Option<f64>,
    score_half_life: Option<f64>,
    /// Per marker, its formula when it is computed (`None` for a pushed slot), and the span of a
    /// `sum ... over` in the units the host stamps.
    formulas: Vec<Option<Formula<usize>>>,
    sum_spans: Vec<Option<f64>>,
    /// The domain's own bands (`bands ... [hysteresis ...]` in the `.domain`): the three cuts
    /// and the hysteresis (0 when not given). `None`: the core's banding (`level_of`).
    bands: Option<([f64; 3], f64)>,
}

impl MarkerDomain {
    /// Compiles `rules_src` against `config`. Fails if the pack names a marker the config does not
    /// declare - which is the error worth catching early, since the alternative is a rule that
    /// silently never fires. Also fails on a smoothing or drift parameter out of range, which the
    /// core would otherwise only reject (by panicking) on the first tick.
    pub fn new(config: Config, rules_src: &str) -> Result<Self, String> {
        config.validate()?;
        let pack = {
            let registry = Registry(&config);
            tw_lang::compile_str(rules_src, &registry).map_err(|e| e.to_string())?
        };
        // The lengths of the config are written in seconds or in units; the pack says which axis
        // the host stamps. Converted once here, and a mismatch (seconds on a `units` axis, or the
        // reverse) is refused rather than read as something nobody wrote.
        let tb = pack.timebase;
        let axis = |l: Option<AxisLength>, what: &str| {
            l.map(|l| l.in_axis_units(tb).map_err(|e| format!("{what} : {e}")))
                .transpose()
        };
        let half_lives = config
            .markers
            .iter()
            .map(|m| match m.smoothing {
                Smoothing::HalfLife { half_life } => {
                    axis(Some(half_life), &format!("demi-vie de {}", m.name))
                }
                _ => Ok(None),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let span = axis(config.window_span, "fenetre")?;
        let score_half_life = axis(config.score_half_life, "demi-vie du score")?;
        let formulas: Vec<Option<Formula<usize>>> = (0..config.markers.len())
            .map(|i| config.domain.as_ref().and_then(|d| d.formula(i).cloned()))
            .collect();
        let sum_spans = formulas
            .iter()
            .enumerate()
            .map(|(i, f)| match f {
                Some(Formula::Sum { over, .. }) => {
                    axis(Some(*over), &format!("somme de {}", config.markers[i].name))
                }
                _ => Ok(None),
            })
            .collect::<Result<Vec<_>, _>>()?;
        // A held effect (`then ... for <duration>`) is cut short by a window that does not cover
        // it, and a rule that reaches further back than the window can never hold: the history never
        // gets to its cutoff. The trim keeps what the previous tick needed too (see `ingest`), so a
        // span equal to the hold or to the pack's reach is enough. A duration cannot be checked
        // against a window counted in ticks without the cadence; ticks can, below.
        let unit = tb.suffix();
        if let (Some(span), Some(hold)) = (span, pack.max_hold())
            && span < f64::from(hold)
        {
            return Err(format!(
                "la fenetre ({span}{unit}) doit couvrir le plus long `for` du pack ({hold}{unit})"
            ));
        }
        if let (Some(span), Some(rule_span)) = (span, pack.max_units_span())
            && span < rule_span as f64
        {
            return Err(format!(
                "la fenetre ({span}{unit}) doit couvrir la plus longue portee du pack \
                 ({rule_span}{unit}) : ses `over the last`, filtres, bornes de duree et `for`, \
                 additionnes quand ils s'emboitent"
            ));
        }
        let ticks = pack.max_ticks(None);
        if (config.window_cap as u64) < ticks {
            return Err(format!(
                "la fenetre ({} ticks) doit couvrir la plus longue portee du pack ({ticks} ticks) : \
                 ses fenetres en `events` ou `days`, plus le tick qui precede chaque front",
                config.window_cap
            ));
        }
        if let Some(rule) = pack.rule_on_population_quantile() {
            return Err(format!(
                "la regle '{rule}' teste un quantile de population, et ce domaine n'a pas de table \
                 calibree : elle ne se declencherait jamais"
            ));
        }
        let bands = config
            .domain
            .as_ref()
            .and_then(|d| d.bands.map(|cuts| (cuts, d.band_hysteresis.unwrap_or(0.0))));
        Ok(MarkerDomain {
            config,
            pack,
            half_lives,
            span,
            score_half_life,
            formulas,
            sum_spans,
            bands,
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The compiled pack: what a host reads to check it against itself (the flags it raises:
    /// [`CompiledPack::flag_names`]).
    pub fn pack(&self) -> &CompiledPack {
        &self.pack
    }

    /// How many values a [`Sample`] carries: [`Config::pushed_count`].
    pub fn pushed_count(&self) -> usize {
        self.config.pushed_count()
    }

    /// The unit the compiled pack expresses its temporal bounds in. A host reads this to check
    /// that what it stamps [`Sample::ts`] with is what the pack was written against: the two are
    /// coupled, and nothing else in the surface can notice when they part company.
    pub fn timebase(&self) -> Timebase {
        self.pack.timebase
    }
}

impl Domain for MarkerDomain {
    type Event = Sample;
    type State = State;
    type Assessment = Verdict;

    /// Sized from the config up front: `Default` knows nothing of how many markers there are.
    fn new_state(&self) -> State {
        let n = self.config.markers.len();
        State {
            emas: (0..n).map(|_| Ema::new()).collect(),
            sums: (0..n).map(|_| WindowSum::new()).collect(),
            values: vec![0.0; n],
            drift: self
                .config
                .drift
                .map(|d| PageHinkley::with_restart(d.delta, d.lambda, d.restart_on_signal)),
            ..State::default()
        }
    }

    /// One verdict per accepted tick. A sample older than the subject's previous one, or carrying
    /// a number of values other than [`Config::pushed_count`], is refused before anything moves:
    /// `None`, no state touched, and a count in [`State::late_events`] or
    /// [`State::malformed_events`]. The C ABI refuses both ahead of this call; a Rust host
    /// pushing [`Sample`]s directly gets the same answer here.
    fn ingest(&self, st: &mut State, ev: &Sample) -> Option<Verdict> {
        if st.last_ts.is_some_and(|prev| ev.ts < prev) {
            st.late_events += 1;
            return None;
        }
        if ev.raw.len() != self.pushed_count() {
            st.malformed_events += 1;
            return None;
        }
        st.tick += 1;
        // The time since the previous tick, in axis units. The first tick has none: a half-life
        // smoothing only seeds on it, whatever alpha it gets.
        let dt = st
            .last_ts
            .map_or(0.0, |prev| ev.ts.saturating_sub(prev) as f64);
        st.last_ts = Some(ev.ts);

        // 1. Maintain every marker, in index order: the pushed slots read the sample, a computed
        // marker reads the MAINTAINED values of the markers declared above it (already updated this
        // tick, since their indices are smaller). This is the part a host must not do for itself:
        // the smoothing state is what makes the series comparable across ticks, and it has to live
        // somewhere deterministic.
        for (i, spec) in self.config.markers.iter().enumerate() {
            let raw = match &self.formulas[i] {
                // The length was checked above: every pushed slot has its value.
                None => ev.raw[i],
                Some(Formula::Expr(e)) => eval_expr(e, &|j: &usize| st.values[*j]),
                Some(Formula::Sum { operand, .. }) => {
                    let x = st.values[*operand];
                    let span = self.sum_spans[i].expect("convertie au chargement");
                    st.sums[i].update(ev.ts, x, span)
                }
            };
            st.values[i] = match spec.smoothing {
                Smoothing::Raw => raw,
                Smoothing::Ema { alpha } => st.emas[i].update(raw, alpha),
                Smoothing::HalfLife { .. } => {
                    let h = self.half_lives[i].expect("convertie au chargement");
                    st.emas[i].update(raw, half_life_alpha(dt, h))
                }
            };
        }

        // 2. Drift, on the maintained value of the designated marker.
        let drift = match (&self.config.drift, st.drift.as_mut()) {
            (Some(spec), Some(detector)) => {
                let x = st.values.get(spec.marker).copied().unwrap_or(0.0);
                detector.update(x, st.tick)
            }
            _ => false,
        };

        // 3. Record the tick, then trim. The window is bounded, so a long session cannot grow it.
        st.window.push(Snapshot {
            seconds: ev.ts,
            markers: st.values.clone(),
            drift_rising: drift,
            fired_in_run: Vec::new(),
        });
        // What this tick remembers of the runs in progress, before the previous one can go.
        let fired_in_run = self.pack.fired_in_run(&Ctx {
            values: &st.values,
            drift_rising: drift,
            window: &st.window,
            complete: st.window.len() as i64 == st.tick,
        });
        if let Some(now) = st.window.last_mut() {
            now.fired_in_run = fired_in_run;
        }
        let mut excess = st.window.len().saturating_sub(self.config.window_cap);
        if let Some(span) = self.span {
            // The window covers the span as seen from this tick AND from the previous one, plus one
            // tick before it: an edge compares the two, so what the previous tick needed to be
            // judged must still be there. Trimming at this tick's own horizon left a rule whose
            // reach equals the span unable to tell a state that just came on (`for at least
            // <span>`) from one on since before the window.
            let prev = st.window.len().saturating_sub(2);
            let horizon = st.window[prev].seconds as f64 - span;
            let old = st.window.partition_point(|s| (s.seconds as f64) < horizon);
            excess = excess.max(old.saturating_sub(1));
        }
        if excess > 0 {
            st.window.drain(0..excess);
        }

        // 4. Evaluate the pack over this tick.
        let outcome = {
            let ctx = Ctx {
                values: &st.values,
                drift_rising: drift,
                window: &st.window,
                complete: st.window.len() as i64 == st.tick,
            };
            let outcome = self.pack.evaluate(&ctx);

            // Provenance is rendered here, while the context that produced it is still alive. A
            // rule that read a COMPUTED marker also gets that marker's formula and value, so the
            // explanation does not stop at a name whose derivation nobody can see.
            let why = outcome
                .fired
                .iter()
                .map(|f| {
                    let e = self.pack.explain(f, &ctx);
                    let mut text = match e.witness.at_seconds {
                        Some(s) => format!(
                            "{}[{} @ {s}{}",
                            e.id,
                            e.witness.detail,
                            self.pack.timebase.suffix()
                        ),
                        None => format!("{}[{}", e.id, e.witness.detail),
                    };
                    for d in self.derivations_read(f, &st.values) {
                        text.push_str("; ");
                        text.push_str(&d);
                    }
                    text.push(']');
                    text
                })
                .collect::<Vec<_>>()
                .join("; ");
            (outcome, why)
        };
        let (outcome, why) = outcome;

        // 5. Fuse, through the formula every domain shares (`tw_core::fusion`): weighted base
        // scaled to 0..100, plus the pack's capped bonus, clamped, smoothed, then dampened,
        // clamped again and banded.
        let score_alpha = match self.score_half_life {
            Some(h) => half_life_alpha(dt, h),
            None => self.config.score_alpha,
        };
        let mut fused = fuse_parts(
            st.values.iter().copied().enumerate(),
            |i| self.config.markers[i].weight,
            outcome.bonus,
            &mut st.score_ema,
            score_alpha,
        );
        fused.scale(outcome.dampen);
        // The domain's own bands read the level of the tick before: `st.last` is still the
        // previous verdict here.
        let level = match self.bands {
            Some((cuts, hysteresis)) => level_with(fused.score, cuts, hysteresis, st.last.level),
            None => fused.level,
        };

        st.last = Verdict {
            base: fused.base,
            bonus: fused.bonus,
            dampen: outcome.dampen,
            score: fused.score,
            level,
            drift,
            fired: outcome.fired.len(),
            flags: outcome.flags,
            directives: outcome.directives,
            why,
        };
        Some(st.last.clone())
    }

    fn flush(&self, _st: &mut State) -> Option<Verdict> {
        // No trailing bucket to close: every tick already gave its verdict ([`State::last`]).
        None
    }
}

impl MarkerDomain {
    /// `name = formula = value` for every computed marker the fired rule reads, in reading order.
    /// Empty for a rule that reads pushed markers only, and for a config without a domain.
    fn derivations_read(&self, fired: &tw_lang::Fired, values: &[f64]) -> Vec<String> {
        let Some(spec) = &self.config.domain else {
            return Vec::new();
        };
        let read: Vec<usize> = match fired.rule {
            RuleRef::Simple(i) => vec![self.pack.simple[i].marker],
            RuleRef::Compiled(i) => trigger_markers(&self.pack.compiled[i].when),
        };
        read.into_iter()
            .filter_map(|i| {
                let formula = spec.formula_text(i)?;
                let name = spec.marker_name(i)?;
                let value = values.get(i).copied().unwrap_or(0.0);
                Some(format!("{name} = {formula} = {value}"))
            })
            .collect()
    }
}

/// Convenience: the maintained value of every marker for a subject, by name. For host-side debug
/// display ("what does the detector actually think `under-fire` is right now?").
pub fn marker_values(config: &Config, st: &State) -> HashMap<String, f64> {
    config
        .markers
        .iter()
        .enumerate()
        .map(|(i, spec)| (spec.name.clone(), st.values.get(i).copied().unwrap_or(0.0)))
        .collect()
}

impl State {
    /// Maintained value of marker `idx` (post-smoothing), or 0.0 if out of range.
    pub fn value(&self, idx: usize) -> f64 {
        self.values.get(idx).copied().unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tw_core::Engine;

    /// A tiny two-marker domain: a smoothed rate that carries the score, and a raw impulse the
    /// rules can reason about.
    fn config() -> Config {
        Config {
            markers: vec![
                MarkerSpec::smoothed("rate", 0.3, 1.0),
                MarkerSpec::raw("spike"),
            ],
            drift: Some(DriftSpec {
                marker: 0,
                delta: 0.01,
                lambda: 0.15,
                restart_on_signal: true,
            }),
            window_cap: 16,
            score_alpha: 0.5,
            score_half_life: None,
            window_span: None,
            domain: None,
        }
    }

    /// A domain on the time axis: half-life smoothing, a window and a score smoothing declared as
    /// durations, against a pack stamped in milliseconds.
    const TIMED_DOMAIN: &str = "\
marker heat smoothed with half-life 2 seconds weight 1
marker ping
window 3 seconds
score smoothed with half-life 1 second
";
    const TIMED_RULES: &str = "\
timebase milliseconds
rule warm:
  when heat above 0.3
  then add 10 points
  because \"warm\"
";

    /// The maintained `heat` and the score at each whole second, for a constant `heat` of 1 after
    /// second 1, pushed `hz` times a second. A pushed value stands for the interval since the
    /// previous tick, so the step is `ts > 1000`: both cadences then see heat 1 over (1 s, 2 s].
    fn timed_run(hz: i64, seconds: i64) -> Vec<(f64, f64)> {
        let spec = tw_lang::parse_domain(TIMED_DOMAIN).unwrap();
        let domain = MarkerDomain::new(Config::from_domain(spec), TIMED_RULES).unwrap();
        let mut engine = Engine::new(domain);
        let mut out = Vec::new();
        for tick in 0..=seconds * hz {
            let ts = tick * 1000 / hz;
            let heat = if ts > 1000 { 1.0 } else { 0.0 };
            let v = engine
                .ingest(Sample {
                    subject: "s".into(),
                    ts,
                    raw: vec![heat, 0.0],
                })
                .unwrap();
            if tick % hz == 0 {
                let heat = engine.state("s").unwrap().values[0];
                out.push((heat, v.score));
            }
        }
        out
    }

    /// The point of a half-life: pushing four times as often changes nothing at the whole
    /// seconds, neither the smoothed marker nor the score. With `smoothed by` both would move four
    /// times faster.
    #[test]
    fn a_half_life_does_not_depend_on_the_cadence() {
        let slow = timed_run(1, 8);
        let fast = timed_run(4, 8);
        assert_eq!(slow.len(), fast.len());
        for (sec, (s, f)) in slow.iter().zip(&fast).enumerate() {
            assert!(
                (s.0 - f.0).abs() < 1e-12,
                "heat at {sec}s: {} vs {}",
                s.0,
                f.0
            );
        }
        // Half-life 2 s: one second after the step, heat is 1 - 0.5^0.5; two seconds, 0.5.
        assert_eq!(slow[1].0, 0.0);
        assert!((slow[2].0 - (1.0 - 0.5f64.sqrt())).abs() < 1e-12);
        assert!((slow[3].0 - 0.5).abs() < 1e-12);
        // The score smooths a base that itself moves WITHIN each second (heat rises): at 4 Hz it
        // follows that ramp, at 1 Hz it only sees where the ramp ends, so the two scores differ by
        // a few points while heat climbs, and converge as it settles. That is sampling, not tuning:
        // with `score smoothed by` the fast score would move four times faster for good.
        let gap = |sec: usize| (slow[sec].1 - fast[sec].1).abs();
        for sec in 0..slow.len() {
            assert!(
                gap(sec) < 6.0,
                "score at {sec}s: {:?} vs {:?}",
                slow[sec],
                fast[sec]
            );
        }
        assert!(gap(8) < gap(3) / 3.0, "{} then {}", gap(3), gap(8));
    }

    /// A held effect needs a window that covers it: a span shorter than the longest `for` of the
    /// pack is refused at load rather than cutting the effect short.
    #[test]
    fn a_window_span_must_cover_the_longest_hold() {
        let held = TIMED_RULES.replace(
            "rule warm:",
            "rule spike:\n  when becomes heat above 0.5\n  then add 5 points for 4 seconds\n  \
             because \"spike\"\nrule warm:",
        );
        let load = |rules: &str| {
            let spec = tw_lang::parse_domain(TIMED_DOMAIN).unwrap();
            MarkerDomain::new(Config::from_domain(spec), rules)
        };
        // TIMED_DOMAIN keeps 3 seconds, and the tick before: a hold of 3 s fits.
        let err = load(&held).err().expect("4 s of hold in a 3 s window");
        assert!(err.contains("plus long `for`"), "{err}");
        assert!(load(&held.replace("for 4 seconds", "for 3 seconds")).is_ok());
        assert!(load(&held.replace("for 4 seconds", "for 2 seconds")).is_ok());
    }

    /// A condition `over the last <duration>` needs the history to reach its cutoff. The window
    /// keeps the tick at or before its horizon, so a rule window equal to the span holds once the
    /// history is long enough, and a longer one is refused at load instead of never holding.
    #[test]
    fn a_window_span_reaches_a_rule_window_of_its_length() {
        let windowed = |span: &str| {
            TIMED_RULES.replace(
                "when heat above 0.3",
                &format!("when heat above 0.3 over the last {span}"),
            )
        };
        let load = |rules: &str| {
            let spec = tw_lang::parse_domain(TIMED_DOMAIN).unwrap();
            MarkerDomain::new(Config::from_domain(spec), rules)
        };
        let err = load(&windowed("4 seconds"))
            .err()
            .expect("4 s of rule window in 3 s");
        assert!(err.contains("plus longue portee du pack"), "{err}");

        let mut engine = Engine::new(load(&windowed("3 seconds")).unwrap());
        let bonuses: Vec<f64> = (0..=6)
            .map(|s| {
                engine
                    .ingest(Sample {
                        subject: "s".into(),
                        ts: s * 1000,
                        raw: vec![1.0, 0.0],
                    })
                    .unwrap()
                    .bonus
            })
            .collect();
        // Heat seeds at 1 on the first tick. At 2 s the history is 2 s deep, short of the 3 s
        // cutoff, so the rule is silent; at 3 s the tick at 0 is the cutoff and the rule holds, and
        // it still does once the oldest ticks are trimmed.
        assert_eq!(bonuses[2], 0.0, "{bonuses:?}");
        assert!(bonuses[3..].iter().all(|b| *b > 0.0), "{bonuses:?}");
        let window = &engine.state("s").unwrap().window;
        assert_eq!(window.first().map(|s| s.seconds), Some(1000));
    }

    /// One marker `a`, pushed once a second and high from 3 s on: the ticks the rule fires on.
    fn fires(window: &str, rule: &str) -> Result<Vec<i64>, String> {
        let spec = tw_lang::parse_domain(&format!("marker a\n{window}\n")).unwrap();
        let mut engine = Engine::new(MarkerDomain::new(Config::from_domain(spec), rule)?);
        Ok((0..60)
            .filter(|&ts| {
                let raw = vec![if ts >= 3 { 1.0 } else { 0.0 }];
                let subject = "s".into();
                engine.ingest(Sample { subject, ts, raw }).unwrap().fired > 0
            })
            .collect())
    }

    /// A pack is accepted only with a window that lets its rules fire, and then they fire when they
    /// should: what a rule reads adds up along its nesting, and a hold ends.
    #[test]
    fn an_accepted_window_lets_every_rule_fire_and_every_hold_end() {
        let rule = |when: &str, then: &str| {
            format!("rule r:\n when {when}\n then {then}\n because \"x\"\n")
        };
        let held = "flag on x for 3 seconds";
        for when in [
            "becomes a high for at least 2 seconds",
            "becomes (a high over the last 2 seconds)",
        ] {
            let r = rule(when, held);
            let err = fires("window 4 seconds", &r).unwrap_err();
            assert!(err.contains("plus longue portee du pack (5s)"), "{err}");
            for window in ["window 5 seconds", "window 9 seconds"] {
                assert_eq!(fires(window, &r).unwrap(), [5, 6, 7], "{when}, {window}");
            }
        }
        // Without a hold, a window equal to the filter is enough: one edge, not none nor many.
        let edge = rule("becomes a high for at least 5 seconds", "add 1 points");
        assert_eq!(fires("window 5 seconds", &edge).unwrap(), [8]);

        let nested = rule(
            "(a high over the last 10 seconds) over the last 10 seconds",
            "add 1 points",
        );
        assert!(fires("window 19 seconds", &nested).is_err());
        assert_eq!(
            fires("window 20 seconds", &nested).unwrap(),
            (23..60).collect::<Vec<_>>()
        );
    }

    /// Every tick already gave its verdict, so the end of the stream has nothing to add: a repeated
    /// verdict would count twice in a backtest. The last one stays readable in the state.
    #[test]
    fn the_end_of_the_stream_repeats_no_verdict() {
        let mut engine = Engine::new(MarkerDomain::new(config(), RULES).unwrap());
        let raw = vec![0.0; config().pushed_count()];
        let subject = String::from("s");
        engine
            .ingest(Sample {
                subject,
                ts: 7,
                raw,
            })
            .unwrap();
        assert!(engine.flush("s").is_none());
        assert!(engine.flush_all().is_empty());
        assert_eq!(engine.state("s").unwrap().last_ts(), Some(7));
    }

    /// This domain has no calibrated table, so a rule on a population quantile could never fire:
    /// refused at load, naming the rule.
    #[test]
    fn a_rule_on_a_population_quantile_is_refused() {
        for when in [
            "a above population quantile 0.9",
            "becomes not (a above population quantile 0.9)",
        ] {
            let err = fires(
                "",
                &format!("rule q:\n when {when}\n then add 1 points\n because \"x\"\n"),
            )
            .expect_err(when);
            assert!(err.contains("'q'") && err.contains("quantile"), "{err}");
        }
    }

    /// The same length written in the `.domain` and in the pack is the same length, whatever the
    /// unit: 4007 ms used to come out as 4006.9999999999995 on the domain's side.
    #[test]
    fn a_length_reads_the_same_in_the_domain_and_in_the_pack() {
        let load = |window: &str, span: &str| {
            fires(
                &format!("window {window}"),
                &format!(
                    "timebase milliseconds\nrule r:\n when a high over the last {span}\n \
                     then add 1 points\n because \"x\"\n"
                ),
            )
        };
        for n in 1..=5000 {
            let ms = format!("{n} milliseconds");
            assert!(load(&ms, &ms).is_ok(), "{ms}");
        }
        for tenths in 1..=1000 {
            let (window, span) = (
                format!("{}.{} seconds", tenths / 10, tenths % 10),
                format!("{} milliseconds", tenths * 100),
            );
            assert!(load(&window, &span).is_ok(), "{window}");
        }
        // Rounding is for the noise only: a window really shorter is still refused.
        assert!(load("4006.9 milliseconds", "4007 milliseconds").is_err());
    }

    /// An event fired during a state is not forgotten when it leaves the window while the state
    /// goes on: `no .. during` stays broken, and `occurs` does not fire a second time.
    #[test]
    fn an_event_older_than_the_window_still_counts_for_the_run_it_fired_in() {
        // `a` on from 2 to 39 and from 45 on; `b` spikes at 5, 30 and 50.
        let run = |window: &str, when: &str, then: &str| -> Vec<i64> {
            let spec =
                tw_lang::parse_domain(&format!("marker a\nmarker b\nwindow {window}\n")).unwrap();
            let rule = format!("rule r:\n when {when}\n then {then}\n because \"x\"\n");
            let domain = MarkerDomain::new(Config::from_domain(spec), &rule).unwrap();
            let mut engine = Engine::new(domain);
            (0..60)
                .filter(|&ts| {
                    let a = (2..40).contains(&ts) || ts >= 45;
                    let b = [5, 30, 50].contains(&ts);
                    let raw = vec![f64::from(u8::from(a)), f64::from(u8::from(b))];
                    let subject = "s".into();
                    engine.ingest(Sample { subject, ts, raw }).unwrap().fired > 0
                })
                .collect()
        };
        for window in ["6 seconds", "7", "1 hour"] {
            assert_eq!(
                run(window, "no becomes b high during a high", "add 1 points"),
                [2, 3, 4, 45, 46, 47, 48, 49],
                "window {window}"
            );
            assert_eq!(
                run(window, "becomes b high occurs while a high", "add 1 points"),
                [5, 50],
                "window {window}"
            );
            assert_eq!(
                run(
                    window,
                    "becomes b high occurs while a high",
                    "add 1 points for 3 seconds"
                ),
                [5, 6, 7, 50, 51, 52],
                "window {window}"
            );
        }
    }

    /// A window counted in ticks must hold the ticks the pack counts.
    #[test]
    fn a_window_in_ticks_must_cover_the_ticks_a_pack_counts() {
        let rule =
            |when: &str| format!("rule r:\n when {when}\n then add 1 points\n because \"x\"\n");
        let ten = rule("a high over the last 10 events");
        let err = fires("window 9", &ten).unwrap_err();
        assert!(
            err.contains("(9 ticks)") && err.contains("(10 ticks)"),
            "{err}"
        );
        assert_eq!(fires("window 10", &ten).unwrap()[0], 12);
        // The default window is 64 ticks.
        assert!(fires("", &rule("a high over the last 65 events")).is_err());
        // An edge needs the tick before it.
        assert!(fires("window 1", &rule("becomes a high")).is_err());
        assert_eq!(fires("window 2", &rule("becomes a high")).unwrap(), [3]);
    }

    /// A domain whose host pushes raw counters and whose impulses, smoothed exposure and windowed
    /// count are computed; the pack is tw-scaphe's shape.
    const COMPUTED_DOMAIN: &str = "\
marker pings
marker losses
marker ping = pings > 0
marker exposure = pings > 0, smoothed with half-life 2 seconds weight 0.6
marker strain = losses > 0, smoothed with half-life 2 seconds weight 0.4
marker sweep = sum of pings over 20 seconds
marker twice = sweep * 2
window 30 seconds
";
    const COMPUTED_RULES: &str = "\
rule ping_heard:
  when ping above 0.5
  then add 25 points
  because \"ping\"
rule sonar_sweep:
  when sweep above 1.5
  then add 20 points
  because \"sweep\"
rule converge:
  when becomes sweep above 1.5
  then flag on converge
  because \"converge\"
";

    fn computed_domain(rules: &str) -> MarkerDomain {
        let spec = tw_lang::parse_domain(COMPUTED_DOMAIN).unwrap();
        MarkerDomain::new(Config::from_domain(spec), rules).unwrap()
    }

    /// The host pushes the two counters only; the domain derives the rest in file order, the
    /// explanation prints the derivation a rule read, and the slot table says what is pushed.
    #[test]
    fn computed_markers_are_derived_from_the_pushed_counters() {
        let domain = computed_domain(COMPUTED_RULES);
        assert_eq!(domain.pushed_count(), 2);
        assert_eq!(domain.config().markers.len(), 7);
        let mut engine = Engine::new(domain);
        let push = |engine: &mut Engine<MarkerDomain>, ts: i64, pings: f64| {
            engine
                .ingest(Sample {
                    subject: "p".into(),
                    ts,
                    raw: vec![pings, 0.0],
                })
                .unwrap()
        };
        let v1 = push(&mut engine, 1, 0.0);
        assert_eq!(v1.fired, 0);
        let v2 = push(&mut engine, 2, 1.0);
        let st = engine.state("p").unwrap();
        // ping = pings > 0, sweep = 1 ping so far, twice = 2, exposure seeded at 1.
        assert_eq!((st.value(2), st.value(5), st.value(6)), (1.0, 1.0, 2.0));
        // exposure was seeded at 0 on the first tick; one second later, half-life 2 s, it blends
        // the impulse with 1 - 0.5^0.5.
        assert!(
            (st.value(3) - (1.0 - 0.5f64.sqrt())).abs() < 1e-12,
            "{}",
            st.value(3)
        );
        assert!(
            v2.why
                .contains("ping_heard[ping >= 0.5 @ 2s; ping = pings > 0 = 1]"),
            "{}",
            v2.why
        );
        assert!(!v2.flags.iter().any(|f| f == "converge"));
        let v3 = push(&mut engine, 4, 2.0);
        let st = engine.state("p").unwrap();
        assert_eq!(st.value(5), 3.0, "two more pings within 20 s");
        assert!(v3.flags.iter().any(|f| f == "converge"));
        assert!(
            v3.why.contains("sweep = sum of pings over 20 seconds = 3"),
            "{}",
            v3.why
        );
        // 20 s later the first pings have left the sum.
        let _ = push(&mut engine, 23, 0.0);
        assert_eq!(engine.state("p").unwrap().value(5), 2.0);
        let _ = push(&mut engine, 24, 0.0);
        assert_eq!(engine.state("p").unwrap().value(5), 0.0);
    }

    /// Counters pushed four times a second sum to the same values at whole seconds as counters
    /// pushed once a second: a computed count does not depend on the cadence.
    #[test]
    fn a_windowed_sum_does_not_depend_on_the_cadence() {
        let rules = format!("timebase milliseconds\n{COMPUTED_RULES}");
        let sweeps = |hz: i64| -> Vec<f64> {
            let mut engine = Engine::new(computed_domain(&rules));
            let mut out = Vec::new();
            for tick in 1..=8 * hz {
                let ts = tick * 1000 / hz;
                // Three pings in the second ending at 2 s, one in the one ending at 5 s.
                let pings = match (ts, hz) {
                    (2000, 1) => 3.0,
                    (1250, 4) => 1.0,
                    (1750, 4) => 2.0,
                    (5000, _) => 1.0,
                    _ => 0.0,
                };
                engine
                    .ingest(Sample {
                        subject: "p".into(),
                        ts,
                        raw: vec![pings, 0.0],
                    })
                    .unwrap();
                if ts % 1000 == 0 {
                    out.push(engine.state("p").unwrap().value(5));
                }
            }
            out
        };
        let slow = sweeps(1);
        assert_eq!(slow, sweeps(4));
        assert_eq!(slow, [0.0, 3.0, 3.0, 3.0, 4.0, 4.0, 4.0, 4.0]);
    }

    /// A formula over a non-finite value is no evidence, like a non-finite push: the smoothed
    /// marker keeps its value and the score stays finite.
    #[test]
    fn a_computed_value_that_is_not_finite_is_no_evidence() {
        let spec = tw_lang::parse_domain(
            "marker a\nmarker b\nmarker ratio = a / b, smoothed by 0.5 weight 1\n",
        )
        .unwrap();
        let domain = MarkerDomain::new(
            Config::from_domain(spec),
            "rule r:\n  when ratio high\n  then add 1 points\n  because \"x\"\n",
        )
        .unwrap();
        let mut engine = Engine::new(domain);
        let push = |engine: &mut Engine<MarkerDomain>, ts, a, b| {
            engine
                .ingest(Sample {
                    subject: "s".into(),
                    ts,
                    raw: vec![a, b],
                })
                .unwrap()
        };
        push(&mut engine, 1, 1.0, 2.0);
        assert_eq!(engine.state("s").unwrap().value(2), 0.5);
        let v = push(&mut engine, 2, 1.0, 0.0);
        assert_eq!(
            engine.state("s").unwrap().value(2),
            0.5,
            "a division by zero moves nothing"
        );
        assert!(v.score.is_finite());
    }

    /// A `sum ... over <seconds>` under `timebase units` is refused when the pair compiles, like
    /// a half-life would be.
    #[test]
    fn a_sum_follows_the_axis_of_the_pack() {
        let seconds = "marker pings\nmarker sweep = sum of pings over 20 seconds\n";
        let units = "marker pings\nmarker sweep = sum of pings over 3 units\n";
        let rules = "timebase units\nrule r:\n  when sweep above 1.5\n  then add 1 points\n  because \"x\"\n";
        let load = |domain: &str| {
            let spec = tw_lang::parse_domain(domain).unwrap();
            MarkerDomain::new(Config::from_domain(spec), rules)
        };
        let err = load(seconds).err().expect("seconds on a units axis");
        assert!(
            err.contains("somme de sweep") && err.contains("units"),
            "{err}"
        );
        assert!(load(units).is_ok());
    }

    /// On an axis that is not time (`timebase units`: cycles, turns), the `.domain` writes its
    /// lengths in units. The pair must agree: seconds on a units axis, or units on a time axis, are
    /// refused at load. The witness reads in units.
    #[test]
    fn lengths_follow_the_axis_of_the_pack() {
        const CYCLES: &str = "\
marker wear smoothed with half-life 4 units weight 1
window 20 units
score smoothed with half-life 2 units
";
        const RULES: &str = "\
timebase units
rule worn:
  when becomes wear above 0.5
  then add 10 points for 3 units
  because \"worn\"
";
        let load = |domain: &str, rules: &str| {
            let spec = tw_lang::parse_domain(domain).unwrap();
            MarkerDomain::new(Config::from_domain(spec), rules)
        };
        let domain = load(CYCLES, RULES).expect("units with units");
        let mut engine = Engine::new(domain);
        let mut last = Verdict::default();
        for cycle in 0..12 {
            last = engine
                .ingest(Sample {
                    subject: "pump".into(),
                    ts: cycle,
                    raw: vec![1.0],
                })
                .unwrap();
        }
        // Four half-lives in, wear is high; the edge fired at the first cycle above 0.5.
        assert!(engine.state("pump").unwrap().values[0] > 0.5);
        assert!(last.score > 0.0);

        let err = load(
            CYCLES,
            "rule r:\n  when wear high\n  then add 1 points\n  because \"x\"\n",
        )
        .err()
        .expect("units on a time axis");
        assert!(err.contains("needs `timebase units`"), "{err}");
        let err = load(&CYCLES.replace("4 units", "4 seconds"), RULES)
            .err()
            .expect("seconds on a units axis");
        assert!(err.contains("write the length in units"), "{err}");

        // The witness of a held rule reads in units. Wear steps to 1 at cycle 2: with a half-life
        // of 4 units it passes 0.5 after five cycles, at cycle 6, and the hold covers 6, 7 and 8.
        let domain = load(CYCLES, RULES).unwrap();
        let mut engine = Engine::new(domain);
        let mut why = String::new();
        for cycle in 0..=8 {
            why = engine
                .ingest(Sample {
                    subject: "pump".into(),
                    ts: cycle,
                    raw: vec![if cycle >= 2 { 1.0 } else { 0.0 }],
                })
                .unwrap()
                .why;
        }
        assert!(why.contains("held 3u @ 6u"), "{why}");
    }

    /// A window declared as a duration keeps the ticks younger than it, whatever their number.
    #[test]
    fn a_window_span_keeps_a_duration_of_ticks() {
        let spec = tw_lang::parse_domain(TIMED_DOMAIN).unwrap();
        let config = Config::from_domain(spec);
        assert_eq!(
            (config.window_span, config.window_cap),
            (Some(AxisLength::Seconds(3.0)), SPAN_TICK_CAP)
        );
        let domain = MarkerDomain::new(config, TIMED_RULES).unwrap();
        let mut engine = Engine::new(domain);
        for tick in 0..=40 {
            engine.ingest(Sample {
                subject: "s".into(),
                ts: tick * 250,
                raw: vec![0.0, 0.0],
            });
        }
        let window = &engine.state("s").unwrap().window;
        // Now is 10 000 ms and the previous tick 9750: the window covers [6750, 10000], fourteen
        // ticks at 4 Hz, plus the tick before.
        assert_eq!(window.len(), 15);
        assert_eq!(window[0].seconds, 6500);
    }

    const RULES: &str = "\
rule hot:
  when rate high
  then add 20 points
  because \"le rythme est soutenu\"
";

    /// The declared config drives everything: names resolve, the pack compiles, and pushing values
    /// produces a score. This is the whole promise of the surface in one test.
    #[test]
    fn a_declared_domain_scores() {
        let domain = MarkerDomain::new(config(), RULES).expect("le pack doit compiler");
        let mut engine = Engine::new(domain);

        let mut last = Verdict::default();
        for ts in 0..12 {
            last = engine
                .ingest(Sample {
                    subject: "s1".into(),
                    ts,
                    raw: vec![1.0, 0.0],
                })
                .expect("chaque tick rend un verdict");
        }
        assert!(last.score > 0.0, "le score monte, got {}", last.score);
        assert!(last.base > 0.0, "la base ponderee est alimentee");
        assert!(
            last.why.contains("hot"),
            "la regle qui a tire est nommee; why = {:?}",
            last.why
        );
    }

    /// Subjects are independent series: the core routes by subject, so one busy subject must not
    /// move another's verdict. Same property the gambling and game domains rely on.
    #[test]
    fn subjects_are_independent() {
        let domain = MarkerDomain::new(config(), RULES).expect("le pack doit compiler");
        let mut engine = Engine::new(domain);
        for ts in 0..10 {
            engine.ingest(Sample {
                subject: "busy".into(),
                ts,
                raw: vec![1.0, 0.0],
            });
            engine.ingest(Sample {
                subject: "calm".into(),
                ts,
                raw: vec![0.0, 0.0],
            });
        }
        let busy = engine.state("busy").map(|s| s.last.score).unwrap_or(0.0);
        let calm = engine.state("calm").map(|s| s.last.score).unwrap_or(0.0);
        assert!(busy > calm, "busy={busy} doit depasser calm={calm}");
        assert_eq!(calm, 0.0, "un sujet a zero ne bouge pas");
    }

    /// The core SMOOTHS, and that is the whole difference between this surface and one where the
    /// host does the work. Note `Ema` SEEDS on its first value (documented in `ema.rs`), so the
    /// smoothing only shows from the second tick on: pushing 0 then 1 must land strictly between.
    #[test]
    fn the_core_owns_the_smoothing() {
        let domain = MarkerDomain::new(config(), RULES).expect("le pack doit compiler");
        let mut engine = Engine::new(domain);
        engine.ingest(Sample {
            subject: "s".into(),
            ts: 0,
            raw: vec![0.0, 0.0],
        });
        engine.ingest(Sample {
            subject: "s".into(),
            ts: 1,
            raw: vec![1.0, 1.0],
        });
        let st = engine.state("s").expect("l'etat existe");
        let smoothed = st.value(0);
        assert!(
            smoothed > 0.0 && smoothed < 1.0,
            "le marqueur lisse retient la montee (0 -> 1), got {smoothed}"
        );
        assert_eq!(st.value(1), 1.0, "le marqueur brut passe tel quel");
    }

    /// A pack naming an undeclared marker must fail at compile time, loudly. Otherwise the rule
    /// silently never fires and the host debugs gameplay instead of a typo.
    #[test]
    fn an_unknown_marker_is_rejected() {
        // `expect_err` exigerait `Debug` sur le domaine (donc sur le pack compile): on filtre a la
        // main plutot que d'imposer une derivation a tw-core pour le confort d'un test.
        let err = match MarkerDomain::new(
            config(),
            "rule oops:\n  when nosuchmarker high\n  then add 5 points\n  because \"x\"\n",
        ) {
            Ok(_) => panic!("un marqueur inconnu doit etre refuse"),
            Err(e) => e,
        };
        assert!(
            err.contains("nosuchmarker"),
            "l'erreur doit nommer le marqueur fautif; err = {err:?}"
        );
    }

    /// One NaN tick used to fuse as `NaN.min(100.0) == 100`, and the score EMA carried it: 24 calm
    /// ticks later the subject still read 99.92, level 3. A non-finite push is now no evidence,
    /// for the smoothed marker, the raw one and the drift detector alike.
    #[test]
    fn a_nan_tick_does_not_pin_the_level() {
        let domain = MarkerDomain::new(config(), RULES).expect("le pack doit compiler");
        let mut engine = Engine::new(domain);
        let mut push = |ts, raw: Vec<f64>| {
            engine
                .ingest(Sample {
                    subject: "s".into(),
                    ts,
                    raw,
                })
                .expect("chaque tick rend un verdict")
        };
        push(0, vec![0.0, 0.0]);
        let v = push(1, vec![f64::NAN, f64::INFINITY]);
        assert!(v.score.is_finite() && v.level == 0, "score = {}", v.score);
        let mut last = v;
        for ts in 2..26 {
            last = push(ts, vec![0.0, 0.0]);
        }
        assert_eq!(last.level, 0, "score = {}", last.score);
        assert!(last.score < 1e-9, "score = {}", last.score);
    }

    /// A `dampen` factor above 1 used to multiply the score past 100 (300 for `dampen by 3`).
    #[test]
    fn a_dampen_above_one_is_clamped() {
        let rules = format!(
            "{RULES}\nrule boost:\n  when rate high\n  then dampen by 3\n  because \"y\"\n"
        );
        let domain = MarkerDomain::new(config(), &rules).expect("le pack doit compiler");
        let mut engine = Engine::new(domain);
        let mut last = Verdict::default();
        for ts in 0..12 {
            last = engine
                .ingest(Sample {
                    subject: "s".into(),
                    ts,
                    raw: vec![1.0, 0.0],
                })
                .expect("chaque tick rend un verdict");
        }
        assert!(last.dampen > 1.0, "le facteur a tire; why = {:?}", last.why);
        assert_eq!(last.score, 100.0);
        assert_eq!(last.level, 3);
    }

    /// A parameter the core would panic on at the first tick is refused up front, with an error
    /// the host can print.
    #[test]
    fn an_out_of_range_parameter_is_rejected() {
        let mut bad_alpha = config();
        bad_alpha.markers[0].smoothing = Smoothing::Ema { alpha: 1.5 };
        let mut bad_score = config();
        bad_score.score_alpha = 0.0;
        let mut bad_lambda = config();
        bad_lambda.drift.as_mut().unwrap().lambda = f64::NAN;
        for cfg in [bad_alpha, bad_score, bad_lambda] {
            if MarkerDomain::new(cfg, RULES).is_ok() {
                panic!("un parametre hors bornes doit etre refuse");
            }
        }
    }

    /// A drift spec pointing past the marker table is refused at load, naming the index, instead
    /// of feeding the detector a silent 0 every tick.
    #[test]
    fn a_drift_index_past_the_table_is_rejected() {
        let mut cfg = config();
        cfg.drift.as_mut().unwrap().marker = 2;
        let err = MarkerDomain::new(cfg, RULES)
            .err()
            .expect("indice 2 sur 2 marqueurs");
        assert!(
            err.contains("indice de derive 2") && err.contains("2 marqueurs"),
            "{err}"
        );
        let mut cfg = config();
        cfg.drift.as_mut().unwrap().marker = 1;
        assert!(MarkerDomain::new(cfg, RULES).is_ok(), "the last index fits");
    }

    /// A window of 0 ticks would drain the tick just recorded: refused at load, as the `.domain`
    /// parser refuses `window 0` and the C setter ignores it.
    #[test]
    fn a_window_cap_of_zero_is_rejected() {
        let cfg = Config {
            window_cap: 0,
            ..config()
        };
        let err = MarkerDomain::new(cfg, RULES).err().expect("window_cap 0");
        assert!(
            err.contains("window_cap") && err.contains("recu 0"),
            "{err}"
        );
        let cfg = Config {
            window_cap: 1,
            ..config()
        };
        assert!(
            MarkerDomain::new(cfg, RULES).is_ok(),
            "one tick is a window"
        );
    }

    /// Two markers with one name: the pack would bind the name to the first and the host push
    /// the second. Refused at load, naming both indices, as the C ABI refuses the second
    /// `tw_config_add_marker`.
    #[test]
    fn a_duplicate_marker_name_is_rejected() {
        let mut cfg = config();
        cfg.markers.push(MarkerSpec::raw("spike"));
        let err = MarkerDomain::new(cfg, RULES).err().expect("spike twice");
        assert!(
            err.contains("marqueur spike") && err.contains("indices 1 et 2"),
            "{err}"
        );
        let mut cfg = config();
        cfg.markers.push(MarkerSpec::raw("spike2"));
        assert!(MarkerDomain::new(cfg, RULES).is_ok());
    }

    /// A weight that is NaN poisons every base score, an infinite one saturates it, a negative
    /// one subtracts evidence: all three are refused at load, naming the marker.
    #[test]
    fn a_weight_that_is_not_finite_or_negative_is_rejected() {
        for w in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.5] {
            let mut cfg = config();
            cfg.markers[1].weight = w;
            let err = MarkerDomain::new(cfg, RULES)
                .err()
                .unwrap_or_else(|| panic!("weight {w} must be refused"));
            assert!(err.contains("poids du marqueur spike"), "{err}");
        }
        let mut cfg = config();
        cfg.markers[1].weight = 0.0;
        assert!(
            MarkerDomain::new(cfg, RULES).is_ok(),
            "zero feeds rules only"
        );
    }

    /// What a subject looks like from outside: window depth, last stamp, last verdict, counters.
    fn observe(st: &State) -> (usize, Option<i64>, (u64, usize, String), u64, u64) {
        (
            st.window.len(),
            st.last_ts(),
            (st.last.score.to_bits(), st.last.fired, st.last.why.clone()),
            st.late_events,
            st.malformed_events,
        )
    }

    /// A sample older than the subject's previous one is refused without touching anything:
    /// the window, the stamp, the last verdict and the other subjects stay as they were, and
    /// the refusal is counted in `late_events`. An equal stamp is accepted, as the C ABI accepts
    /// it, and an older one only moves the counter.
    #[test]
    fn an_out_of_order_sample_is_refused_and_counted() {
        let domain = MarkerDomain::new(config(), RULES).expect("le pack doit compiler");
        let mut engine = Engine::new(domain);
        for ts in 0..6 {
            for subject in ["s", "other"] {
                engine
                    .ingest(Sample {
                        subject: subject.into(),
                        ts,
                        raw: vec![1.0, 0.0],
                    })
                    .expect("in order");
            }
        }
        let before = observe(engine.state("s").unwrap());
        let other_before = observe(engine.state("other").unwrap());
        assert_eq!((before.0, before.1, before.3), (6, Some(5), 0));

        let late = engine.ingest(Sample {
            subject: "s".into(),
            ts: 3,
            raw: vec![1.0, 0.0],
        });
        assert!(late.is_none(), "an older stamp gives no verdict");
        let after = observe(engine.state("s").unwrap());
        assert_eq!(after.3, 1, "counted once");
        assert_eq!(
            (after.0, after.1, after.2.clone(), after.4),
            (before.0, before.1, before.2.clone(), before.4),
            "nothing else moved"
        );
        assert_eq!(observe(engine.state("other").unwrap()), other_before);

        let equal = engine.ingest(Sample {
            subject: "s".into(),
            ts: 5,
            raw: vec![1.0, 0.0],
        });
        assert!(equal.is_some(), "an equal stamp is a tick");
        let st = engine.state("s").unwrap();
        assert_eq!((st.window.len(), st.late_events), (7, 1));
    }

    /// A sample whose length is not the pushed slot count is refused rather than padded with
    /// zeros or truncated: no tick, nothing moves, and `malformed_events` counts it. On a
    /// `.domain` with computed markers the pushed count is the slot count, not the table size.
    #[test]
    fn a_sample_with_the_wrong_arity_is_refused_and_counted() {
        let domain = MarkerDomain::new(config(), RULES).expect("le pack doit compiler");
        let mut engine = Engine::new(domain);
        for ts in 0..4 {
            engine
                .ingest(Sample {
                    subject: "s".into(),
                    ts,
                    raw: vec![1.0, 0.0],
                })
                .expect("two values for two markers");
        }
        let before = observe(engine.state("s").unwrap());
        for raw in [vec![], vec![1.0], vec![1.0, 0.0, 0.0]] {
            let v = engine.ingest(Sample {
                subject: "s".into(),
                ts: 4,
                raw: raw.clone(),
            });
            assert!(v.is_none(), "{raw:?} is not a tick");
        }
        let after = observe(engine.state("s").unwrap());
        assert_eq!(after.4, 3, "counted each time");
        assert_eq!(
            (after.0, after.1, after.2.clone(), after.3),
            (before.0, before.1, before.2.clone(), before.3),
            "nothing else moved"
        );

        // Seven markers, two of them pushed: seven values are refused, two are the tick.
        let domain = computed_domain(COMPUTED_RULES);
        assert_eq!(domain.pushed_count(), 2);
        let mut engine = Engine::new(domain);
        let seven = engine.ingest(Sample {
            subject: "p".into(),
            ts: 1,
            raw: vec![0.0; 7],
        });
        assert!(seven.is_none());
        let two = engine.ingest(Sample {
            subject: "p".into(),
            ts: 1,
            raw: vec![1.0, 0.0],
        });
        assert!(two.is_some());
        let st = engine.state("p").unwrap();
        assert_eq!(
            (st.malformed_events, st.late_events, st.window.len()),
            (1, 0, 1)
        );
    }

    /// The window is bounded by the config: a long session cannot grow state without limit.
    #[test]
    fn the_window_stays_bounded() {
        let domain = MarkerDomain::new(config(), RULES).expect("le pack doit compiler");
        let mut engine = Engine::new(domain);
        for ts in 0..200 {
            engine.ingest(Sample {
                subject: "s".into(),
                ts,
                raw: vec![0.5, 0.0],
            });
        }
        let st = engine.state("s").expect("l'etat existe");
        assert_eq!(
            st.window.len(),
            16,
            "la fenetre est plafonnee par le config"
        );
    }

    /// A universal time window needs the history to reach back to its cutoff. When `window_cap`
    /// trims the older ticks away, the span is only partly seen and the rule must refuse, exactly
    /// as it does for a young session - rather than judge the span on the ticks that survived.
    #[test]
    fn a_time_window_truncated_by_the_cap_does_not_cover_its_span() {
        const SPIKE: &str = "\
rule spree:
  when spike high over the last 2 minutes
  then add 20 points
  because \"pic soutenu\"
";
        let fired = |cap: usize| {
            let domain = MarkerDomain::new(
                Config {
                    window_cap: cap,
                    ..config()
                },
                SPIKE,
            )
            .expect("le pack doit compiler");
            let mut engine = Engine::new(domain);
            let mut last = Verdict::default();
            for ts in (0..=180).step_by(20) {
                last = engine
                    .ingest(Sample {
                        subject: "s".into(),
                        ts,
                        raw: vec![0.0, 1.0],
                    })
                    .expect("chaque tick rend un verdict");
            }
            last.bonus
        };
        // 10 ticks at 20 s: a cap of 16 keeps ts=0, older than the cutoff 180-120=60.
        assert_eq!(fired(16), 20.0, "la fenetre couvre les 2 minutes");
        // A cap of 4 keeps ts=120..180 only: the span is not covered.
        assert_eq!(fired(4), 0.0, "fenetre tronquee par le plafond");
    }

    /// The compiled pack is readable, so a host can check the flags it raises against the ones
    /// it reads.
    #[test]
    fn the_compiled_pack_is_readable() {
        let spec =
            tw_lang::parse_domain("marker load weight 1\n").expect("le domaine doit se lire");
        let rules = "rule r:\n  when load above 0.5\n  then flag on alarm\n  because \"x\"\n";
        let domain =
            MarkerDomain::new(Config::from_domain(spec), rules).expect("le pack doit compiler");
        assert_eq!(domain.pack().flag_names(), ["alarm"]);
    }

    /// A domain's own bands: a level is entered at its cut and left only `hysteresis` points
    /// under it. Without `bands`, the core's cuts, no hysteresis.
    #[test]
    fn a_domain_bands_its_score_with_hysteresis() {
        let levels = |text: &str| {
            let spec = tw_lang::parse_domain(text).expect("le domaine doit se lire");
            let rules = "rule r:\n  when load above 2\n  then add 1 points\n  because \"x\"\n";
            let domain =
                MarkerDomain::new(Config::from_domain(spec), rules).expect("le pack doit compiler");
            let mut engine = Engine::new(domain);
            [0.5, 0.40, 0.36, 0.15, 0.11]
                .into_iter()
                .enumerate()
                .map(|(ts, load)| {
                    engine
                        .ingest(Sample {
                            subject: "s".into(),
                            ts: ts as i64,
                            raw: vec![load],
                        })
                        .expect("chaque tick rend un verdict")
                        .level
                })
                .collect::<Vec<u8>>()
        };
        let plain = "marker load weight 1\nscore smoothed by 1\n";
        // Scores 50, 40, 36, 15, 11 against the core's cuts 20 / 45 / 70.
        assert_eq!(levels(plain), [2, 1, 1, 0, 0]);
        // Same cuts, hysteresis 8: level 2 holds down to 37, level 1 down to 12.
        assert_eq!(
            levels(&format!("{plain}bands 20 45 70 hysteresis 8\n")),
            [2, 2, 1, 1, 0]
        );
        // Other cuts, no hysteresis: 50 is level 3 from 48.
        assert_eq!(levels(&format!("{plain}bands 10 30 48\n")), [3, 2, 2, 1, 1]);
    }

    /// The domain-level settings reach the config; without them the defaults stay.
    #[test]
    fn a_domain_config_takes_its_window_and_score_smoothing() {
        let plain = "kind drone:\n  marker state is one of [idle, busy]\nentity d1 is drone\n";
        let spec = tw_lang::parse_domain(plain).expect("le domaine doit se lire");
        let cfg = Config::from_domain(spec);
        assert_eq!((cfg.window_cap, cfg.score_alpha), (64, 0.25));
        let spec = tw_lang::parse_domain(&format!("{plain}window 12\nscore smoothed by 0.6\n"))
            .expect("le domaine doit se lire");
        let cfg = Config::from_domain(spec);
        assert_eq!((cfg.window_cap, cfg.score_alpha), (12, 0.6));
    }

    /// `drift ... restart` and `drift ... no restart` set the detector's policy; without either,
    /// the core's default (restart) applies.
    #[test]
    fn a_domain_config_takes_its_drift_restart_policy() {
        let policy = |clause: &str| {
            let spec = tw_lang::parse_domain(&format!("marker load drift 0.02 1.0{clause}\n"))
                .expect("le domaine doit se lire");
            Config::from_domain(spec)
                .drift
                .expect("la derive est declaree")
                .restart_on_signal
        };
        assert!(policy(""), "le defaut du coeur");
        assert!(policy(" restart"));
        assert!(!policy(" no restart"));
    }

    /// Host metadata is inert: the same domain with and without `with` clauses and `host` lines
    /// gives the same config and the same verdicts, tick for tick.
    #[test]
    fn host_metadata_changes_nothing_in_the_engine() {
        let plain = "marker rate smoothed by 0.3 weight 1, drift 0.01 0.15\nmarker spike\n";
        let annotated = "\
host cached-flags [alarm, calm]
marker rate smoothed by 0.3 weight 1, drift 0.01 0.15 with from [hits], as rate, window 4
marker spike with as impulse
host retry 2
";
        let run = |text: &str| {
            let spec = tw_lang::parse_domain(text).expect("le domaine doit se lire");
            let domain =
                MarkerDomain::new(Config::from_domain(spec), RULES).expect("le pack doit compiler");
            let mut engine = Engine::new(domain);
            (0..20)
                .map(|ts| {
                    let v = engine
                        .ingest(Sample {
                            subject: "s".into(),
                            ts,
                            raw: vec![if ts < 10 { 0.1 } else { 0.9 }, (ts % 3) as f64],
                        })
                        .expect("chaque tick rend un verdict");
                    (v.score.to_bits(), v.drift, v.why)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(run(plain), run(annotated));
    }

    /// A config built from a `.domain` whose markers were edited in Rust so they no longer mirror
    /// the slots, or so a categorical slot is smoothed, weighted or drift-tracked, is refused: the
    /// pack would otherwise compile against one table while the host pushes another.
    #[test]
    fn a_domain_config_must_mirror_its_slots() {
        let spec = tw_lang::parse_domain(
            "kind drone:\n  marker state is one of [idle, busy]\nentity d1 is drone\nmarker load\n",
        )
        .expect("le domaine doit se lire");
        let base = Config::from_domain(spec);
        let rules = "rule r:\n  when d1.state is busy\n  then add 1 points\n  because \"x\"\n";
        assert!(MarkerDomain::new(base.clone(), rules).is_ok());

        let mut extra = base.clone();
        extra.markers.push(MarkerSpec::raw("extra"));
        let mut renamed = base.clone();
        renamed.markers[1].name = "other".into();
        let mut smoothed = base.clone();
        smoothed.markers[0].smoothing = Smoothing::Ema { alpha: 0.5 };
        let mut weighted = base.clone();
        weighted.markers[0].weight = 1.0;
        let mut drifting = base;
        drifting.drift = Some(DriftSpec {
            marker: 0,
            delta: 0.0,
            lambda: 1.0,
            restart_on_signal: true,
        });
        for cfg in [extra, renamed, smoothed, weighted, drifting] {
            if MarkerDomain::new(cfg, rules).is_ok() {
                panic!("un config qui ne reflete plus son domaine doit etre refuse");
            }
        }
    }
}
