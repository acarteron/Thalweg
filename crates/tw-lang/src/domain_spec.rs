//! The domain declaration (`.domain`): WHAT exists in one subject (kinds, entities, markers), read
//! by the same hand-written lexer as the `.rules` packs, so it works natively, in WASM and through
//! the C ABI with no new dependency. It holds no threshold and no decision: those live in the
//! `.rules` pack compiled against it.
//!
//! [`parse_domain`] turns the text into a [`DomainSpec`]: the declarations as written, plus a
//! flattened SLOT table, one slot per subject marker and per (entity, kind marker), in declaration
//! order. That order is the order a host pushes values in. Two optional domain-level settings,
//! `window` and `score smoothed`, say how much history the engine keeps and how fast the verdict
//! moves, each either per tick (`window 96`, `score smoothed by 0.5`) or on the time axis
//! (`window 96 seconds`, `score smoothed with half-life 1 second`). The spec implements
//! [`IndicatorRegistry`], so a pack compiles against it directly ([`super::compile_with_domain`]).
//!
//! The text may also carry HOST METADATA: a `with` clause on a marker (`with from damage_dealt, as
//! rate, window 4`) and `host <key> <value>` lines at top level (`host cached-flags [regroup,
//! withdraw]`). The core stores them as written ([`MetaValue`]) and never interprets them: they
//! have no effect on slots, compilation or scoring, and exist so a host can keep its own
//! derivations next to the markers they feed instead of in a second file with its own parser.
//!
//! A marker may be COMPUTED (`marker ping = pings > 0`, `marker sweep = sum of pings over 20
//! seconds`): the host does not push it, the domain derives it each tick from markers declared
//! above it ([`super::formula`]). Computed markers are not slots: they take the indices after
//! every pushed slot, in file order, so the value array a host pushes stays the pushed slots, and
//! the pack, [`DomainSpec::slot_index`] and the debug reads still find them by name.
//!
//! See `docs/entities.md` for the grammar (EBNF), the slot order and the checks.

use super::ast::AxisLength;
use super::formula::{Expr, Formula, render_formula};
use super::lexer::{Tok, Token, lex};
use super::parser::MAX_NESTING;
use super::resolve::IndicatorRegistry;
use std::collections::{HashMap, HashSet};

/// Words a `.domain` name cannot take: the selector quantifiers of the rules surface
/// (`drone(any)`, `drone(all)`, `drone(none)`). A kind, entity, marker or attribute named after
/// one would make a selector ambiguous.
pub const RESERVED_NAMES: [&str; 3] = ["any", "all", "none"];

/// A failure to read or validate a `.domain` text, with the offending source line.
#[derive(Clone, Debug, PartialEq)]
pub struct DomainError {
    pub msg: String,
    pub line: usize,
}

impl core::fmt::Display for DomainError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "domain error (line {}): {}", self.line, self.msg)
    }
}

impl std::error::Error for DomainError {}

/// Page-Hinkley parameters declared with `drift <delta> <lambda> [restart | no restart]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drift {
    /// Per-step slack, finite and `>= 0`.
    pub delta: f64,
    /// Detection threshold, finite and `> 0`.
    pub lambda: f64,
    /// What a declared change point does to the detector's reference: `Some(true)` for `restart`
    /// (re-base on the regime just found), `Some(false)` for `no restart` (keep the whole history),
    /// `None` when the text does not say, and the loader picks the core's default (restart).
    pub restart: Option<bool>,
}

/// A host metadata value (`with <key> <value>` on a marker, `host <key> <value>` at top level),
/// stored as written. The core never interprets it.
#[derive(Clone, Debug, PartialEq)]
pub enum MetaValue {
    /// An identifier (`rate`, `max_hits_per_second`). May contain dots.
    Word(String),
    /// A finite number, optionally negative (`4`, `0.10`, `-1`).
    Number(f64),
    /// `[item, ...]`, possibly empty. Its items are words and numbers, never lists.
    List(Vec<MetaValue>),
}

impl MetaValue {
    /// The value's items: a list's elements, or the value itself for a word or a number (one
    /// item). This is how the C ABI indexes a value (`tw_config_slot_meta_item`).
    pub fn items(&self) -> &[MetaValue] {
        match self {
            MetaValue::List(items) => items,
            scalar => std::slice::from_ref(scalar),
        }
    }
}

/// The text form of a value: a word as written, a number in its shortest round-trip decimal form
/// (`4`, `0.1`, `-2.5`: `0.10` reads back as `0.1`), a list as its items joined by `,` with no
/// space (`kills,damage_dealt`, empty for `[]`). Words and numbers never contain a comma, so the
/// joined form splits back unambiguously.
impl core::fmt::Display for MetaValue {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            MetaValue::Word(w) => f.write_str(w),
            MetaValue::Number(n) => write!(f, "{n}"),
            MetaValue::List(items) => {
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(",")?;
                    }
                    write!(f, "{item}")?;
                }
                Ok(())
            }
        }
    }
}

/// Host metadata: `(key, value)` pairs in declaration order, keys unique.
pub type Meta = Vec<(String, MetaValue)>;

/// The value of `key` in `meta`, if declared.
fn meta_get<'a>(meta: &'a Meta, key: &str) -> Option<&'a MetaValue> {
    meta.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// How a numeric marker is maintained. The core's native domains ignore these (they maintain
/// their own indicators); a configured engine (the C ABI) applies them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Numeric {
    /// `smoothed by <alpha>`: an exponential moving average with this factor per TICK, in
    /// `(0, 1]`. `None` (with no `half_life`) is a raw marker, used as pushed.
    pub alpha: Option<f64>,
    /// `smoothed with half-life <length>`: an exponential moving average on the host's AXIS
    /// (seconds, or units under `timebase units`), finite and `> 0`. The weight of a value halves
    /// every `half_life` whatever the push cadence. At most one of `alpha` and `half_life` is set.
    pub half_life: Option<AxisLength>,
    /// `weight <w>`: the marker's share of the base score. `0.0` (the default) feeds rules only.
    pub weight: f64,
    /// `drift <delta> <lambda>`: the drift detector watches this marker. At most one slot of a
    /// domain carries it, since the core has a single `drift rising` channel.
    pub drift: Option<Drift>,
}

/// The type of a marker.
#[derive(Clone, Debug, PartialEq)]
pub enum MarkerType {
    /// A magnitude, tested with `high` / `above N`, optionally smoothed, weighted, drift-tracked.
    Numeric(Numeric),
    /// `is one of [v1, v2, ...]`: an ordered, non-empty value set without duplicates. The value at
    /// index `i` travels in the snapshot as the code `i as f64`.
    Categorical(Vec<String>),
}

/// One `marker` declaration, at subject level or inside a kind.
#[derive(Clone, Debug, PartialEq)]
pub struct MarkerDecl {
    pub name: String,
    pub ty: MarkerType,
    /// `= <formula>`: the marker is COMPUTED from markers declared above it, with the operands as
    /// written (a subject marker, an `entity.marker` slot, or, inside a kind, a marker of the
    /// kind). `None` for a marker the host pushes. A computed marker is numeric, and may still be
    /// smoothed, weighted and drift-tracked like any other.
    pub formula: Option<Formula<String>>,
    /// `with <key> <value>, ...`: host metadata, in declaration order, stored verbatim and never
    /// interpreted. Empty when the marker has no `with` clause.
    pub meta: Meta,
    /// The source line of the `marker` keyword.
    pub line: usize,
}

impl MarkerDecl {
    /// The host metadata value of `key`, if the marker declares it.
    pub fn meta(&self, key: &str) -> Option<&MetaValue> {
        meta_get(&self.meta, key)
    }

    /// The declared value set if the marker is categorical, `None` if it is numeric.
    pub fn values(&self) -> Option<&[String]> {
        match &self.ty {
            MarkerType::Categorical(v) => Some(v),
            MarkerType::Numeric(_) => None,
        }
    }
}

/// One `kind <name>:` block: a template of markers that entities instantiate.
#[derive(Clone, Debug, PartialEq)]
pub struct KindDecl {
    pub name: String,
    /// The kind's markers, in declaration order (the order of an entity's slots).
    pub markers: Vec<MarkerDecl>,
    pub line: usize,
}

/// One `entity <name> is <kind> [with ...]` declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityDecl {
    pub name: String,
    /// Index into [`DomainSpec::kinds`].
    pub kind: usize,
    /// `with <attribute> <value>, ...`, in declaration order. Labels used to select entities,
    /// not values that change. Attribute names are unique per entity.
    pub attributes: Vec<(String, String)>,
    /// The index of this entity's first slot: its kind's marker `m` is slot `first_slot + m`.
    pub first_slot: usize,
    pub line: usize,
}

impl EntityDecl {
    /// The value of attribute `name`, if the entity declares it.
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(a, _)| a == name)
            .map(|(_, v)| v.as_str())
    }
}

/// One slot of the flattened table: a value the host pushes each tick. A computed marker is not
/// a slot ([`ComputedSlot`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    /// `<entity>.<marker>` for an entity's marker, `<marker>` for a subject marker.
    pub name: String,
    /// The owning entity (index into [`DomainSpec::entities`]), `None` for a subject marker.
    pub entity: Option<usize>,
    /// The marker: an index into the entity's kind's [`KindDecl::markers`], or into
    /// [`DomainSpec::markers`] for a subject marker.
    pub marker: usize,
}

/// A computed marker, resolved: the index it takes is `pushed_count + its position here`, after
/// every pushed slot, and its formula's operands are marker indices smaller than its own (they are
/// declared above it), so evaluating in index order evaluates every operand first.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedSlot {
    /// `<entity>.<marker>` for an entity's computed marker, `<marker>` for a subject one.
    pub name: String,
    /// The owning entity (index into [`DomainSpec::entities`]), `None` for a subject marker.
    pub entity: Option<usize>,
    /// The marker: an index into the entity's kind's [`KindDecl::markers`], or into
    /// [`DomainSpec::markers`] for a subject marker.
    pub marker: usize,
    pub formula: Formula<usize>,
}

/// A parsed and validated `.domain` declaration.
///
/// The slot table is the contract with the host: slot `i` is the `i`-th value it pushes, in this
/// order. Subject markers and entities contribute in FILE ORDER (a kind contributes nothing by
/// itself); an entity contributes one slot per PUSHED marker of its kind, in the kind's marker
/// order. So the pushed slots of one entity are contiguous. Computed markers follow, in file
/// order, with the indices after the last slot ([`DomainSpec::computed`]).
#[derive(Clone, Debug, PartialEq)]
pub struct DomainSpec {
    /// Kinds, in file order.
    pub kinds: Vec<KindDecl>,
    /// Entities, in file order.
    pub entities: Vec<EntityDecl>,
    /// Subject-level markers (bare top-level `marker` lines), in file order.
    pub markers: Vec<MarkerDecl>,
    /// `window <ticks>`: how many ticks of history the windowed and temporal operators can see,
    /// an integer in `1 ..= u32::MAX`. `None` when the text does not say, and the engine keeps its
    /// default.
    pub window: Option<usize>,
    /// `window <length>` (`window 96 seconds`, `window 40 units`): how much of the host's axis the
    /// windowed and temporal operators can see, finite and `> 0`. At most one of `window` and
    /// `window_span` is set.
    pub window_span: Option<AxisLength>,
    /// `score smoothed by <alpha>`: the smoothing of the fused score itself (how fast the verdict
    /// may move), in `(0, 1]` per tick. `None` when the text does not say, and the engine keeps its
    /// default.
    pub score_alpha: Option<f64>,
    /// `score smoothed with half-life <length>`: the same smoothing on the host's axis, finite and
    /// `> 0`. At most one of `score_alpha` and `score_half_life` is set.
    pub score_half_life: Option<AxisLength>,
    /// `bands <watch> <actionable> <strong>`: the domain's own level cuts on the 0..=100 score,
    /// strictly increasing in `(0, 100]`. `None` when the text does not say, and the engine
    /// keeps the core's cuts (20 / 45 / 70).
    pub bands: Option<[f64; 3]>,
    /// `hysteresis <points>` after the bands: a reached level is left only once the score
    /// falls this many points under its cut, in `[0, watch cut)`. Only with `bands`.
    pub band_hysteresis: Option<f64>,
    /// `host <key> <value>` lines: domain-level host metadata, in file order, keys unique. Stored
    /// verbatim, never interpreted.
    pub host: Meta,
    slots: Vec<Slot>,
    computed: Vec<ComputedSlot>,
    by_name: HashMap<String, usize>,
}

impl DomainSpec {
    /// Parses and validates a `.domain` text. Same as [`parse_domain`].
    pub fn parse(src: &str) -> Result<Self, DomainError> {
        parse_domain(src)
    }

    /// The flattened slot table, in host push order: the PUSHED markers only. Its length is the
    /// value array a host pushes each tick ([`DomainSpec::pushed_count`]).
    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    /// The computed markers, in file order; the one at position `k` has the index
    /// `pushed_count + k`.
    pub fn computed(&self) -> &[ComputedSlot] {
        &self.computed
    }

    /// How many values a host pushes each tick: the pushed slots, `slots().len()`.
    pub fn pushed_count(&self) -> usize {
        self.slots.len()
    }

    /// How many markers the pack and the engine see: the pushed slots then the computed markers.
    pub fn index_count(&self) -> usize {
        self.slots.len() + self.computed.len()
    }

    /// The index of marker `name` (`d1.state`, `kill-rate`, or a computed marker's name): a slot
    /// index below [`DomainSpec::pushed_count`], a computed marker's at or above it.
    pub fn slot_index(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    /// The name of marker `idx`, pushed or computed.
    pub fn marker_name(&self, idx: usize) -> Option<&str> {
        match idx.checked_sub(self.slots.len()) {
            None => self.slots.get(idx).map(|s| s.name.as_str()),
            Some(k) => self.computed.get(k).map(|c| c.name.as_str()),
        }
    }

    /// The marker declaration behind index `idx`, pushed or computed.
    pub fn slot_marker(&self, idx: usize) -> Option<&MarkerDecl> {
        let (entity, marker) = match idx.checked_sub(self.slots.len()) {
            None => {
                let slot = self.slots.get(idx)?;
                (slot.entity, slot.marker)
            }
            Some(k) => {
                let c = self.computed.get(k)?;
                (c.entity, c.marker)
            }
        };
        Some(match entity {
            Some(e) => &self.kinds[self.entities[e].kind].markers[marker],
            None => &self.markers[marker],
        })
    }

    /// The resolved formula of marker `idx`, `None` for a pushed slot.
    pub fn formula(&self, idx: usize) -> Option<&Formula<usize>> {
        self.computed
            .get(idx.checked_sub(self.slots.len())?)
            .map(|c| &c.formula)
    }

    /// The formula of marker `idx` as an author would write it, operands named (`sum of pings
    /// over 20 seconds`, `d1.damage * d1.speed`), `None` for a pushed slot.
    pub fn formula_text(&self, idx: usize) -> Option<String> {
        let f = self.formula(idx)?;
        Some(render_formula(f, &|i: &usize| {
            self.marker_name(*i).unwrap_or("?").to_string()
        }))
    }

    /// The host metadata value of `key` on slot `idx`: its marker's `with` clause. Every entity
    /// slot of a kind marker exposes that kind marker's metadata.
    pub fn slot_meta(&self, idx: usize, key: &str) -> Option<&MetaValue> {
        self.slot_marker(idx)?.meta(key)
    }

    /// The domain-level host metadata value of `key` (`host <key> <value>`).
    pub fn host_meta(&self, key: &str) -> Option<&MetaValue> {
        meta_get(&self.host, key)
    }

    /// The code of `value` in categorical slot `idx` (its index in the value set), `None` if the
    /// slot is numeric or the value is not declared. Hosts push this, as an `f64`.
    pub fn value_code(&self, idx: usize, value: &str) -> Option<usize> {
        self.slot_marker(idx)?
            .values()?
            .iter()
            .position(|v| v == value)
    }

    /// The kind called `name`, as an index into [`DomainSpec::kinds`].
    pub fn kind_index(&self, name: &str) -> Option<usize> {
        self.kinds.iter().position(|k| k.name == name)
    }

    /// The entity called `name`, as an index into [`DomainSpec::entities`].
    pub fn entity_index(&self, name: &str) -> Option<usize> {
        self.entities.iter().position(|e| e.name == name)
    }
}

/// The spec is a registry: a marker name is a slot name, a categorical slot reports its value set,
/// and the spec exposes itself as the domain selectors expand against. Unpushed slots read `0.0`,
/// the first value's code, so a host pushes every slot.
impl IndicatorRegistry for DomainSpec {
    fn marker_index(&self, name: &str) -> Option<usize> {
        self.slot_index(name)
    }

    fn marker_count(&self) -> usize {
        self.index_count()
    }

    fn marker_values(&self, idx: usize) -> Option<Vec<&str>> {
        self.slot_marker(idx)?
            .values()
            .map(|v| v.iter().map(String::as_str).collect())
    }

    /// The spec itself: its kinds and entities are what selectors (`drone(any) state`) expand
    /// against.
    fn domain(&self) -> Option<&DomainSpec> {
        Some(self)
    }
}

/// Parses and validates a `.domain` text into a [`DomainSpec`].
pub fn parse_domain(src: &str) -> Result<DomainSpec, DomainError> {
    let toks = lex(src).map_err(|e| DomainError {
        msg: e.msg,
        line: e.line,
    })?;
    let mut p = Parser {
        toks,
        pos: 0,
        settings: Settings::default(),
        formula_depth: 0,
        formula_ops: 0,
    };
    let decls = p.declarations()?;
    build(decls, p.settings)
}

/// The domain-level settings, each declared at most once, with the line that declared it.
#[derive(Default)]
struct Settings {
    window: Option<(Window, usize)>,
    score_alpha: Option<(Smoothing, usize)>,
    /// `bands`: the three cuts, the hysteresis if given, the line.
    bands: Option<([f64; 3], Option<f64>, usize)>,
    /// `host` lines: key, value, line.
    host: Vec<(String, MetaValue, usize)>,
}

/// A `window` setting: a count of ticks, or a length of the axis.
#[derive(Clone, Copy)]
enum Window {
    Ticks(usize),
    Span(AxisLength),
}

/// A smoothing clause: a factor per tick (`smoothed by`), or a half-life on the axis (`smoothed
/// with half-life`).
#[derive(Clone, Copy)]
enum Smoothing {
    Alpha(f64),
    HalfLife(AxisLength),
}

/// `n` of the unit `word` as an [`AxisLength`]: a time unit in seconds, or `units` as they are.
/// Singular and plural, as in the rules (`for at least 1 second`, `within 20 seconds`, `3 units`).
fn axis_length(n: f64, word: &str) -> Option<AxisLength> {
    let seconds = |per: f64| Some(AxisLength::Seconds(n * per));
    // Divided, not multiplied by 0.001, which is not exact and adds its own error.
    let milliseconds = Some(AxisLength::Seconds(n / 1000.0));
    match word {
        "millisecond" | "milliseconds" => milliseconds,
        "second" | "seconds" => seconds(1.0),
        "minute" | "minutes" => seconds(60.0),
        "hour" | "hours" => seconds(3600.0),
        "unit" | "units" => Some(AxisLength::Units(n)),
        _ => None,
    }
}

/// A top-level declaration, kept in file order for the slot table.
enum Decl {
    Kind(KindDecl),
    Entity {
        name: String,
        kind: String,
        attributes: Vec<(String, String)>,
        line: usize,
    },
    Marker(MarkerDecl),
}

/// The most operations one formula may hold: each `+`, `-`, `*`, `/`, `>`, `min` and `max`.
///
/// A `.domain` is untrusted text, like a pack ([`MAX_NESTING`]), and a formula is parsed, resolved,
/// evaluated on every tick, rendered and dropped by recursion along its tree. A chain (`a + b + c`)
/// makes a tree as deep as it is long, so bounding the parentheses alone would not do: past the end
/// of the stack the process aborts, which no `catch_unwind` at the C boundary can stop.
pub const MAX_FORMULA_OPS: usize = 256;

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    settings: Settings,
    /// Open `(` of the formula being read, and its operations so far.
    formula_depth: usize,
    formula_ops: usize,
}

impl Parser {
    fn tok(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn peek(&self) -> Option<&Tok> {
        self.tok().map(|t| &t.tok)
    }

    fn peek_word(&self) -> Option<&str> {
        match self.peek() {
            Some(Tok::Word(w)) => Some(w),
            _ => None,
        }
    }

    fn word_at(&self, k: usize) -> Option<&str> {
        match self.toks.get(self.pos + k).map(|t| &t.tok) {
            Some(Tok::Word(w)) => Some(w),
            _ => None,
        }
    }

    fn line(&self) -> usize {
        self.tok()
            .or_else(|| self.toks.last())
            .map(|t| t.line)
            .unwrap_or(0)
    }

    fn err<T>(&self, msg: impl Into<String>) -> Result<T, DomainError> {
        err_at(self.line(), msg)
    }

    fn describe(&self) -> String {
        match self.peek() {
            Some(Tok::Word(w)) => format!("'{w}'"),
            Some(Tok::Num(n)) => format!("number {n}"),
            Some(Tok::Str(s)) => format!("string \"{s}\""),
            Some(t) => format!("{t:?}"),
            None => "end of input".into(),
        }
    }

    fn eat_word(&mut self, w: &str) -> bool {
        if self.peek_word() == Some(w) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == Some(t) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_word(&mut self, w: &str) -> Result<(), DomainError> {
        if self.eat_word(w) {
            Ok(())
        } else {
            self.err(format!("expected '{w}', found {}", self.describe()))
        }
    }

    fn expect(&mut self, t: Tok, label: &str) -> Result<(), DomainError> {
        if self.eat(&t) {
            Ok(())
        } else {
            self.err(format!("expected '{label}', found {}", self.describe()))
        }
    }

    /// A name: an identifier without a `.` (the dot joins an entity and a marker in a slot name).
    fn name(&mut self, what: &str) -> Result<String, DomainError> {
        let line = self.line();
        let Some(Tok::Word(w)) = self.peek().cloned() else {
            return self.err(format!("expected {what}, found {}", self.describe()));
        };
        self.pos += 1;
        if w.contains('.') {
            return err_at(
                line,
                format!(
                    "{what} '{w}' cannot contain '.': the dot separates an entity from its marker in a slot name"
                ),
            );
        }
        Ok(w)
    }

    /// A name that is also refused when it is a selector keyword ([`RESERVED_NAMES`]).
    fn unreserved_name(&mut self, what: &str) -> Result<String, DomainError> {
        let line = self.line();
        let w = self.name(what)?;
        if RESERVED_NAMES.contains(&w.as_str()) {
            return err_at(
                line,
                format!(
                    "{what} '{w}' is a keyword of the rules language ({}): choose another name",
                    RESERVED_NAMES.join(", ")
                ),
            );
        }
        Ok(w)
    }

    fn number(&mut self, what: &str) -> Result<f64, DomainError> {
        let line = self.line();
        match self.peek() {
            Some(Tok::Num(n)) => {
                let n = *n;
                self.pos += 1;
                if !n.is_finite() {
                    return err_at(line, format!("{what} must be a finite number"));
                }
                Ok(n)
            }
            _ => self.err(format!(
                "expected {what} (a number), found {}",
                self.describe()
            )),
        }
    }

    fn declarations(&mut self) -> Result<Vec<Decl>, DomainError> {
        let mut out = Vec::new();
        while self.peek().is_some() {
            match self.peek_word() {
                Some("kind") => out.push(Decl::Kind(self.kind()?)),
                Some("entity") => out.push(self.entity()?),
                Some("marker") => out.push(Decl::Marker(self.marker()?)),
                Some("window") => self.window()?,
                Some("score") => self.score()?,
                Some("bands") => self.bands()?,
                Some("host") => self.host()?,
                _ => {
                    return self.err(format!(
                        "expected a declaration (kind / entity / marker / window / score / bands / \
                         host), found {}",
                        self.describe()
                    ));
                }
            }
        }
        Ok(out)
    }

    /// `window <ticks>`: an integer of ticks, at least 1, at most `u32::MAX` (what the C setter
    /// `tw_config_set_window` takes). Or `window <duration>` (`window 96 seconds`): a span of the
    /// time axis, whatever the push cadence. Declared at most once.
    fn window(&mut self) -> Result<(), DomainError> {
        let line = self.line();
        self.expect_word("window")?;
        if let Some((_, at)) = self.settings.window {
            return err_at(
                line,
                format!("'window' is declared twice (first at line {at})"),
            );
        }
        let n = self.number("a window length in ticks")?;
        if let Some(length) = self.peek_word().and_then(|w| axis_length(n, w)) {
            self.pos += 1;
            if n <= 0.0 {
                return err_at(line, format!("window {n} is not a duration above 0"));
            }
            self.settings.window = Some((Window::Span(length), line));
            return Ok(());
        }
        if n.fract() != 0.0 || n < 1.0 || n > f64::from(u32::MAX) {
            return err_at(
                line,
                format!(
                    "window {n} is not a whole number of ticks between 1 and {}",
                    u32::MAX
                ),
            );
        }
        self.settings.window = Some((Window::Ticks(n as usize), line));
        Ok(())
    }

    /// `score smoothed by <alpha>`: the smoothing of the fused score, in `(0, 1]` (what the C
    /// setter `tw_config_set_score_alpha` accepts). Or `score smoothed with half-life <duration>`,
    /// on the time axis. Declared at most once.
    fn score(&mut self) -> Result<(), DomainError> {
        let line = self.line();
        self.expect_word("score")?;
        self.expect_word("smoothed")?;
        if let Some((_, at)) = self.settings.score_alpha {
            return err_at(
                line,
                format!("'score smoothed' is declared twice (first at line {at})"),
            );
        }
        let smoothing = self.smoothing("score ")?;
        self.settings.score_alpha = Some((smoothing, line));
        Ok(())
    }

    /// `bands <watch> <actionable> <strong> [hysteresis <points>]`: the domain's own level cuts,
    /// in place of the core's 20 / 45 / 70, and how far under its cut a reached level is left.
    /// Cuts strictly increasing in `(0, 100]`; hysteresis in `[0, watch cut)`. Declared at most
    /// once.
    fn bands(&mut self) -> Result<(), DomainError> {
        let line = self.line();
        self.expect_word("bands")?;
        if let Some((_, _, at)) = self.settings.bands {
            return err_at(
                line,
                format!("'bands' is declared twice (first at line {at})"),
            );
        }
        let cuts = [
            self.number("the watch cut")?,
            self.number("the actionable cut")?,
            self.number("the strong cut")?,
        ];
        if !(0.0 < cuts[0] && cuts[0] < cuts[1] && cuts[1] < cuts[2] && cuts[2] <= 100.0) {
            return err_at(
                line,
                format!(
                    "bands {} {} {} must be increasing, above 0 and at most 100",
                    cuts[0], cuts[1], cuts[2]
                ),
            );
        }
        let hysteresis = if self.eat_word("hysteresis") {
            let h = self.number("a hysteresis in points")?;
            if !(0.0..cuts[0]).contains(&h) {
                return err_at(
                    line,
                    format!(
                        "hysteresis {h} must be at least 0 and under the watch cut {}",
                        cuts[0]
                    ),
                );
            }
            Some(h)
        } else {
            None
        };
        self.settings.bands = Some((cuts, hysteresis, line));
        Ok(())
    }

    /// What follows `smoothed`: `by <alpha>`, an alpha in `(0, 1]` per tick, or `with half-life
    /// <duration>`, a half-life above 0 on the time axis. `what` prefixes the errors (`score `,
    /// `marker 'm': `).
    fn smoothing(&mut self, what: &str) -> Result<Smoothing, DomainError> {
        let line = self.line();
        if self.eat_word("by") {
            let a = self.number("a smoothing factor")?;
            if !(a > 0.0 && a <= 1.0) {
                return err_at(
                    line,
                    format!(
                        "{what}smoothing factor {a} is outside (0, 1] (0 freezes the average, \
                         above 1 it overshoots)"
                    ),
                );
            }
            return Ok(Smoothing::Alpha(a));
        }
        if self.eat_word("with") {
            self.expect_word("half-life")?;
            let n = self.number("a half-life")?;
            let Some(length) = self.peek_word().and_then(|w| axis_length(n, w)) else {
                return self.err(format!(
                    "expected a time unit after the half-life (milliseconds / seconds / minutes / \
                     hours, or units), found {}",
                    self.describe()
                ));
            };
            self.pos += 1;
            if n <= 0.0 {
                return err_at(line, format!("{what}half-life {n} is not above 0"));
            }
            return Ok(Smoothing::HalfLife(length));
        }
        self.err(format!(
            "expected 'by <factor>' or 'with half-life <duration>' after 'smoothed', found {}",
            self.describe()
        ))
    }

    /// `host <key> <value>`: one domain-level host metadata entry. Keys are unique across the
    /// file.
    fn host(&mut self) -> Result<(), DomainError> {
        let line = self.line();
        self.expect_word("host")?;
        let key = self.name("a host metadata key")?;
        if let Some((_, _, at)) = self.settings.host.iter().find(|(k, _, _)| *k == key) {
            return err_at(
                line,
                format!("host key '{key}' is declared twice (first at line {at})"),
            );
        }
        let value = self.meta_value()?;
        self.settings.host.push((key, value, line));
        Ok(())
    }

    /// A metadata value: a word, a number (optionally negative) or a list of them.
    fn meta_value(&mut self) -> Result<MetaValue, DomainError> {
        if !self.eat(&Tok::LBracket) {
            return self.meta_scalar();
        }
        let mut items = Vec::new();
        if !self.eat(&Tok::RBracket) {
            loop {
                items.push(self.meta_scalar()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            self.expect(Tok::RBracket, "]")?;
        }
        Ok(MetaValue::List(items))
    }

    /// A word or a number: a metadata value, or one item of a list.
    fn meta_scalar(&mut self) -> Result<MetaValue, DomainError> {
        let negative = self.eat(&Tok::Minus);
        match self.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.pos += 1;
                Ok(MetaValue::Number(if negative { -n } else { n }))
            }
            Some(Tok::Word(w)) if !negative => {
                self.pos += 1;
                Ok(MetaValue::Word(w))
            }
            _ if negative => self.err(format!(
                "expected a number after '-', found {}",
                self.describe()
            )),
            _ => self.err(format!(
                "expected a metadata value (a word, a number or a [list]), found {}",
                self.describe()
            )),
        }
    }

    /// The entries of a marker's `with` clause, after `with`: `<key> <value>` separated by
    /// commas. `start` is the line and column of the `marker` keyword: an entry on a later line
    /// must sit to the right of it, so a trailing comma cannot swallow the next declaration.
    fn meta_entries(&mut self, marker: &str, start: (usize, usize)) -> Result<Meta, DomainError> {
        let mut meta: Meta = Vec::new();
        loop {
            let at = self.line();
            if let Some(t) = self.tok()
                && t.line > start.0
                && t.col <= start.1
            {
                return err_at(
                    at,
                    format!(
                        "metadata of marker '{marker}' continues at or left of its 'marker' \
                         keyword: indent the continuation, or remove the trailing ','"
                    ),
                );
            }
            let key = self.name("a metadata key")?;
            if meta.iter().any(|(k, _)| *k == key) {
                return err_at(
                    at,
                    format!("marker '{marker}' declares metadata key '{key}' twice"),
                );
            }
            let value = self.meta_value()?;
            meta.push((key, value));
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        Ok(meta)
    }

    /// `kind <name>:` then its markers: the `marker` keywords indented deeper than `kind`.
    fn kind(&mut self) -> Result<KindDecl, DomainError> {
        let (line, col) = self.tok().map(|t| (t.line, t.col)).unwrap_or((0, 0));
        self.expect_word("kind")?;
        let name = self.unreserved_name("a kind name")?;
        self.expect(Tok::Colon, ":")?;
        let mut markers = Vec::new();
        while let Some(t) = self.tok() {
            if t.col <= col || t.tok != Tok::Word("marker".into()) {
                break;
            }
            markers.push(self.marker()?);
        }
        if markers.is_empty() {
            return err_at(
                line,
                format!("kind '{name}' declares no marker: indent its 'marker' lines under 'kind'"),
            );
        }
        Ok(KindDecl {
            name,
            markers,
            line,
        })
    }

    /// `entity <name> is <kind> [with <attribute> <value> {, <attribute> <value>}]`.
    fn entity(&mut self) -> Result<Decl, DomainError> {
        let line = self.line();
        self.expect_word("entity")?;
        let name = self.unreserved_name("an entity name")?;
        self.expect_word("is")?;
        let kind = self.name("a kind name")?;
        let mut attributes: Vec<(String, String)> = Vec::new();
        if self.eat_word("with") {
            loop {
                let at = self.line();
                let attr = self.unreserved_name("an attribute name")?;
                let value = self.name("an attribute value")?;
                if attributes.iter().any(|(a, _)| *a == attr) {
                    return err_at(
                        at,
                        format!("entity '{name}' declares attribute '{attr}' twice"),
                    );
                }
                attributes.push((attr, value));
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
        }
        Ok(Decl::Entity {
            name,
            kind,
            attributes,
            line,
        })
    }

    /// `marker <name>` then its clauses, in any order, optionally separated by commas:
    /// `is one of [...]`, `smoothed by <alpha>`, `weight <w>`, `drift <delta> <lambda> [restart |
    /// no restart]`, and last `with <key> <value>, ...` (host metadata).
    fn marker(&mut self) -> Result<MarkerDecl, DomainError> {
        let line = self.line();
        let col = self.tok().map_or(0, |t| t.col);
        self.expect_word("marker")?;
        let name = self.unreserved_name("a marker name")?;
        // `= <formula>`: a computed marker. A comma may then open the first clause.
        let formula = if self.eat(&Tok::Eq) {
            Some(self.formula(&name)?)
        } else {
            None
        };
        let mut values: Option<Vec<String>> = None;
        let mut alpha = None;
        let mut weight = None;
        let mut drift = None;
        let mut meta: Meta = Vec::new();
        // The first maintenance clause (and its line), to refuse it on a categorical marker.
        let mut maintenance: Option<(&str, usize)> = None;
        let mut first = formula.is_none();
        loop {
            let comma = !first && self.eat(&Tok::Comma);
            let at = self.line();
            let clause = match self.peek_word() {
                Some(w @ ("is" | "smoothed" | "weight" | "drift" | "with")) => w.to_string(),
                _ if comma => {
                    return self.err(format!(
                        "expected a marker clause (smoothed by / weight / drift / with) after \
                         ',', found {}",
                        self.describe()
                    ));
                }
                _ => break,
            };
            first = false;
            let twice = || format!("marker '{name}' declares '{clause}' twice");
            match clause.as_str() {
                "is" => {
                    self.pos += 1;
                    self.expect_word("one")?;
                    self.expect_word("of")?;
                    if values.is_some() {
                        return err_at(at, format!("marker '{name}' declares its values twice"));
                    }
                    if formula.is_some() {
                        return err_at(
                            at,
                            format!(
                                "computed marker '{name}' cannot be categorical: a formula is a \
                                 magnitude, not a code"
                            ),
                        );
                    }
                    values = Some(self.value_set(&name)?);
                }
                "smoothed" => {
                    self.pos += 1;
                    if alpha.is_some() {
                        return err_at(at, twice());
                    }
                    alpha = Some(self.smoothing(&format!("marker '{name}': "))?);
                    maintenance.get_or_insert(("smoothed", at));
                }
                "with" => {
                    self.pos += 1;
                    meta = self.meta_entries(&name, (line, col))?;
                    // `with` closes the marker: its keys are free words, so a clause after it
                    // would only be mistaken for one more key.
                    if let Some(w @ ("is" | "smoothed" | "weight" | "drift" | "with")) =
                        self.peek_word()
                    {
                        return self.err(format!(
                            "marker '{name}': 'with' must be its last clause, found '{w}' after it"
                        ));
                    }
                    break;
                }
                "weight" => {
                    self.pos += 1;
                    if weight.is_some() {
                        return err_at(at, twice());
                    }
                    weight = Some(self.number("a weight")?);
                    maintenance.get_or_insert(("weight", at));
                }
                _ => {
                    self.pos += 1;
                    if drift.is_some() {
                        return err_at(at, twice());
                    }
                    let delta = self.number("a drift slack (delta)")?;
                    let lambda = self.number("a drift threshold (lambda)")?;
                    if lambda <= 0.0 {
                        return err_at(
                            at,
                            format!(
                                "marker '{name}': drift threshold (lambda) must be above 0, \
                                 found {lambda}"
                            ),
                        );
                    }
                    let restart = if self.eat_word("restart") {
                        Some(true)
                    } else if self.eat_word("no") {
                        self.expect_word("restart")?;
                        Some(false)
                    } else {
                        None
                    };
                    drift = Some(Drift {
                        delta,
                        lambda,
                        restart,
                    });
                    maintenance.get_or_insert(("drift", at));
                }
            }
        }
        let ty = match values {
            Some(values) => {
                if let Some((clause, at)) = maintenance {
                    return err_at(
                        at,
                        format!(
                            "categorical marker '{name}' cannot take '{clause}': smoothing, \
                             weights and drift apply to numeric markers only"
                        ),
                    );
                }
                MarkerType::Categorical(values)
            }
            None => MarkerType::Numeric(Numeric {
                alpha: match alpha {
                    Some(Smoothing::Alpha(a)) => Some(a),
                    _ => None,
                },
                half_life: match alpha {
                    Some(Smoothing::HalfLife(h)) => Some(h),
                    _ => None,
                },
                weight: weight.unwrap_or(0.0),
                drift,
            }),
        };
        Ok(MarkerDecl {
            name,
            ty,
            formula,
            meta,
            line,
        })
    }

    /// What follows `marker <name> =`: `sum of <operand> over <duration>`, or an expression.
    fn formula(&mut self, marker: &str) -> Result<Formula<String>, DomainError> {
        if self.peek_word() == Some("sum") && self.word_at(1) == Some("of") {
            let line = self.line();
            self.pos += 2;
            let operand = self.operand(marker)?;
            self.expect_word("over")?;
            let n = self.number("a duration")?;
            let Some(over) = self.peek_word().and_then(|w| axis_length(n, w)) else {
                return self.err(format!(
                    "marker '{marker}': expected a time unit after the duration (milliseconds / \
                     seconds / minutes / hours, or units), found {}",
                    self.describe()
                ));
            };
            self.pos += 1;
            if n <= 0.0 {
                return err_at(
                    line,
                    format!("marker '{marker}': `sum ... over {n}` is not a duration above 0"),
                );
            }
            return Ok(Formula::Sum { operand, over });
        }
        self.formula_depth = 0;
        self.formula_ops = 0;
        Ok(Formula::Expr(self.comparison(marker)?))
    }

    /// Counts one operation of the formula, refusing past [`MAX_FORMULA_OPS`].
    fn formula_op(&mut self, marker: &str) -> Result<(), DomainError> {
        self.formula_ops += 1;
        if self.formula_ops > MAX_FORMULA_OPS {
            return self.err(format!(
                "marker '{marker}': its formula is too long (more than {MAX_FORMULA_OPS} \
                 operations)"
            ));
        }
        Ok(())
    }

    /// The expression after a `(`, one nesting level down, refusing past [`MAX_NESTING`].
    fn nested_comparison(&mut self, marker: &str) -> Result<Expr<String>, DomainError> {
        if self.formula_depth >= MAX_NESTING {
            return self.err(format!(
                "marker '{marker}': its formula is nested too deeply (more than {MAX_NESTING} \
                 levels)"
            ));
        }
        self.formula_depth += 1;
        let e = self.comparison(marker)?;
        self.formula_depth -= 1;
        Ok(e)
    }

    /// `expr [ > expr ]`: at most one comparison, the loosest operator.
    fn comparison(&mut self, marker: &str) -> Result<Expr<String>, DomainError> {
        let left = self.sum_expr(marker)?;
        if !self.eat(&Tok::Gt) {
            return Ok(left);
        }
        self.formula_op(marker)?;
        let right = self.sum_expr(marker)?;
        if self.peek() == Some(&Tok::Gt) {
            return self.err(format!(
                "marker '{marker}': a formula takes one comparison (`a > b`), found a second '>'"
            ));
        }
        Ok(Expr::Gt(Box::new(left), Box::new(right)))
    }

    /// `term { (+ | -) term }`, left-associative.
    fn sum_expr(&mut self, marker: &str) -> Result<Expr<String>, DomainError> {
        let mut e = self.term(marker)?;
        loop {
            if self.eat(&Tok::Plus) {
                self.formula_op(marker)?;
                e = Expr::Add(Box::new(e), Box::new(self.term(marker)?));
            } else if self.eat(&Tok::Minus) {
                self.formula_op(marker)?;
                e = Expr::Sub(Box::new(e), Box::new(self.term(marker)?));
            } else {
                return Ok(e);
            }
        }
    }

    /// `factor { (* | /) factor }`, left-associative.
    fn term(&mut self, marker: &str) -> Result<Expr<String>, DomainError> {
        let mut e = self.factor(marker)?;
        loop {
            if self.eat(&Tok::Star) {
                self.formula_op(marker)?;
                e = Expr::Mul(Box::new(e), Box::new(self.factor(marker)?));
            } else if self.eat(&Tok::Slash) {
                self.formula_op(marker)?;
                e = Expr::Div(Box::new(e), Box::new(self.factor(marker)?));
            } else {
                return Ok(e);
            }
        }
    }

    /// A number, an operand, `( expr )`, or `min( a, b )` / `max( a, b )`.
    fn factor(&mut self, marker: &str) -> Result<Expr<String>, DomainError> {
        match self.peek() {
            Some(Tok::Num(n)) => {
                let n = *n;
                self.pos += 1;
                Ok(Expr::Num(n))
            }
            Some(Tok::LParen) => {
                self.pos += 1;
                let e = self.nested_comparison(marker)?;
                self.expect(Tok::RParen, ")")?;
                Ok(e)
            }
            Some(Tok::Word(w))
                if (w == "min" || w == "max")
                    && self.toks.get(self.pos + 1).map(|t| &t.tok) == Some(&Tok::LParen) =>
            {
                let is_min = w == "min";
                self.pos += 2;
                self.formula_op(marker)?;
                let a = self.nested_comparison(marker)?;
                self.expect(Tok::Comma, ",")?;
                let b = self.nested_comparison(marker)?;
                self.expect(Tok::RParen, ")")?;
                Ok(if is_min {
                    Expr::Min(Box::new(a), Box::new(b))
                } else {
                    Expr::Max(Box::new(a), Box::new(b))
                })
            }
            Some(Tok::Word(_)) => Ok(Expr::Operand(self.operand(marker)?)),
            _ => self.err(format!(
                "marker '{marker}': expected a number, a marker name, '(' or min/max in its \
                 formula, found {}",
                self.describe()
            )),
        }
    }

    /// An operand as written: a marker name, or `entity.marker`. The words that open a clause are
    /// refused here, so `marker x = smoothed by 0.3` says what is missing.
    fn operand(&mut self, marker: &str) -> Result<String, DomainError> {
        match self.peek() {
            Some(Tok::Word(w))
                if matches!(w.as_str(), "is" | "smoothed" | "weight" | "drift" | "with") =>
            {
                self.err(format!(
                    "marker '{marker}': its formula is empty or ends early before '{w}'"
                ))
            }
            Some(Tok::Word(w)) => {
                let w = w.clone();
                self.pos += 1;
                Ok(w)
            }
            _ => self.err(format!(
                "marker '{marker}': expected a marker name in its formula, found {}",
                self.describe()
            )),
        }
    }

    /// `[v1, v2, ...]`: non-empty, no duplicates.
    fn value_set(&mut self, marker: &str) -> Result<Vec<String>, DomainError> {
        let line = self.line();
        self.expect(Tok::LBracket, "[")?;
        if self.peek() == Some(&Tok::RBracket) {
            return err_at(line, format!("marker '{marker}' has an empty value set"));
        }
        let mut values: Vec<String> = Vec::new();
        loop {
            let at = self.line();
            let v = self.name("a value")?;
            if values.contains(&v) {
                return err_at(at, format!("marker '{marker}' lists value '{v}' twice"));
            }
            values.push(v);
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::RBracket, "]")?;
        Ok(values)
    }
}

fn err_at<T>(line: usize, msg: impl Into<String>) -> Result<T, DomainError> {
    Err(DomainError {
        msg: msg.into(),
        line,
    })
}

/// Validates the declarations across each other and builds the slot table.
fn build(decls: Vec<Decl>, settings: Settings) -> Result<DomainSpec, DomainError> {
    // Kinds, entities and subject markers share one namespace: a selector names a kind, an entity
    // inside it, and a rule names a subject marker, so one name meaning two of them is refused.
    let mut names: HashMap<String, (&'static str, usize)> = HashMap::new();
    let mut claim = |name: &str, what: &'static str, line: usize| -> Result<(), DomainError> {
        if let Some((other, at)) = names.get(name) {
            let msg = if *other == what {
                format!("{what} '{name}' is declared twice (first at line {at})")
            } else {
                format!("{what} '{name}' collides with the {other} declared at line {at}")
            };
            return err_at(line, msg);
        }
        names.insert(name.to_string(), (what, line));
        Ok(())
    };
    let mut kinds: Vec<KindDecl> = Vec::new();
    for d in &decls {
        match d {
            Decl::Kind(k) => {
                claim(&k.name, "kind", k.line)?;
                kinds.push(k.clone());
            }
            Decl::Entity { name, line, .. } => claim(name, "entity", *line)?,
            Decl::Marker(m) => claim(&m.name, "marker", m.line)?,
        }
    }
    // A kind's markers are scoped to the kind, but none may be named like a kind: `drone(any)
    // drone` would read as a second selector.
    for k in &kinds {
        for (i, m) in k.markers.iter().enumerate() {
            if k.markers[..i].iter().any(|o| o.name == m.name) {
                return err_at(
                    m.line,
                    format!("kind '{}' declares marker '{}' twice", k.name, m.name),
                );
            }
            if let Some(other) = kinds.iter().find(|o| o.name == m.name) {
                return err_at(
                    m.line,
                    format!(
                        "marker '{}' of kind '{}' collides with the kind declared at line {}",
                        m.name, k.name, other.line
                    ),
                );
            }
        }
    }

    // Computed markers take the indices after every pushed slot, so the pushed count comes first.
    let pushed_total: usize = decls
        .iter()
        .map(|d| match d {
            Decl::Kind(_) => 0,
            Decl::Entity { kind, .. } => kinds.iter().find(|k| k.name == *kind).map_or(0, |k| {
                k.markers.iter().filter(|m| m.formula.is_none()).count()
            }),
            Decl::Marker(m) => usize::from(m.formula.is_none()),
        })
        .sum();
    // Every marker name the file declares anywhere, to tell "declared below" from "unknown" when
    // a formula names one.
    let declared: HashSet<String> = decls
        .iter()
        .flat_map(|d| -> Vec<String> {
            match d {
                Decl::Kind(_) => Vec::new(),
                Decl::Entity { name, kind, .. } => kinds
                    .iter()
                    .find(|k| k.name == *kind)
                    .map(|k| {
                        k.markers
                            .iter()
                            .map(|m| format!("{name}.{}", m.name))
                            .collect()
                    })
                    .unwrap_or_default(),
                Decl::Marker(m) => vec![m.name.clone()],
            }
        })
        .collect();

    let mut entities = Vec::new();
    let mut markers = Vec::new();
    let mut slots: Vec<Slot> = Vec::new();
    let mut computed: Vec<ComputedSlot> = Vec::new();
    // Every marker placed so far: its index, and whether it is numeric (a formula reads numbers).
    let mut placed: HashMap<String, (usize, bool)> = HashMap::new();
    // The one slot the drift detector watches, and the line that put it there.
    let mut drift_slot: Option<(String, usize)> = None;
    let mut track_drift = |slot: &str, m: &MarkerDecl, line: usize| -> Result<(), DomainError> {
        if !matches!(&m.ty, MarkerType::Numeric(n) if n.drift.is_some()) {
            return Ok(());
        }
        if let Some((first, at)) = &drift_slot {
            return err_at(
                line,
                format!(
                    "drift is tracked on one slot per domain: '{slot}' would be a second, after \
                     '{first}' (line {at})"
                ),
            );
        }
        drift_slot = Some((slot.to_string(), line));
        Ok(())
    };
    // Resolves one operand of `marker`'s formula: `scope` turns a bare name into the name it is
    // placed under (`entity.name` inside an entity), and the operand must be placed already and
    // numeric.
    let resolve_operand = |placed: &HashMap<String, (usize, bool)>,
                           marker: &str,
                           line: usize,
                           in_entity: Option<&str>,
                           written: &str|
     -> Result<usize, DomainError> {
        let full = match in_entity {
            Some(entity) if !written.contains('.') => format!("{entity}.{written}"),
            Some(_) => {
                return err_at(
                    line,
                    format!(
                        "marker '{marker}': inside a kind, a formula reads the kind's own markers \
                         (`{written}` names another entity's)"
                    ),
                );
            }
            None => written.to_string(),
        };
        match placed.get(&full) {
            Some((idx, true)) => Ok(*idx),
            Some((_, false)) => err_at(
                line,
                format!(
                    "marker '{marker}': `{written}` is categorical, and a formula reads \
                     magnitudes only"
                ),
            ),
            None if declared.contains(&full) => err_at(
                line,
                format!(
                    "marker '{marker}': `{written}` is declared below it; a formula reads markers \
                     declared above"
                ),
            ),
            None => err_at(
                line,
                format!("marker '{marker}': unknown marker `{written}` in its formula"),
            ),
        }
    };
    for d in decls {
        match d {
            Decl::Kind(_) => {}
            Decl::Entity {
                name,
                kind,
                attributes,
                line,
            } => {
                let Some(k) = kinds.iter().position(|o| o.name == kind) else {
                    let known: Vec<&str> = kinds.iter().map(|k| k.name.as_str()).collect();
                    let hint = if known.is_empty() {
                        "no kind is declared".to_string()
                    } else {
                        format!("expected one of {}", known.join(", "))
                    };
                    return err_at(
                        line,
                        format!("entity '{name}' is of unknown kind '{kind}': {hint}"),
                    );
                };
                let first_slot = slots.len();
                for (i, m) in kinds[k].markers.iter().enumerate() {
                    let slot = format!("{name}.{}", m.name);
                    track_drift(&slot, m, line)?;
                    let numeric = matches!(m.ty, MarkerType::Numeric(_));
                    let idx = match &m.formula {
                        None => {
                            slots.push(Slot {
                                name: slot.clone(),
                                entity: Some(entities.len()),
                                marker: i,
                            });
                            slots.len() - 1
                        }
                        Some(f) => {
                            let formula = f.map(&mut |w: &String| {
                                resolve_operand(&placed, &m.name, m.line, Some(&name), w)
                            })?;
                            computed.push(ComputedSlot {
                                name: slot.clone(),
                                entity: Some(entities.len()),
                                marker: i,
                                formula,
                            });
                            pushed_total + computed.len() - 1
                        }
                    };
                    placed.insert(slot, (idx, numeric));
                }
                entities.push(EntityDecl {
                    name,
                    kind: k,
                    attributes,
                    first_slot,
                    line,
                });
            }
            Decl::Marker(m) => {
                track_drift(&m.name, &m, m.line)?;
                let numeric = matches!(m.ty, MarkerType::Numeric(_));
                let idx = match &m.formula {
                    None => {
                        slots.push(Slot {
                            name: m.name.clone(),
                            entity: None,
                            marker: markers.len(),
                        });
                        slots.len() - 1
                    }
                    Some(f) => {
                        let formula = f.map(&mut |w: &String| {
                            resolve_operand(&placed, &m.name, m.line, None, w)
                        })?;
                        computed.push(ComputedSlot {
                            name: m.name.clone(),
                            entity: None,
                            marker: markers.len(),
                            formula,
                        });
                        pushed_total + computed.len() - 1
                    }
                };
                placed.insert(m.name.clone(), (idx, numeric));
                markers.push(m);
            }
        }
    }
    debug_assert_eq!(
        slots.len(),
        pushed_total,
        "the pushed count was counted right"
    );

    // Names are unique by construction: entity names are unique, a kind's marker names are
    // unique, and a subject marker cannot contain the `.` every entity slot has.
    let by_name: HashMap<String, usize> = placed
        .into_iter()
        .map(|(name, (idx, _))| (name, idx))
        .collect();
    debug_assert_eq!(
        by_name.len(),
        slots.len() + computed.len(),
        "names are unique"
    );
    Ok(DomainSpec {
        kinds,
        entities,
        markers,
        window: match settings.window {
            Some((Window::Ticks(n), _)) => Some(n),
            _ => None,
        },
        window_span: match settings.window {
            Some((Window::Span(s), _)) => Some(s),
            _ => None,
        },
        score_alpha: match settings.score_alpha {
            Some((Smoothing::Alpha(a), _)) => Some(a),
            _ => None,
        },
        score_half_life: match settings.score_alpha {
            Some((Smoothing::HalfLife(h), _)) => Some(h),
            _ => None,
        },
        bands: settings.bands.map(|(cuts, _, _)| cuts),
        band_hysteresis: settings.bands.and_then(|(_, h, _)| h),
        host: settings.host.into_iter().map(|(k, v, _)| (k, v)).collect(),
        slots,
        computed,
        by_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IndicatorRegistry;
    use crate::{CompileDslError, EvalCtx, Snapshot, compile_str, compile_with_domain};

    /// The design note's example, verbatim.
    const SQUAD: &str = "\
# A domain declares WHAT exists in one subject.

kind drone:
  marker state is one of [searching, engaged, fleeing, destroyed]
  marker hull smoothed by 0.3

entity leader is drone with role command
entity d1 is drone
entity d2 is drone
entity d3 is drone

marker kill-rate smoothed by 0.25 weight 0.6, drift 0.02 0.3
marker under-fire smoothed by 0.4 weight 0.4
";

    fn squad() -> DomainSpec {
        parse_domain(SQUAD).unwrap()
    }

    fn slot_names(spec: &DomainSpec) -> Vec<&str> {
        spec.slots().iter().map(|s| s.name.as_str()).collect()
    }

    /// The error a domain text fails with, as (line, message).
    fn fails(src: &str) -> (usize, String) {
        let e = parse_domain(src).unwrap_err();
        (e.line, e.msg)
    }

    fn assert_fails(src: &str, line: usize, needle: &str) {
        let (l, msg) = fails(src);
        assert!(msg.contains(needle), "{msg:?} lacks {needle:?}");
        assert_eq!(l, line, "{msg}");
    }

    fn numeric(alpha: Option<f64>, weight: f64, drift: Option<(f64, f64)>) -> MarkerType {
        MarkerType::Numeric(Numeric {
            alpha,
            half_life: None,
            weight,
            drift: drift.map(|(delta, lambda)| Drift {
                delta,
                lambda,
                restart: None,
            }),
        })
    }

    #[test]
    fn parses_every_construct_of_the_example() {
        let d = squad();
        assert_eq!(d.kinds.len(), 1);
        let drone = &d.kinds[0];
        assert_eq!((drone.name.as_str(), drone.line), ("drone", 3));
        assert_eq!(drone.markers.len(), 2);
        assert_eq!(
            drone.markers[0].values().unwrap(),
            ["searching", "engaged", "fleeing", "destroyed"]
        );
        assert_eq!(drone.markers[1].ty, numeric(Some(0.3), 0.0, None));
        let names: Vec<&str> = d.entities.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["leader", "d1", "d2", "d3"]);
        assert_eq!(d.entities[0].attribute("role"), Some("command"));
        assert_eq!(d.entities[1].attribute("role"), None);
        assert!(d.entities.iter().all(|e| e.kind == 0));
        assert_eq!(d.entities[3].line, 10);
        assert_eq!(d.markers.len(), 2);
        assert_eq!(d.markers[0].ty, numeric(Some(0.25), 0.6, Some((0.02, 0.3))));
        assert_eq!(d.markers[1].ty, numeric(Some(0.4), 0.4, None));
        assert_eq!(d.markers[1].line, 13);
    }

    #[test]
    fn slots_follow_file_order_and_name_entity_dot_marker() {
        let d = squad();
        assert_eq!(
            slot_names(&d),
            [
                "leader.state",
                "leader.hull",
                "d1.state",
                "d1.hull",
                "d2.state",
                "d2.hull",
                "d3.state",
                "d3.hull",
                "kill-rate",
                "under-fire",
            ]
        );
        // An entity's slots are contiguous from first_slot, in its kind's marker order.
        assert_eq!(d.entities[2].first_slot, 4);
        assert_eq!((d.slots()[5].entity, d.slots()[5].marker), (Some(2), 1));
        assert_eq!((d.slots()[9].entity, d.slots()[9].marker), (None, 1));

        // Subject markers and entities interleave in file order; a kind contributes nothing by
        // itself, wherever it sits, and an entity may name a kind declared below it.
        let d = parse_domain(
            "marker a\nentity x is k\nmarker b\nkind k:\n marker m\n marker n\nentity y is k\n",
        )
        .unwrap();
        assert_eq!(slot_names(&d), ["a", "x.m", "x.n", "b", "y.m", "y.n"]);
    }

    #[test]
    fn the_spec_is_a_registry() {
        let d = squad();
        assert_eq!(d.marker_count(), 10);
        assert_eq!(d.marker_index("d1.state"), Some(2));
        assert_eq!(d.marker_index("kill-rate"), Some(8));
        assert_eq!(d.marker_index("state"), None);
        assert_eq!(d.marker_index("d4.state"), None);
        assert_eq!(
            d.marker_values(2),
            Some(vec!["searching", "engaged", "fleeing", "destroyed"])
        );
        assert_eq!(d.marker_values(3), None);
        assert_eq!(d.marker_values(8), None);
        assert_eq!(d.marker_values(10), None);
        assert_eq!(d.value_code(2, "fleeing"), Some(2));
        assert_eq!(d.value_code(2, "flying"), None);
        assert_eq!(d.value_code(3, "fleeing"), None);
        assert_eq!(d.slot_marker(9).unwrap().name, "under-fire");
        assert_eq!(d.kind_index("drone"), Some(0));
        assert_eq!(d.entity_index("d3"), Some(3));
        assert_eq!(DomainSpec::parse(SQUAD).unwrap(), d);
    }

    #[test]
    fn comments_blank_lines_crlf_and_lone_cr_parse_alike() {
        let crlf = SQUAD.replace('\n', "\r\n");
        let cr = SQUAD.replace('\n', "\r");
        assert_eq!(parse_domain(&crlf).unwrap(), squad());
        assert_eq!(parse_domain(&cr).unwrap(), squad());
        // Line numbers stay right under CRLF.
        assert_eq!(fails("kind k:\r\n  marker m\r\n\r\nentity e is q\r\n").0, 4);
        // Trailing comments, and an empty domain.
        let d = parse_domain("marker a # the a\n# done\n").unwrap();
        assert_eq!(slot_names(&d), ["a"]);
        assert_eq!(parse_domain("# nothing\n").unwrap().marker_count(), 0);
    }

    #[test]
    fn indentation_decides_where_a_kind_ends() {
        // A `marker` indented under `kind` belongs to it; at the kind's column it is a subject
        // marker, even with no entity in between.
        let d = parse_domain("kind k:\n  marker a\nmarker b\nentity e is k\n").unwrap();
        assert_eq!(slot_names(&d), ["b", "e.a"]);
        // An indented kind: its markers must be deeper still.
        let d = parse_domain("  kind k:\n    marker a\n  marker b\nentity e is k\n").unwrap();
        assert_eq!(slot_names(&d), ["b", "e.a"]);
        // On one line, the markers follow the kind's keyword, so they are deeper.
        let d = parse_domain("kind k: marker a marker b weight 1\nentity e is k\n").unwrap();
        assert_eq!(slot_names(&d), ["e.a", "e.b"]);
        // Tabs count one column, like a space.
        let d = parse_domain("kind k:\n\tmarker a\nentity e is k\n").unwrap();
        assert_eq!(slot_names(&d), ["e.a"]);
        // A kind with nothing indented under it is an error at the kind's line.
        assert_fails("\nkind k:\nmarker a\n", 2, "kind 'k' declares no marker");
        assert_fails("kind k:\n", 1, "declares no marker");
    }

    #[test]
    fn marker_clauses_take_any_order_and_optional_commas() {
        let d = parse_domain(
            "marker a drift 0 1, weight 2 smoothed by 1\nmarker b weight 0.5\nmarker c\n",
        )
        .unwrap();
        assert_eq!(d.markers[0].ty, numeric(Some(1.0), 2.0, Some((0.0, 1.0))));
        assert_eq!(d.markers[1].ty, numeric(None, 0.5, None));
        assert_eq!(d.markers[2].ty, numeric(None, 0.0, None));
        // A one-value set is allowed; selector keywords are fine as VALUES.
        let d = parse_domain("marker s is one of [none]\nmarker t is one of [on, off]\n").unwrap();
        assert_eq!(d.markers[0].values().unwrap(), ["none"]);
        // Several attributes on an entity.
        let d = parse_domain(
            "kind k:\n marker m\nentity e is k with role scout, location north-ridge\n",
        )
        .unwrap();
        assert_eq!(
            d.entities[0].attributes,
            [
                ("role".to_string(), "scout".to_string()),
                ("location".to_string(), "north-ridge".to_string())
            ]
        );
    }

    #[test]
    fn duplicate_and_colliding_names_are_errors_at_the_second_line() {
        assert_fails(
            "kind k:\n marker m\nkind k:\n marker n\n",
            3,
            "kind 'k' is declared twice (first at line 1)",
        );
        assert_fails(
            "kind k:\n marker m\nentity e is k\nentity e is k\n",
            4,
            "entity 'e' is declared twice (first at line 3)",
        );
        assert_fails("marker a\n\nmarker a\n", 3, "marker 'a' is declared twice");
        assert_fails(
            "kind k:\n marker m\n marker m\n",
            3,
            "kind 'k' declares marker 'm' twice",
        );
        // One namespace for kinds, entities and subject markers.
        assert_fails(
            "kind k:\n marker m\nentity k is k\n",
            3,
            "entity 'k' collides with the kind declared at line 1",
        );
        assert_fails(
            "marker k\nkind k:\n marker m\n",
            2,
            "kind 'k' collides with the marker declared at line 1",
        );
        assert_fails(
            "kind k:\n marker m\nentity e is k\nmarker e\n",
            4,
            "marker 'e' collides with the entity",
        );
        // A kind's marker may not be named like a kind, even one declared later.
        assert_fails(
            "kind k:\n marker j\nkind j:\n marker m\n",
            2,
            "marker 'j' of kind 'k' collides with the kind declared at line 3",
        );
        // A subject marker may share a kind marker's name: their slots differ (`hull`, `d1.hull`).
        let d = parse_domain("kind k:\n marker hull\nentity d1 is k\nmarker hull\n").unwrap();
        assert_eq!(slot_names(&d), ["d1.hull", "hull"]);
        // Duplicate attribute on one entity.
        assert_fails(
            "kind k:\n marker m\nentity e is k with role a,\n  role b\n",
            4,
            "entity 'e' declares attribute 'role' twice",
        );
    }

    #[test]
    fn selector_keywords_and_dotted_names_are_refused() {
        for w in RESERVED_NAMES {
            assert_fails(&format!("kind {w}:\n marker m\n"), 1, "keyword");
            assert_fails(&format!("marker {w}\n"), 1, "keyword");
            assert_fails(
                &format!("kind k:\n marker m\n\nentity {w} is k\n"),
                4,
                "keyword",
            );
            assert_fails(&format!("kind k:\n marker {w}\n"), 2, "keyword");
            assert_fails(
                &format!("kind k:\n marker m\nentity e is k with {w} x\n"),
                3,
                "keyword",
            );
        }
        assert!(fails("marker any\n").1.contains("any, all, none"));
        assert_fails("marker a.b\n", 1, "cannot contain '.'");
        assert_fails("kind k.j:\n marker m\n", 1, "cannot contain '.'");
        assert_fails("\nmarker s is one of [a.b]\n", 2, "cannot contain '.'");
        assert_fails(
            "kind k:\n marker m\nentity e is k with role a.b\n",
            3,
            "cannot contain '.'",
        );
    }

    #[test]
    fn an_entity_of_an_unknown_kind_lists_the_known_ones() {
        assert_fails(
            "kind drone:\n marker m\nkind tank:\n marker m\n\nentity e is dron\n",
            6,
            "entity 'e' is of unknown kind 'dron': expected one of drone, tank",
        );
        assert_fails(
            "entity e is drone\n",
            1,
            "unknown kind 'drone': no kind is declared",
        );
    }

    #[test]
    fn value_sets_must_be_non_empty_and_distinct() {
        assert_fails(
            "\nmarker s is one of []\n",
            2,
            "marker 's' has an empty value set",
        );
        assert_fails(
            "marker s is one of [a,\n b,\n a]\n",
            3,
            "marker 's' lists value 'a' twice",
        );
        assert_fails("marker s is one of [a, b\nmarker t\n", 2, "expected ']'");
        assert_fails("marker s is one of [a,]\n", 1, "expected a value");
        assert_fails(
            "marker s is one of [a] is one of [b]\n",
            1,
            "declares its values twice",
        );
    }

    #[test]
    fn maintenance_clauses_are_checked() {
        for bad in ["0", "1.5", "2"] {
            assert_fails(
                &format!("marker a\nmarker b smoothed by {bad}\n"),
                2,
                "outside (0, 1]",
            );
        }
        assert_fails(
            "marker a smoothed by -0.5\n",
            1,
            "expected a smoothing factor",
        );
        assert_fails("marker a drift 0.1 0\n", 1, "lambda) must be above 0");
        assert_fails("marker a drift 0.1\n", 1, "expected a drift threshold");
        assert_fails("marker a weight 1 weight 2\n", 1, "declares 'weight' twice");
        assert_fails(
            "marker a smoothed by 0.5 smoothed by 0.5\n",
            1,
            "declares 'smoothed' twice",
        );
        assert_fails(
            "marker a drift 0 1 drift 0 1\n",
            1,
            "declares 'drift' twice",
        );
        assert_fails("marker a weight 1,\n", 1, "expected a marker clause");
        // Non-finite numbers never reach the parser: the lexer refuses them, with the line.
        let nines = "9".repeat(400);
        assert_fails(&format!("\nmarker a weight {nines}\n"), 2, "out of range");
    }

    #[test]
    fn categorical_markers_refuse_smoothing_weights_and_drift() {
        for clause in ["smoothed by 0.5", "weight 1", "drift 0 1"] {
            let word = clause.split(' ').next().unwrap();
            assert_fails(
                &format!("marker s is one of [a, b] {clause}\n"),
                1,
                &format!("categorical marker 's' cannot take '{word}'"),
            );
            // Before the value set too, reported at the clause's line.
            assert_fails(
                &format!("kind k:\n marker s {clause},\n  is one of [a, b]\n"),
                2,
                &format!("cannot take '{word}'"),
            );
        }
    }

    #[test]
    fn drift_is_tracked_on_one_slot() {
        assert_fails(
            "marker a drift 0 1\nmarker b drift 0 1\n",
            2,
            "'b' would be a second, after 'a' (line 1)",
        );
        // A kind marker with drift is fine for one entity, an error at the second.
        let src = "kind k:\n marker m drift 0 1\nentity e is k\n";
        assert!(parse_domain(src).is_ok());
        assert_fails(
            &format!("{src}entity f is k\n"),
            4,
            "'f.m' would be a second, after 'e.m' (line 3)",
        );
    }

    /// Durations put the smoothing and the window on the time axis: a half-life or a span, stored
    /// in seconds whatever the unit written. A number alone after `window` still counts ticks.
    fn numeric_of(d: &DomainSpec, i: usize) -> Numeric {
        match &d.markers[i].ty {
            MarkerType::Numeric(n) => *n,
            MarkerType::Categorical(_) => panic!("numeric"),
        }
    }

    #[test]
    fn half_lives_and_window_spans_are_durations() {
        let d = parse_domain(
            "marker a smoothed with half-life 2.5 seconds weight 1\n\
             marker b smoothed with half-life 500 milliseconds\n\
             window 2 minutes\n\
             score smoothed with half-life 1 second\n",
        )
        .unwrap();
        let numeric = |i: usize| match &d.markers[i].ty {
            MarkerType::Numeric(n) => *n,
            MarkerType::Categorical(_) => panic!("numeric"),
        };
        assert_eq!(
            (numeric(0).alpha, numeric(0).half_life, numeric(0).weight),
            (None, Some(AxisLength::Seconds(2.5)), 1.0)
        );
        assert_eq!(numeric(1).half_life, Some(AxisLength::Seconds(0.5)));
        assert_eq!(
            (d.window, d.window_span),
            (None, Some(AxisLength::Seconds(120.0)))
        );
        assert_eq!(
            (d.score_alpha, d.score_half_life),
            (None, Some(AxisLength::Seconds(1.0)))
        );
        // On an axis that is not time, lengths are units, kept as written.
        let d =
            parse_domain("marker a smoothed with half-life 3 units\nwindow 40 units\n").unwrap();
        assert_eq!(numeric_of(&d, 0).half_life, Some(AxisLength::Units(3.0)));
        assert_eq!(d.window_span, Some(AxisLength::Units(40.0)));

        // A unit only reads as one right after the number: a marker called `seconds` stays one.
        let d = parse_domain("window 96\nmarker seconds\n").unwrap();
        assert_eq!((d.window, d.window_span), (Some(96), None));
        assert_eq!(slot_names(&d), ["seconds"]);

        assert_fails(
            "marker a smoothed with half-life 0 seconds\n",
            1,
            "half-life 0 is not above 0",
        );
        assert_fails(
            "marker a smoothed with half-life 2\n",
            1,
            "expected a time unit",
        );
        assert_fails("marker a smoothed with from x\n", 1, "expected 'half-life'");
        assert_fails(
            "marker a smoothed by 0.5 smoothed with half-life 1 second\n",
            1,
            "declares 'smoothed' twice",
        );
        assert_fails(
            "marker s is one of [x, y] smoothed with half-life 1 second\n",
            1,
            "cannot take 'smoothed'",
        );
        assert_fails("window 0 seconds\n", 1, "is not a duration above 0");
        assert_fails(
            "window 4 seconds\nwindow 8\n",
            2,
            "'window' is declared twice (first at line 1)",
        );
        assert_fails(
            "score smoothed with half-life 0 seconds\n",
            1,
            "score half-life 0 is not above 0",
        );
    }

    /// Computed markers: every operation, the indices after the pushed slots, a kind marker
    /// computed per entity, and the formula rendered as written.
    #[test]
    fn computed_markers_follow_the_pushed_slots() {
        let d = parse_domain(
            "kind vessel:\n  marker state is one of [calm, hunting]\n  marker speed\n  marker range\n  \
             marker threat = speed / max(1, range), smoothed by 0.3\n\
             entity lead is vessel\n\
             marker pings\n\
             marker losses\n\
             marker ping = pings > 0\n\
             marker exposure = pings > 0, smoothed with half-life 2 seconds weight 0.6\n\
             marker sweep = sum of pings over 20 seconds\n\
             marker pressure = (ping + losses) * 2 - 1 with from pings\n\
             marker alias = sweep, drift 0.02 0.3\n",
        )
        .unwrap();
        assert_eq!(
            slot_names(&d),
            ["lead.state", "lead.speed", "lead.range", "pings", "losses"]
        );
        assert_eq!(d.pushed_count(), 5);
        assert_eq!(d.index_count(), 11);
        let names: Vec<&str> = d.computed().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "lead.threat",
                "ping",
                "exposure",
                "sweep",
                "pressure",
                "alias"
            ]
        );
        assert_eq!(d.slot_index("lead.threat"), Some(5));
        assert_eq!(d.slot_index("sweep"), Some(8));
        assert_eq!(d.marker_name(10), Some("alias"));
        assert_eq!(d.marker_index("alias"), Some(10));
        assert_eq!(d.marker_count(), 11);
        // Formulas resolve to indices below their own: the kind marker to the entity's own slots.
        assert_eq!(
            d.formula(5),
            Some(&Formula::Expr(Expr::Div(
                Box::new(Expr::Operand(1)),
                Box::new(Expr::Max(
                    Box::new(Expr::Num(1.0)),
                    Box::new(Expr::Operand(2))
                ))
            )))
        );
        assert_eq!(
            d.formula(8),
            Some(&Formula::Sum {
                operand: 3,
                over: AxisLength::Seconds(20.0)
            })
        );
        assert_eq!(d.formula(10), Some(&Formula::Expr(Expr::Operand(8))));
        assert_eq!(d.formula(3), None);
        assert_eq!(
            d.formula_text(5).as_deref(),
            Some("lead.speed / max(1, lead.range)")
        );
        assert_eq!(d.formula_text(6).as_deref(), Some("pings > 0"));
        assert_eq!(
            d.formula_text(8).as_deref(),
            Some("sum of pings over 20 seconds")
        );
        assert_eq!(
            d.formula_text(9).as_deref(),
            Some("(ping + losses) * 2 - 1")
        );
        // Clauses and metadata still apply to a computed marker.
        let exposure = d.slot_marker(7).unwrap();
        assert!(
            matches!(&exposure.ty, MarkerType::Numeric(n) if n.weight == 0.6
            && n.half_life == Some(AxisLength::Seconds(2.0)))
        );
        assert_eq!(
            d.slot_meta(9, "from"),
            Some(&MetaValue::Word("pings".into()))
        );
        assert!(
            matches!(&d.slot_marker(10).unwrap().ty, MarkerType::Numeric(n) if n.drift.is_some())
        );
        // A pack reads a computed marker like any other.
        let (_, pack) = compile_with_domain(
            "rule r:\n  when sweep above 1.5 and vessel(any) threat above 0.5\n  then add 1 points\n  because \"x\"\n",
            "kind vessel:\n  marker speed\n  marker range\n  marker threat = speed / max(1, range)\n\
             entity lead is vessel\nmarker pings\nmarker sweep = sum of pings over 20 seconds\n",
        )
        .unwrap();
        assert_eq!(pack.compiled.len(), 1);
    }

    /// What a formula may not do, each an error with its line.
    #[test]
    fn computed_marker_errors_name_what_is_wrong() {
        assert_fails(
            "marker pings\nmarker ping = pongs > 0\n",
            2,
            "unknown marker `pongs`",
        );
        assert_fails(
            "marker ping = pings > 0\nmarker pings\n",
            1,
            "`pings` is declared below it",
        );
        assert_fails(
            "marker state is one of [a, b]\nmarker x = state * 2\n",
            2,
            "`state` is categorical",
        );
        assert_fails(
            "marker x = 1 is one of [a, b]\n",
            1,
            "computed marker 'x' cannot be categorical",
        );
        assert_fails("marker a\nmarker x = a > 0 > 1\n", 2, "one comparison");
        assert_fails(
            "marker a\nmarker x = sum of a over 0 seconds\n",
            2,
            "not a duration above 0",
        );
        assert_fails(
            "marker a\nmarker x = sum of a over 20\n",
            2,
            "expected a time unit",
        );
        assert_fails("marker x = smoothed by 0.3\n", 1, "formula is empty");
        assert_fails(
            "marker a\nmarker x = a *\n",
            2,
            "expected a number, a marker name",
        );
        assert_fails(
            "kind k:\n  marker a\n  marker x = other.a\nentity e is k\nmarker other\n",
            3,
            "inside a kind, a formula reads the kind's own markers",
        );
        assert_fails(
            "kind k:\n  marker x = a\n  marker a\nentity e is k\n",
            2,
            "`a` is declared below it",
        );
        // A computed marker is a name like any other: it collides, and a pack may not shadow it.
        assert_fails(
            "marker a\nmarker a = a + 1\n",
            2,
            "marker 'a' is declared twice",
        );
    }

    #[test]
    fn window_and_score_smoothing_are_optional_settings() {
        // Absent: the engine keeps its defaults.
        let d = squad();
        assert_eq!((d.window, d.score_alpha), (None, None));
        // Anywhere at top level, in either order; they add no slot.
        let d = parse_domain(&format!("score smoothed by 0.5\n{SQUAD}window 96\n")).unwrap();
        assert_eq!((d.window, d.score_alpha), (Some(96), Some(0.5)));
        assert_eq!(slot_names(&d), slot_names(&squad()));
        // Right after a kind's markers, at the kind's column, a setting is not swallowed by it.
        let d = parse_domain("kind k:\n  marker m\nwindow 1\nentity e is k\n").unwrap();
        assert_eq!((d.window, slot_names(&d)), (Some(1), vec!["e.m"]));
        let d = parse_domain("score smoothed by 1\n").unwrap();
        assert_eq!(d.score_alpha, Some(1.0));
        let max = u32::MAX;
        assert_eq!(
            parse_domain(&format!("window {max}\n")).unwrap().window,
            Some(max as usize)
        );
    }

    #[test]
    fn settings_are_checked_like_the_c_setters() {
        for bad in ["0", "0.5", "12.5", "4294967296"] {
            assert_fails(
                &format!("marker a\nwindow {bad}\n"),
                2,
                "is not a whole number of ticks between 1 and 4294967295",
            );
        }
        assert_fails("window -3\n", 1, "expected a window length in ticks");
        assert_fails("window\n", 1, "expected a window length in ticks");
        for bad in ["0", "1.5"] {
            assert_fails(
                &format!("\nscore smoothed by {bad}\n"),
                2,
                "score smoothing factor",
            );
        }
        assert_fails("score by 0.5\n", 1, "expected 'smoothed'");
        assert_fails(
            "window 8\nmarker a\n\nwindow 16\n",
            4,
            "'window' is declared twice (first at line 1)",
        );
        assert_fails(
            "score smoothed by 0.5\nscore smoothed by 0.5\n",
            2,
            "'score smoothed' is declared twice (first at line 1)",
        );
        // A marker may still be called `window` or `score`: the keyword only opens a declaration.
        let d = parse_domain("marker window\nmarker score weight 1\n").unwrap();
        assert_eq!(slot_names(&d), ["window", "score"]);
    }

    fn word(w: &str) -> MetaValue {
        MetaValue::Word(w.to_string())
    }

    /// A host domain whose markers carry the host's own derivation data as metadata.
    const HOSTED: &str = "\
host cached-flags [regroup, withdraw, flank]
host cached-directives [spawn_scale, gap_scale]

marker kill-rate smoothed by 0.10 weight 0.75 with from damage_per_player, as rate,
                 window 4, full max_hits_per_second
marker assault smoothed by 0.5 with from [kills, damage_dealt], as impulse
marker regime smoothed by 0.15, drift 0.02 1.0 restart with as rate, window 4

kind pilot:
  marker hull smoothed by 0.2 with from [hull_min], as raw, offset -1.5, empty []
  marker state is one of [flying, down] with as raw
entity p1 is pilot
entity p2 is pilot
";

    #[test]
    fn host_metadata_takes_words_numbers_and_lists() {
        let d = parse_domain(HOSTED).unwrap();
        let kill = d.slot_index("kill-rate").unwrap();
        assert_eq!(d.slot_meta(kill, "from"), Some(&word("damage_per_player")));
        assert_eq!(d.slot_meta(kill, "as"), Some(&word("rate")));
        assert_eq!(d.slot_meta(kill, "window"), Some(&MetaValue::Number(4.0)));
        assert_eq!(
            d.slot_meta(kill, "full"),
            Some(&word("max_hits_per_second"))
        );
        assert_eq!(d.slot_meta(kill, "smooth"), None);
        // The keys keep their order; the maintenance clauses are unaffected.
        let keys: Vec<&str> = d.markers[0].meta.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["from", "as", "window", "full"]);
        assert_eq!(d.markers[0].ty, numeric(Some(0.1), 0.75, None));
        let assault = d.slot_index("assault").unwrap();
        assert_eq!(
            d.slot_meta(assault, "from"),
            Some(&MetaValue::List(vec![word("kills"), word("damage_dealt")]))
        );
        // `with` after `drift ... restart`.
        let regime = d.slot_index("regime").unwrap();
        assert_eq!(d.slot_meta(regime, "window"), Some(&MetaValue::Number(4.0)));
        // A marker without `with` has no metadata, and an unknown slot none either.
        assert_eq!(
            parse_domain("marker a\n").unwrap().markers[0].meta,
            Meta::new()
        );
        assert_eq!(d.slot_meta(99, "as"), None);

        // Domain-level host lines, in file order.
        assert_eq!(
            d.host_meta("cached-flags"),
            Some(&MetaValue::List(vec![
                word("regroup"),
                word("withdraw"),
                word("flank")
            ]))
        );
        assert_eq!(d.host.len(), 2);
        assert_eq!(d.host[1].0, "cached-directives");
        assert_eq!(d.host_meta("cached_flags"), None);
        // Host lines add no slot.
        assert_eq!(d.marker_count(), 3 + 2 * 2);
    }

    #[test]
    fn every_entity_slot_exposes_its_kind_markers_metadata() {
        let d = parse_domain(HOSTED).unwrap();
        for e in ["p1", "p2"] {
            let hull = d.slot_index(&format!("{e}.hull")).unwrap();
            assert_eq!(
                d.slot_meta(hull, "from"),
                Some(&MetaValue::List(vec![word("hull_min")]))
            );
            assert_eq!(d.slot_meta(hull, "offset"), Some(&MetaValue::Number(-1.5)));
            assert_eq!(d.slot_meta(hull, "empty"), Some(&MetaValue::List(vec![])));
            // A categorical marker may carry metadata: it is not maintenance.
            let state = d.slot_index(&format!("{e}.state")).unwrap();
            assert_eq!(d.slot_meta(state, "as"), Some(&word("raw")));
            assert_eq!(d.value_code(state, "down"), Some(1));
        }
    }

    #[test]
    fn metadata_values_render_and_index_as_documented() {
        let d = parse_domain(HOSTED).unwrap();
        let render = |slot: &str, key: &str| {
            d.slot_meta(d.slot_index(slot).unwrap(), key)
                .unwrap()
                .to_string()
        };
        assert_eq!(render("kill-rate", "as"), "rate");
        assert_eq!(render("kill-rate", "window"), "4");
        assert_eq!(render("assault", "from"), "kills,damage_dealt");
        assert_eq!(render("p1.hull", "offset"), "-1.5");
        assert_eq!(render("p1.hull", "empty"), "");
        // Numbers come back in their shortest form: `0.10` was written, `0.1` is read.
        let n = parse_domain("host alpha 0.10\nhost big 12.50\nhost whole 3.0\n").unwrap();
        assert_eq!(n.host_meta("alpha").unwrap().to_string(), "0.1");
        assert_eq!(n.host_meta("big").unwrap().to_string(), "12.5");
        assert_eq!(n.host_meta("whole").unwrap().to_string(), "3");
        // A scalar is one item; a list its elements.
        let flags = d.host_meta("cached-flags").unwrap();
        assert_eq!(flags.items().len(), 3);
        assert_eq!(flags.items()[2], word("flank"));
        let as_ = d.slot_meta(0, "as").unwrap();
        assert_eq!(as_.items(), std::slice::from_ref(as_));
        // Words may contain dots and be selector keywords: the core never reads them.
        let w = parse_domain("marker a with source cfg.full, pick any, n [1, -2, x]\n").unwrap();
        assert_eq!(w.slot_meta(0, "source"), Some(&word("cfg.full")));
        assert_eq!(w.slot_meta(0, "pick"), Some(&word("any")));
        assert_eq!(w.slot_meta(0, "n").unwrap().to_string(), "1,-2,x");
    }

    #[test]
    fn metadata_errors_carry_the_line() {
        assert_fails(
            "marker a with as rate,\n  as impulse\n",
            2,
            "marker 'a' declares metadata key 'as' twice",
        );
        assert_fails(
            "host flags [a]\nmarker m\nhost flags [b]\n",
            3,
            "host key 'flags' is declared twice (first at line 1)",
        );
        // A trailing comma must not swallow the next declaration as one more key.
        assert_fails(
            "marker a with as rate,\nmarker b\n",
            2,
            "continues at or left of its 'marker' keyword",
        );
        assert_fails(
            "kind k:\n  marker m with as rate,\n  marker n\nentity e is k\n",
            3,
            "continues at or left",
        );
        assert_fails(
            "marker a with as rate,\nwindow 4\n",
            2,
            "continues at or left",
        );
        // `with` is the last clause.
        assert_fails(
            "marker a with as rate weight 1\n",
            1,
            "'with' must be its last clause, found 'weight'",
        );
        assert_fails("marker a with as rate with b c\n", 1, "last clause");
        // Values: a word, a number, a list of them; nothing else.
        assert_fails("\nmarker a with as\n", 2, "expected a metadata value");
        assert_fails(
            "marker a with as \"rate\"\n",
            1,
            "expected a metadata value",
        );
        assert_fails("marker a with as [[x]]\n", 1, "expected a metadata value");
        assert_fails("marker a with as [x, y\nmarker b\n", 2, "expected ']'");
        assert_fails("marker a with as [x,]\n", 1, "expected a metadata value");
        assert_fails("marker a with as -rate\n", 1, "expected a number after '-'");
        assert_fails("host\n", 1, "expected a host metadata key");
        assert_fails("host k\n", 1, "expected a metadata value");
        assert_fails("marker a with 4 x\n", 1, "expected a metadata key");
        assert_fails("marker a with a.b x\n", 1, "cannot contain '.'");
        assert_fails("marker a with\n", 1, "expected a metadata key");
        assert_fails(
            "marker a weight 1,\n",
            1,
            "smoothed by / weight / drift / with",
        );
        // `host` only opens a declaration: a marker may be called `host`.
        let d = parse_domain("marker host with as raw\n").unwrap();
        assert_eq!(slot_names(&d), ["host"]);
    }

    #[test]
    fn drift_takes_an_optional_restart_policy() {
        let drift = |src: &str| match parse_domain(src).unwrap().markers[0].ty {
            MarkerType::Numeric(Numeric { drift, .. }) => drift.unwrap().restart,
            _ => unreachable!(),
        };
        assert_eq!(drift("marker a drift 0 1\n"), None);
        assert_eq!(drift("marker a drift 0 1 restart\n"), Some(true));
        assert_eq!(
            drift("marker a drift 0 1 no restart, weight 1\n"),
            Some(false)
        );
        assert_eq!(drift("marker a drift 0 1\n  no restart\n"), Some(false));
        assert_fails("marker a drift 0 1 no\n", 1, "expected 'restart'");
        assert_fails(
            "marker a drift 0 1 restart restart\n",
            1,
            "expected a declaration",
        );
    }

    #[test]
    fn syntax_errors_carry_the_line() {
        assert_fails("marker a\n\nrule r:\n", 3, "expected a declaration");
        assert_fails("kind k\n marker m\n", 2, "expected ':'");
        assert_fails("kind k:\n marker m\nentity e k\n", 3, "expected 'is'");
        assert_fails(
            "kind k:\n marker m\nentity e is k with role\n",
            3,
            "expected an attribute value",
        );
        assert_fails("marker s is of [a]\n", 1, "expected 'one'");
        assert_fails("\nmarker \"s\"\n", 2, "expected a marker name");
        assert_fails("\n\nmarker a é\n", 3, "unexpected character 'é'");
        let e = parse_domain("\nmarker a.\n").unwrap_err();
        assert_eq!(
            e.to_string(),
            "domain error (line 2): unexpected character '.'"
        );
    }

    // ---- end to end: a .rules pack compiled against a .domain ----------------------------------

    struct Ctx {
        window: Vec<Snapshot>,
    }

    impl EvalCtx for Ctx {
        fn marker(&self, idx: usize) -> f64 {
            self.window
                .last()
                .and_then(|s| s.markers.get(idx).copied())
                .unwrap_or(0.0)
        }
        fn window(&self) -> &[Snapshot] {
            &self.window
        }
        fn now_seconds(&self) -> i64 {
            self.window.last().map_or(0, |s| s.seconds)
        }
    }

    const PACK: &str = "\
rule d1_engaged:
  when d1.state is engaged over the last 3 events
  then add 10 points
  because \"d1 has been engaged for three ticks.\"

rule leader_down:
  when becomes leader.state is destroyed
  then flag on regroup
  because \"The squad lost its leader.\"

rule pressed:
  when under-fire high and leader.hull above 0.5
  then dampen by 0.5
  because \"Under fire with a damaged leader.\"
";

    /// A tick at `sec`, built by slot NAME as a host would after resolving names once. Every slot
    /// is pushed: categorical ones as codes, numeric ones as values.
    fn tick(spec: &DomainSpec, sec: i64, set: &[(&str, &str)], num: &[(&str, f64)]) -> Snapshot {
        let mut markers = vec![0.0; spec.marker_count()];
        for (slot, value) in set {
            let i = spec.slot_index(slot).unwrap();
            markers[i] = spec.value_code(i, value).unwrap() as f64;
        }
        for (slot, v) in num {
            markers[spec.slot_index(slot).unwrap()] = *v;
        }
        Snapshot {
            seconds: sec,
            markers,
            drift_rising: false,
            fired_in_run: Vec::new(),
        }
    }

    #[test]
    fn a_pack_compiles_against_a_domain_and_evaluates() {
        let (spec, pack) = compile_with_domain(PACK, SQUAD).unwrap();
        assert_eq!(spec, squad());
        let mut window = Vec::new();
        let mut run = |snap: Snapshot| {
            window.push(snap);
            let ctx = Ctx {
                window: window.clone(),
            };
            let out = pack.evaluate(&ctx);
            let why: Vec<String> = out
                .fired
                .iter()
                .map(|f| {
                    let e = pack.explain(f, &ctx);
                    format!("{}: {}", e.id, e.witness.detail)
                })
                .collect();
            (out.bonus, out.dampen, out.flags, why)
        };

        let (bonus, _, flags, _) = run(tick(&spec, 0, &[("d1.state", "engaged")], &[]));
        assert_eq!((bonus, flags.len()), (0.0, 0));
        let (bonus, _, _, why) = run(tick(&spec, 1, &[("d1.state", "engaged")], &[]));
        assert_eq!(bonus, 0.0, "{why:?}");
        let (bonus, _, _, why) = run(tick(&spec, 2, &[("d1.state", "engaged")], &[]));
        assert_eq!(bonus, 10.0);
        // Provenance names the slot and the value, never the code.
        assert!(why[0].contains("d1.state is engaged"), "{why:?}");

        let (_, dampen, flags, why) = run(tick(
            &spec,
            3,
            &[("leader.state", "destroyed")],
            &[("under-fire", 0.9), ("leader.hull", 0.7)],
        ));
        assert_eq!(flags, ["regroup"]);
        assert_eq!(dampen, 0.5);
        assert!(
            why.iter().any(|w| w.contains("leader.state is destroyed")),
            "{why:?}"
        );
        // Still destroyed: no new edge.
        let (_, _, flags, _) = run(tick(&spec, 4, &[("leader.state", "destroyed")], &[]));
        assert!(flags.is_empty());
    }

    #[test]
    fn a_pack_is_checked_against_the_domain_types() {
        let rule =
            |when: &str| format!("rule r:\n when {when}\n then add 1 points\n because \"x\"\n");
        let err = |when: &str| {
            compile_with_domain(&rule(when), SQUAD)
                .unwrap_err()
                .to_string()
        };
        assert!(err("d1.state is engagd").contains("expected one of searching, engaged"));
        assert!(err("d1.state high").contains("categorical"));
        assert!(err("d1.hull is engaged").contains("numeric"));
        assert!(err("d9.state is engaged").contains("unknown marker 'd9.state'"));
        // A kind's marker alone is not a slot: it needs its entity, or a selector.
        assert!(err("state is engaged").contains("unknown marker 'state'"));
        assert!(compile_with_domain(&rule("kill-rate strong"), SQUAD).is_ok());
        // A channel cannot weight a categorical slot.
        let chan = "channel c:\n  weights { d1.state 1.0 }\n  actionable when score >= 1\n";
        let e = compile_with_domain(chan, SQUAD).unwrap_err().to_string();
        assert!(e.contains("categorical"), "{e}");
        // A domain error surfaces as such, with its line.
        match compile_with_domain(&rule("a high"), "marker a\nmarker a\n") {
            Err(CompileDslError::Domain(e)) => assert_eq!(e.line, 2),
            other => panic!("{other:?}"),
        }
        // compile_str against the spec is the same path.
        assert!(compile_str(&rule("d2.state is fleeing"), &squad()).is_ok());
    }

    /// `bands` and their hysteresis are an optional domain-level setting, anywhere at top level,
    /// adding no slot.
    #[test]
    fn bands_and_their_hysteresis_are_an_optional_setting() {
        let d = squad();
        assert_eq!((d.bands, d.band_hysteresis), (None, None));
        let d = parse_domain(&format!("{SQUAD}bands 15 35 60\n")).unwrap();
        assert_eq!(
            (d.bands, d.band_hysteresis),
            (Some([15.0, 35.0, 60.0]), None)
        );
        let d = parse_domain(&format!("bands 20 45 70 hysteresis 8\n{SQUAD}")).unwrap();
        assert_eq!(
            (d.bands, d.band_hysteresis),
            (Some([20.0, 45.0, 70.0]), Some(8.0))
        );
        assert_eq!(slot_names(&d), slot_names(&squad()));
    }

    /// The cuts increase strictly within (0, 100]; the hysteresis stays under the first cut;
    /// `bands` is declared once.
    #[test]
    fn bands_are_checked() {
        assert_fails("bands 20 20 70\n", 1, "must be increasing");
        assert_fails("bands 0 45 70\n", 1, "must be increasing");
        assert_fails("bands 20 45 120\n", 1, "must be increasing");
        assert_fails("bands 20 45 70 hysteresis 20\n", 1, "under the watch cut");
        assert_fails(
            "bands 20 45 70\nbands 10 30 50\n",
            2,
            "'bands' is declared twice",
        );
    }

    /// A formula's tree is bounded, in parentheses and in length: a deeper one is an error, not a
    /// stack overflow (which aborts the host, through any `catch_unwind`).
    #[test]
    fn a_formula_is_bounded_in_depth_and_length() {
        let formula = |f: &str| parse_domain(&format!("marker a\nmarker x = {f}\n"));
        let paren = |n: usize| format!("{}a{}", "(".repeat(n), ")".repeat(n));
        let chain = |op: &str, n: usize| format!("a{}", format!(" {op} a").repeat(n));
        let min = |n: usize| format!("{}a{}", "min(1, ".repeat(n), ")".repeat(n));

        assert!(formula(&paren(MAX_NESTING)).is_ok());
        assert!(formula(&min(MAX_NESTING)).is_ok());
        for deep in [
            paren(MAX_NESTING + 1),
            min(MAX_NESTING + 1),
            paren(200_000),
            min(200_000),
        ] {
            let e = formula(&deep).unwrap_err();
            assert_eq!(e.line, 2);
            assert!(e.msg.contains("nested too deeply"), "{}", e.msg);
        }
        for op in ["+", "-", "*", "/"] {
            assert!(formula(&chain(op, MAX_FORMULA_OPS)).is_ok());
            for n in [MAX_FORMULA_OPS + 1, 200_000] {
                let e = formula(&chain(op, n)).unwrap_err();
                assert!(e.msg.contains("too long"), "{}", e.msg);
            }
        }
        // Each formula has its own budget.
        let two = format!(
            "marker a\nmarker x = {0}\nmarker y = {0}\n",
            chain("+", MAX_FORMULA_OPS)
        );
        assert!(parse_domain(&two).is_ok());
    }
}
