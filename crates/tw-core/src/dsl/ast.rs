//! The rules DSL abstract syntax tree. Domain-agnostic: markers and groups are names until
//! [`super::resolve`] binds them to indices against a domain's indicator registry. The tree is
//! generic over how a name is represented ([`Names`]): the parser produces a [`Parsed`] tree
//! (names are `String`), the resolver produces a [`Resolved`] tree (a marker is a `usize` index,
//! a group is the `Vec<usize>` of its members). Same grammar, two stages, one set of types.

/// How a stage of the pipeline represents the two kinds of name a condition can reference: a
/// single MARKER (an indicator) and a GROUP (a named set of markers). Parsing leaves both as
/// text; resolution binds a marker to its index and inlines a group to its member indices.
pub trait Names {
    type Marker: Clone + core::fmt::Debug;
    type Group: Clone + core::fmt::Debug;
}

/// The parser's stage: every name is still text.
#[derive(Clone, Copy, Debug)]
pub struct Parsed;
impl Names for Parsed {
    type Marker = String;
    type Group = String;
}

/// The resolver's stage: a marker is an index into the domain registry, a group is its members.
#[derive(Clone, Copy, Debug)]
pub struct Resolved;
impl Names for Resolved {
    type Marker = usize;
    type Group = Vec<usize>;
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
}

/// A named set of markers, referenced by the `any of`/`all of`/`none of` predicates.
#[derive(Clone, Debug)]
pub struct Group {
    pub name: String,
    pub members: Vec<String>,
}

/// `rule <id>: when <condition> then <effect> because "<text>"`.
#[derive(Clone, Debug)]
pub struct Rule<N: Names> {
    pub id: String,
    pub when: Condition<N>,
    pub then: Effect,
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
    /// condition must hold across the ticks the span covers.
    Windowed {
        inner: Box<Condition<N>>,
        span: Span,
    },
    Pred(Predicate<N>),
}

/// A window length. `hours`/`minutes` are lowered to [`Span::Seconds`] in the parser, so the
/// rest of the pipeline only ever sees these three.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    Events(u32),
    Days(u32),
    Seconds(u32),
}

/// A leaf test against an already-computed value. The DSL never recomputes a marker.
#[derive(Clone, Debug)]
pub enum Predicate<N: Names> {
    /// `<marker> high|strong|above <n>`.
    Marker { marker: N::Marker, cmp: Comparator },
    /// `any of <group> is high`.
    AnyHigh(N::Group),
    /// `all of <group> are high`.
    AllHigh(N::Group),
    /// `none of <group> is high`.
    NoneHigh(N::Group),
    /// `drift rising` (reads the Page-Hinkley state).
    DriftRising,
    /// `<marker> above population quantile <q>` (reads a calibrated table).
    AbovePopQuantile { marker: N::Marker, q: f64 },
    /// `score >= <n>` (a channel's banded score, not a marker).
    ScoreAtLeast(f64),
    /// `score above population quantile <q>`.
    ScoreAbovePopQuantile(f64),
}

/// `high` means value >= 0.35 (the explanation threshold); `strong` means >= 0.70.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Comparator {
    High,
    Strong,
    Above(f64),
}

impl Comparator {
    /// The numeric threshold this comparator tests `value >=` against.
    pub fn threshold(self) -> f64 {
        match self {
            Comparator::High => 0.35,
            Comparator::Strong => 0.70,
            Comparator::Above(t) => t,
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
}
