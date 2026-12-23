//! The rules DSL abstract syntax tree. Domain-agnostic: markers and groups are names until
//! [`super::resolve`](fn@super::resolve) binds them to indices against a domain's indicator
//! registry. The tree is generic over how a name is represented ([`Names`]): the parser produces
//! a [`Parsed`] tree (names are `String`), the resolver produces a [`Resolved`] tree (a marker is
//! a `usize` index, a group is the `Vec<usize>` of its members, a categorical value is its code).
//! Same grammar, two stages, one set of types.

/// How a stage of the pipeline represents the names a condition can reference: a single MARKER
/// (an indicator), a GROUP (a named set of markers) and a categorical VALUE (`engaged` in
/// `state is engaged`). Parsing leaves all three as text; resolution binds a marker to its index,
/// inlines a group to its member indices and turns a value into its code.
pub trait Names {
    type Marker: Clone + core::fmt::Debug;
    type Group: Clone + core::fmt::Debug;
    type Value: Clone + core::fmt::Debug;
    /// An entity SELECTOR (`drone(any) state`). It exists only before resolution: the resolver
    /// expands every selector into the slots it matches, so the resolved stage cannot hold one
    /// (its type is uninhabited) and the evaluator never sees a selector.
    type Selector: Clone + core::fmt::Debug;
}

/// The parser's stage: every name is still text.
#[derive(Clone, Copy, Debug)]
pub struct Parsed;
impl Names for Parsed {
    type Marker = String;
    type Group = String;
    type Value = String;
    type Selector = Selector;
}

/// The resolver's stage: a marker is an index into the domain registry, a group is its members,
/// a categorical value is its CODE (its index in the marker's declared value set). A selector
/// has been expanded away, so none remains ([`core::convert::Infallible`]).
#[derive(Clone, Copy, Debug)]
pub struct Resolved;
impl Names for Resolved {
    type Marker = usize;
    type Group = Vec<usize>;
    type Value = usize;
    type Selector = core::convert::Infallible;
}

/// `<kind>(<pick> [where <filter>]) [<marker>]`: the markers of the entities of a domain kind that
/// `pick` chooses (`drone(any) state`, `drone(role command) hull`, `drone(d1) state`), optionally
/// narrowed per entity by a filter on the same entity's markers (`pilot(any where state is flying)
/// damage`). Only meaningful against a domain declaration (`.domain`): the resolver expands it into
/// slot indices.
#[derive(Clone, Debug, PartialEq)]
pub struct Selector {
    /// The kind, as the domain declares it.
    pub kind: String,
    /// Which entities of the kind.
    pub pick: Pick,
    /// The kind's marker. `None` when omitted, which a kind with exactly one marker allows.
    pub marker: Option<String>,
    /// `where <filter>`: a test on other markers of the SAME entity, evaluated per entity and
    /// tick. Only the entities passing it count for the pick (see [`Filter`]).
    pub filter: Option<Filter>,
}

impl core::fmt::Display for Selector {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}(", self.kind)?;
        match &self.pick {
            Pick::Any => write!(f, "any")?,
            Pick::All => write!(f, "all")?,
            Pick::None => write!(f, "none")?,
            Pick::Entity(e) => write!(f, "{e}")?,
            Pick::Attribute { name, value } => write!(f, "{name} {value}")?,
        }
        if let Some(filter) = &self.filter {
            write!(f, " where {filter}")?;
        }
        write!(f, ")")?;
        if let Some(m) = &self.marker {
            write!(f, " {m}")?;
        }
        Ok(())
    }
}

/// The `where` clause of a [`Selector`]: a boolean test on the markers of ONE entity of the
/// selector's kind, evaluated for each entity on each tick (`state is flying`, `damage high`,
/// `not state is destroyed`, `state is flying and damage above 0.2`). It is what lets a rule skip
/// the entities a host declares but does not use (a pilot slot nobody holds): they fail the
/// filter, and the pick quantifies over the others.
#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    /// `<marker> is <value>` or `<marker> high|strong|above N|below N`, on the entity's own marker.
    Test { marker: String, test: Test<Parsed> },
    /// `not <filter>`.
    Not(Box<Filter>),
    /// `<filter> and <filter> ...`.
    All(Vec<Filter>),
    /// `<filter> or <filter> ...`.
    Any(Vec<Filter>),
}

impl core::fmt::Display for Filter {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // A compound inside a compound or under `not` is parenthesised, so the text reads back
        // with the structure it was parsed with.
        fn operand(f: &mut core::fmt::Formatter<'_>, x: &Filter) -> core::fmt::Result {
            match x {
                Filter::All(_) | Filter::Any(_) => write!(f, "({x})"),
                _ => write!(f, "{x}"),
            }
        }
        match self {
            Filter::Test { marker, test } => match test {
                Test::Cmp(Comparator::High) => write!(f, "{marker} high"),
                Test::Cmp(Comparator::Strong) => write!(f, "{marker} strong"),
                Test::Cmp(Comparator::Above(n)) => write!(f, "{marker} above {n}"),
                Test::Cmp(Comparator::Below(n)) => write!(f, "{marker} below {n}"),
                Test::Is(value) => write!(f, "{marker} is {value}"),
            },
            Filter::Not(inner) => {
                write!(f, "not ")?;
                operand(f, inner)
            }
            Filter::All(items) | Filter::Any(items) => {
                let sep = if matches!(self, Filter::All(_)) {
                    " and "
                } else {
                    " or "
                };
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, "{sep}")?;
                    }
                    operand(f, x)?;
                }
                Ok(())
            }
        }
    }
}

/// The entities a [`Selector`] chooses among those of its kind.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    /// `any`: at least one of them (a state), or each one's own edge (an event).
    Any,
    /// `all`: every one of them.
    All,
    /// `none`: not one of them.
    None,
    /// `<entity>`: that entity only.
    Entity(String),
    /// `<attribute> <value>`: the entities declared `with <attribute> <value>`. One match is that
    /// entity; several read as [`Pick::Any`].
    Attribute { name: String, value: String },
}

/// How a test over a SET of markers is quantified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quantifier {
    /// At least one member passes.
    Any,
    /// Every member passes (and the set is not empty).
    All,
    /// No member passes.
    None,
}

/// The test a quantified predicate applies to each member: a magnitude comparison or a
/// categorical value.
#[derive(Clone, Debug)]
pub enum Test<N: Names> {
    /// `high`, `strong`, `above N`, `below N`.
    Cmp(Comparator),
    /// `is <value>`.
    Is(N::Value),
}

/// Written by hand: a derive would bound the stage type, not its value type.
impl PartialEq for Test<Parsed> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Test::Cmp(a), Test::Cmp(b)) => a == b,
            (Test::Is(a), Test::Is(b)) => a == b,
            _ => false,
        }
    }
}

/// A whole rule pack: groups, rules, optional channels and alert wiring, and the bonus cap.
#[derive(Clone, Debug)]
pub struct Program<N: Names> {
    pub groups: Vec<Group>,
    pub rules: Vec<Rule<N>>,
    pub channels: Vec<Channel<N>>,
    pub alert: Option<Alert>,
    /// Cap on the summed `Add` bonus (the `bonus cap N` directive). `INFINITY` if undeclared.
    pub bonus_cap: f64,
    /// The unit of the host's timestamp axis (the `timebase <unit>` directive). Every temporal
    /// quantity in this program is already expressed in it: the parser scaled the authored
    /// durations on the way in, so nothing downstream converts. [`Timebase::Seconds`] if
    /// undeclared, which is the identity and leaves every pre-existing pack unchanged.
    pub timebase: Timebase,
    /// Marker NAMES by index, as the pack wrote them. Filled by the resolver (empty on a
    /// [`Parsed`] program, which still carries names inline). It exists so provenance can say
    /// `rapid-losses >= 0.7` instead of `m3 >= 0.7`: resolution replaces names with indices, and
    /// without this table the explanation - the one output whose whole purpose is to be understood -
    /// would be the only place the reader has to decode indices by hand.
    ///
    /// An entry is empty for a marker the pack never referenced. Nothing reads this at evaluation
    /// time; it is paid for once, at compile time.
    pub marker_names: Vec<String>,
    /// The declared value set of each categorical marker, by marker index, so provenance can say
    /// `state is engaged` instead of `state is #1`. Filled by the resolver from the registry
    /// (empty on a [`Parsed`] program); an entry is empty for a numeric marker. Compile-time data,
    /// like [`Self::marker_names`]: nothing reads it at evaluation time.
    pub marker_values: Vec<Vec<String>>,
}

/// A named set of markers, referenced by the `any of`/`all of`/`none of` predicates.
#[derive(Clone, Debug)]
pub struct Group {
    pub name: String,
    /// The member marker names. Empty on a parsed group declared by a selector; the resolver
    /// fills it with the slot names the selector matched, in slot order.
    pub members: Vec<String>,
    /// `group <name> = <kind>(<pick>) [<marker>]`: the members are the slots the selector matches
    /// (`any` and `all` both mean every matching slot; `none` and a `where` filter are refused by
    /// the parser).
    pub selector: Option<Selector>,
}

/// `rule <id>: when <trigger> then <effect> [for <duration>] because "<text>"`. `when` is a
/// [`Trigger`]: a level condition (classic) or a Maloya event expression (temporal).
#[derive(Clone, Debug)]
pub struct Rule<N: Names> {
    pub id: String,
    pub when: Trigger<N>,
    pub then: Effect,
    /// `for <duration>`, on an EVENT rule only, in timebase units (above 0): the rule keeps firing,
    /// with its effect, on every tick less than this long after an instant its event fired. Without
    /// it an event rule fires on that one tick, so its effect lasts one tick, whatever the cadence:
    /// `then add 20 points for 1 second` keeps the same weight on the score at 1 Hz and at 4 Hz.
    pub hold: Option<u32>,
    pub because: String,
}

/// `channel <id>: weights { ... } actionable when <condition>`.
#[derive(Clone, Debug)]
pub struct Channel<N: Names> {
    pub id: String,
    pub weights: Vec<(N::Marker, f64)>,
    pub actionable: Condition<N>,
}

/// `alert = <channel> { or <channel> } [present separately]`.
#[derive(Clone, Debug)]
pub struct Alert {
    pub channels: Vec<String>,
    pub present_separately: bool,
}

/// A boolean combination of [`Predicate`]s, optionally evaluated over a [`Span`].
#[derive(Clone, Debug)]
pub enum Condition<N: Names> {
    All(Vec<Condition<N>>),
    Any(Vec<Condition<N>>),
    Not(Box<Condition<N>>),
    /// `<condition> over the last N <unit>` / `<condition> sustained over N days`: the inner
    /// condition must hold across the ticks the span covers - or, with
    /// [`WindowQuantifier::AtLeastOnce`], on any ONE of them.
    Windowed {
        inner: Box<Condition<N>>,
        span: Span,
        quantifier: WindowQuantifier,
    },
    Pred(Predicate<N>),
}

impl<N: Names> Condition<N> {
    /// The level `any` of a filtered selector (`pilot(any where state is flying) damage high`):
    /// one branch per entity, `F_i and T_i`, any of which holding makes the condition hold.
    ///
    /// It evaluates as the plain `or` of the branches; the extra one-item [`Condition::Any`]
    /// around them only marks the node for provenance, which then names the entity whose branch
    /// held (`... (matched p2.damage)`) as a quantified `any` does. The parser never builds a
    /// one-item `or` (a lone operand is returned as itself), so a written pack cannot produce
    /// this shape, and the evaluator needs no new node.
    pub fn per_entity_any(branches: Vec<Condition<N>>) -> Self {
        Condition::Any(vec![Condition::Any(branches)])
    }

    /// The branches of a [`Condition::per_entity_any`], or `None` for any other condition.
    pub fn as_per_entity_any(&self) -> Option<&[Condition<N>]> {
        match self {
            Condition::Any(outer) if outer.len() == 1 => match &outer[0] {
                Condition::Any(branches) => Some(branches),
                _ => None,
            },
            _ => None,
        }
    }
}

/// A duration filter on a STATE (`is v for at least t` / `is v less than t`): the state is only
/// considered to hold once its current run has lasted >= t (`AtLeast`), or while it is still < t
/// (`LessThan`). In [`Timebase`] units, like every other temporal quantity here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duration {
    AtLeast(u32),
    LessThan(u32),
}

/// An optional temporal BOUND on a composite operator, in [`Timebase`] units. `Within` caps the
/// composition's span at <= t (`within t`); `AtLeast` requires >= t (`by t` for precedes, `for t`
/// for overlapping / occurs). What "span" means is per operator (gap for precedes, overlap length
/// for overlapping / occurs-of-two-states).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    Within(u32),
    AtLeast(u32),
}

/// The unit of the timestamp axis the HOST stamps its events with, declared by the pack's
/// `timebase` directive and defaulting to seconds.
///
/// Every temporal quantity in a compiled pack ([`Duration`], [`Bound`], [`Span::Units`]) is
/// expressed in these units, and the parser converts the durations the author wrote in human units
/// into them. That conversion is the whole point: `within 2 seconds` means two seconds whatever
/// the host's clock granularity, instead of meaning "2" and hoping the host agrees.
///
/// It exists because the unit used to be implicit and hard-coded to seconds. A host that samples
/// faster than 1 Hz cannot stamp in whole seconds without making every event inside one second
/// simultaneous, so it stamps in ticks instead and every bound in its pack silently means something
/// other than what it says. Declaring the axis makes that a property of the pack, checkable against
/// what the host actually pushes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Timebase {
    /// The host stamps in whole seconds. The historical behaviour, and the default, so every pack
    /// written before the directive existed keeps its exact meaning.
    #[default]
    Seconds,
    /// The host stamps in milliseconds: sub-second orderings survive, and `within 1 second` is
    /// expressible.
    Milliseconds,
    /// The host stamps a counter that is NOT time: a machine cycle, a game turn, a transaction
    /// number, a sample index. Durations are written in `units` (`within 3 units`, `for 2 units`,
    /// `over the last 10 units`) and kept as written; a real unit (`seconds`, `minutes`) is a
    /// compile error, since nothing says how long a unit lasts. On a real axis, `units` is the
    /// error. So a pack can never mix the two in silence.
    Units,
}

impl Timebase {
    /// How many axis units make one second: the factor the parser scales authored durations by.
    /// `None` on a [`Timebase::Units`] axis, which is not time.
    pub fn units_per_second(self) -> Option<u32> {
        match self {
            Timebase::Seconds => Some(1),
            Timebase::Milliseconds => Some(1000),
            Timebase::Units => None,
        }
    }

    /// The suffix provenance renders quantities with, so a witness reads in the unit the pack
    /// declared rather than in a raw count the reader has to convert.
    pub fn suffix(self) -> &'static str {
        match self {
            Timebase::Seconds => "s",
            Timebase::Milliseconds => "ms",
            Timebase::Units => "u",
        }
    }
}

/// A length of the host's axis as a `.domain` writes it (a half-life, a window span): a real
/// duration, kept in seconds whatever unit was written (`2 seconds`, `500 milliseconds`), or a
/// count of axis units on a `timebase units` axis (`3 units`). The `.domain` does not know the
/// pack's axis; [`AxisLength::in_axis_units`] converts once the pair is compiled, and refuses a
/// mismatch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AxisLength {
    Seconds(f64),
    Units(f64),
}

impl AxisLength {
    /// The number as written, in seconds or in units.
    pub fn value(self) -> f64 {
        match self {
            AxisLength::Seconds(v) | AxisLength::Units(v) => v,
        }
    }

    /// This length in the units the host stamps on axis `tb`. A real duration on a `units` axis, or
    /// a count of units on a time axis, is an error: neither has a meaning on the other.
    pub fn in_axis_units(self, tb: Timebase) -> Result<f64, String> {
        match (self, tb.units_per_second()) {
            (AxisLength::Seconds(s), Some(ups)) => Ok(without_noise(s * f64::from(ups))),
            (AxisLength::Units(u), None) => Ok(u),
            (AxisLength::Seconds(s), None) => Err(format!(
                "{s} seconds on a `timebase units` axis: write the length in units"
            )),
            (AxisLength::Units(u), Some(_)) => Err(format!(
                "{u} units on a time axis: `units` needs `timebase units` in the pack"
            )),
        }
    }
}

/// A whole number of units that a decimal length missed by a rounding error or two (16.1 seconds is
/// 16100.000000000002 ms): the pack's own durations are whole, and the two are compared.
fn without_noise(units: f64) -> f64 {
    let whole = units.round();
    if (units - whole).abs() <= 4.0 * f64::EPSILON * whole.abs() {
        whole
    } else {
        units
    }
}

/// A STATE expression (Maloya `is`): something that HOLDS over an interval. In this core a state
/// reuses the existing scalar/boolean [`Condition`] as its level language, so the classic packs are
/// unaffected and the temporal layer sits on top. `duration` is an optional run-length filter.
#[derive(Clone, Debug)]
pub struct StateExpr<N: Names> {
    pub cond: Condition<N>,
    pub duration: Option<Duration>,
}

/// An EVENT expression (Maloya event): something that fires at an INSTANT. Either the rising edge of
/// a state (`becomes <state>`) or the result of a temporal operator derived from Allen's interval
/// algebra. Its sort is DISTINCT from [`StateExpr`] so ill-formed rules (an operator fed a state
/// where it needs an event, or vice versa) are rejected at parse / resolve time, not silently.
#[derive(Clone, Debug)]
pub enum EventExpr<N: Names> {
    /// `becomes <state>`: true only on the tick the state goes false (previous tick) -> true
    /// (current tick). Turns a STATE (a persisting level) into an EVENT (an instant).
    Becomes(StateExpr<N>),
    /// `becomes <kind>(<pick>) <marker> <test>`, the selector being the whole state (no
    /// parentheses, no `and` / `or` / `not` / window around it). Parsed-stage only: the resolver
    /// rewrites it to per-entity edges joined by [`EventExpr::Or`] when the selector reads as
    /// `any` (so it fires each time any one entity has its edge), to a single [`EventExpr::Becomes`]
    /// when it matches one entity, and to the edge of the quantified state for `all` / `none`.
    BecomesSelected {
        selector: N::Selector,
        test: Test<N>,
        duration: Option<Duration>,
    },
    /// `<event> occurs while <state>` (`Occurs(e, s)`): fires on the FIRST tick, within the current
    /// contiguous run of `state`, at which `event` fires.
    Occurs {
        event: Box<EventExpr<N>>,
        state: StateExpr<N>,
        /// Which entry of [`Snapshot::fired_in_run`] remembers this node. Numbered by
        /// [`compile`]; 0 before.
        ///
        /// [`Snapshot::fired_in_run`]: crate::eval::Snapshot::fired_in_run
        /// [`compile`]: crate::eval::compile
        run: usize,
    },
    /// `<state> occurs while <state>` (`Occurs(s, s)`): the FIRST partial superposition of the two
    /// state runs (whichever starts second, during the other). Optional bound on the overlap length.
    OccursState {
        first: StateExpr<N>,
        second: StateExpr<N>,
        bound: Option<Bound>,
    },
    /// `<event> during <state>` (`During`): fires EACH time `event` fires while `state` holds
    /// (unlike `Occurs(e, s)`, which fires only the first time per run).
    During {
        event: Box<EventExpr<N>>,
        state: StateExpr<N>,
    },
    /// `no <event> during <state>` (absence, the DUAL of `During`): fires WHILE `state` holds (with
    /// its optional duration filter) and `event` has fired at NO tick of `state`'s current run.
    /// This is the one operator that reasons over the ABSENCE of an event across an interval - what
    /// a level condition cannot express, since a marker staying low is absence of MAGNITUDE, not
    /// absence of OCCURRENCE. The absence is checked over `state`'s RAW level run (from its onset),
    /// so `for at least N seconds` gates WHEN it may fire without shrinking the inspected interval.
    Absent {
        event: Box<EventExpr<N>>,
        state: StateExpr<N>,
        /// As for [`EventExpr::Occurs`].
        run: usize,
    },
    /// `<event> precedes <event>` (`Precedes`): `first` immediately precedes `then` (no occurrence
    /// of either between them). Optional bound on the gap (`within t` = gap <= t; `by t` = >= t).
    Precedes {
        first: Box<EventExpr<N>>,
        then: Box<EventExpr<N>>,
        bound: Option<Bound>,
    },
    /// `<state> overlapping <state>` (`Overlapping`): `first` starts, then `second` starts while
    /// `first` still holds, then `first` ends while `second` still holds. Fires when `first` ends.
    /// Optional bound on the overlap length (`within t` = <= t; `for t` = >= t).
    Overlapping {
        first: StateExpr<N>,
        second: StateExpr<N>,
        bound: Option<Bound>,
    },
    /// `{ <event> or ... or <event> }`: fires when any sub-event fires.
    Or(Vec<EventExpr<N>>),
    /// `{ <event> and ... and <event> }`: fires the first tick at which every sub-event has fired
    /// at least once (within the retained window).
    And(Vec<EventExpr<N>>),
}

/// What a rule's `when` is: a LEVEL trigger (fires WHILE a condition holds - the classic behaviour,
/// used by the gambling/fraud packs) or an EVENT trigger (fires on the instant an event fires - the
/// Maloya temporal layer). A pack that uses no temporal keyword yields only [`Trigger::Level`], so
/// existing domains are unchanged.
#[derive(Clone, Debug)]
pub enum Trigger<N: Names> {
    Level(Condition<N>),
    Event(EventExpr<N>),
}

/// A window length. `hours`/`minutes` are lowered to [`Span::Units`] in the parser, so the
/// rest of the pipeline only ever sees these three.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    Events(u32),
    Days(u32),
    /// A wall-clock length, in the pack's [`Timebase`] units (seconds unless declared otherwise).
    Units(u32),
}

/// How much of a window a condition has to hold over.
///
/// [`Self::Each`] is the original - and still the default - reading: `x high over the last 5
/// events` means x was high on EVERY one of those ticks. It answers "is this the situation", and
/// it is the right question for a sustained level.
///
/// [`Self::AtLeastOnce`] answers the other one - "has this happened lately" - which no level
/// condition could express before: the temporal operators reason on impulses, so a state that
/// merely flickered inside the window was invisible unless it happened to be up on the tick
/// being evaluated. Both readings are pure functions of the window; neither introduces a timer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowQuantifier {
    /// The inner condition holds on every tick the span covers.
    #[default]
    Each,
    /// The inner condition holds on at least one tick the span covers.
    AtLeastOnce,
}

/// A leaf test against an already-computed value. The DSL never recomputes a marker.
#[derive(Clone, Debug)]
pub enum Predicate<N: Names> {
    /// `<marker> high|strong|above <n>|below <n>`.
    Marker { marker: N::Marker, cmp: Comparator },
    /// `<marker> is <value>`: a CATEGORICAL marker holds one value of its declared set. Resolved,
    /// `value` is the value's code (its index in the set), and the test is an exact equality of
    /// the marker's f64 against that code: a NaN or non-integral value never matches.
    Is { marker: N::Marker, value: N::Value },
    /// `any of <group> is high`.
    AnyHigh(N::Group),
    /// `all of <group> are high`.
    AllHigh(N::Group),
    /// `none of <group> is high`.
    NoneHigh(N::Group),
    /// A test over a set of markers: `any of <group> is <value>` (`all of .. are`, `none of ..
    /// is`), and, once resolved, a selector over several entities (`drone(any) state is engaged`,
    /// `drone(all) hull above 0.5`). Every member is tested alike: a resolved categorical test
    /// carries one code, valid for every member since they share one value set.
    Quantified {
        quant: Quantifier,
        members: N::Group,
        test: Test<N>,
    },
    /// `<kind>(<pick>) [<marker>] <test>`: a selector, parsed-stage only. The resolver turns it
    /// into a [`Predicate::Marker`] / [`Predicate::Is`] on one slot when it matches one entity,
    /// and into a [`Predicate::Quantified`] over the matching slots otherwise.
    Select {
        selector: N::Selector,
        test: Test<N>,
    },
    /// `drift rising` (reads the Page-Hinkley state).
    DriftRising,
    /// `<marker> above population quantile <q>` (reads a calibrated table).
    AbovePopQuantile { marker: N::Marker, q: f64 },
    /// `score >= <n>` (a channel's banded score, not a marker).
    ScoreAtLeast(f64),
    /// `score above population quantile <q>`.
    ScoreAbovePopQuantile(f64),
}

/// `high` means value >= 0.35 (the explanation threshold); `strong` means >= 0.70; `above N`
/// means >= N; `below N` means < N, strictly, so a value equal to N is neither below it nor (for
/// `above N`) outside it.
///
/// `below N` is its own comparator rather than `not (above N)`: a NaN value (a slot the host left
/// undefined; the C ABI refuses non-finite values, so only an in-process host can produce one) is
/// neither above nor below anything, where the negation would call it below.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Comparator {
    High,
    Strong,
    Above(f64),
    Below(f64),
}

impl Comparator {
    /// The numeric bound this comparator tests against: `value >=` it for `high`, `strong` and
    /// `above`, `value <` it for `below`. [`Comparator::holds`] applies the right one.
    pub fn threshold(self) -> f64 {
        match self {
            Comparator::High => 0.35,
            Comparator::Strong => 0.70,
            Comparator::Above(t) | Comparator::Below(t) => t,
        }
    }

    /// Whether `value` passes this comparator. NaN passes none of them.
    pub fn holds(self, value: f64) -> bool {
        match self {
            Comparator::Below(t) => value < t,
            _ => value >= self.threshold(),
        }
    }
}

/// What a fired rule does to the score.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Add `n` points to the capped rule bonus.
    Add(f64),
    /// Multiply the post-bonus score by `factor` (a corroboration dampener).
    Dampen(f64),
    /// Route the subject to a named channel/label; does not touch the score.
    Flag(String),
    /// Publish a named NUMBER for the host to read; does not touch the score.
    ///
    /// The quantified sibling of [`Effect::Flag`]: where a flag says "this
    /// condition holds", a directive says "and here is how much". The core
    /// attaches no meaning to either the name or the value - it is the host that
    /// decides that `wave_delay = 12` is twelve seconds, exactly as it decides
    /// what a flag makes happen. Read back through the host surface by name.
    ///
    /// It stays an ADVISORY, not a command: the value is a pure function of the
    /// ingested past, published on the tick its rule fired, with no schedule and
    /// no memory of its own.
    Set { name: String, value: f64 },
}
