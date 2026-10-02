//! The domain declaration (`.domain`): WHAT exists in one subject (kinds, entities, markers), read
//! by the same hand-written lexer as the `.rules` packs, so it works natively, in WASM and through
//! the C ABI with no new dependency. It holds no threshold and no decision: those live in the
//! `.rules` pack compiled against it.
//!
//! [`parse_domain`] turns the text into a [`DomainSpec`]: the declarations as written, plus a
//! flattened SLOT table, one slot per subject marker and per (entity, kind marker), in declaration
//! order. That order is the order a host pushes values in. Two optional domain-level settings,
//! `window <ticks>` and `score smoothed by <alpha>`, say how much history the engine keeps and how
//! fast the verdict moves. The spec implements
//! [`IndicatorRegistry`], so a pack compiles against it directly ([`super::compile_with_domain`]).
//!
//! See `docs/entities.md` for the grammar (EBNF), the slot order and the checks.

use super::lexer::{Tok, Token, lex};
use super::resolve::IndicatorRegistry;
use std::collections::HashMap;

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

/// Page-Hinkley parameters declared with `drift <delta> <lambda>`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drift {
    /// Per-step slack, finite and `>= 0`.
    pub delta: f64,
    /// Detection threshold, finite and `> 0`.
    pub lambda: f64,
}

/// How a numeric marker is maintained. The core's native domains ignore these (they maintain
/// their own indicators); a configured engine (the C ABI) applies them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Numeric {
    /// `smoothed by <alpha>`: an exponential moving average with this factor, in `(0, 1]`.
    /// `None` is a raw marker, used as pushed.
    pub alpha: Option<f64>,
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
    /// The source line of the `marker` keyword.
    pub line: usize,
}

impl MarkerDecl {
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

/// One slot of the flattened table: a value the host pushes each tick.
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

/// A parsed and validated `.domain` declaration.
///
/// The slot table is the contract with the host: slot `i` is the `i`-th value it pushes, in this
/// order. Subject markers and entities contribute in FILE ORDER (a kind contributes nothing by
/// itself); an entity contributes one slot per marker of its kind, in the kind's marker order. So
/// the slots of one entity are contiguous.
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
    /// `score smoothed by <alpha>`: the smoothing of the fused score itself (how fast the verdict
    /// may move), in `(0, 1]`. `None` when the text does not say, and the engine keeps its
    /// default.
    pub score_alpha: Option<f64>,
    slots: Vec<Slot>,
    by_name: HashMap<String, usize>,
}

impl DomainSpec {
    /// Parses and validates a `.domain` text. Same as [`parse_domain`].
    pub fn parse(src: &str) -> Result<Self, DomainError> {
        parse_domain(src)
    }

    /// The flattened slot table, in host push order.
    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    /// The index of slot `name` (`d1.state`, `kill-rate`).
    pub fn slot_index(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    /// The marker declaration behind slot `idx`.
    pub fn slot_marker(&self, idx: usize) -> Option<&MarkerDecl> {
        let slot = self.slots.get(idx)?;
        Some(match slot.entity {
            Some(e) => &self.kinds[self.entities[e].kind].markers[slot.marker],
            None => &self.markers[slot.marker],
        })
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
        self.slots.len()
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
    };
    let decls = p.declarations()?;
    build(decls, p.settings)
}

/// The domain-level settings, each declared at most once, with the line that declared it.
#[derive(Default)]
struct Settings {
    window: Option<(usize, usize)>,
    score_alpha: Option<(f64, usize)>,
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

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    settings: Settings,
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
                _ => {
                    return self.err(format!(
                        "expected a declaration (kind / entity / marker / window / score), \
                         found {}",
                        self.describe()
                    ));
                }
            }
        }
        Ok(out)
    }

    /// `window <ticks>`: an integer of ticks, at least 1, at most `u32::MAX` (what the C setter
    /// `tw_config_set_window` takes). Declared at most once.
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
        if n.fract() != 0.0 || n < 1.0 || n > f64::from(u32::MAX) {
            return err_at(
                line,
                format!(
                    "window {n} is not a whole number of ticks between 1 and {}",
                    u32::MAX
                ),
            );
        }
        self.settings.window = Some((n as usize, line));
        Ok(())
    }

    /// `score smoothed by <alpha>`: the smoothing of the fused score, in `(0, 1]` (what the C
    /// setter `tw_config_set_score_alpha` accepts). Declared at most once.
    fn score(&mut self) -> Result<(), DomainError> {
        let line = self.line();
        self.expect_word("score")?;
        self.expect_word("smoothed")?;
        self.expect_word("by")?;
        if let Some((_, at)) = self.settings.score_alpha {
            return err_at(
                line,
                format!("'score smoothed by' is declared twice (first at line {at})"),
            );
        }
        let a = self.number("a smoothing factor")?;
        if !(a > 0.0 && a <= 1.0) {
            return err_at(
                line,
                format!(
                    "score smoothing factor {a} is outside (0, 1] (0 freezes the score, above 1 \
                     it overshoots)"
                ),
            );
        }
        self.settings.score_alpha = Some((a, line));
        Ok(())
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
    /// `is one of [...]`, `smoothed by <alpha>`, `weight <w>`, `drift <delta> <lambda>`.
    fn marker(&mut self) -> Result<MarkerDecl, DomainError> {
        let line = self.line();
        self.expect_word("marker")?;
        let name = self.unreserved_name("a marker name")?;
        let mut values: Option<Vec<String>> = None;
        let mut alpha = None;
        let mut weight = None;
        let mut drift = None;
        // The first maintenance clause (and its line), to refuse it on a categorical marker.
        let mut maintenance: Option<(&str, usize)> = None;
        let mut first = true;
        loop {
            let comma = !first && self.eat(&Tok::Comma);
            let at = self.line();
            let clause = match self.peek_word() {
                Some(w @ ("is" | "smoothed" | "weight" | "drift")) => w.to_string(),
                _ if comma => {
                    return self.err(format!(
                        "expected a marker clause (smoothed by / weight / drift) after ',', \
                         found {}",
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
                    values = Some(self.value_set(&name)?);
                }
                "smoothed" => {
                    self.pos += 1;
                    self.expect_word("by")?;
                    if alpha.is_some() {
                        return err_at(at, twice());
                    }
                    let a = self.number("a smoothing factor")?;
                    if !(a > 0.0 && a <= 1.0) {
                        return err_at(
                            at,
                            format!(
                                "marker '{name}': smoothing factor {a} is outside (0, 1] \
                                 (0 freezes the average, above 1 it overshoots)"
                            ),
                        );
                    }
                    alpha = Some(a);
                    maintenance.get_or_insert(("smoothed", at));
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
                    drift = Some(Drift { delta, lambda });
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
                alpha,
                weight: weight.unwrap_or(0.0),
                drift,
            }),
        };
        Ok(MarkerDecl { name, ty, line })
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

    let mut entities = Vec::new();
    let mut markers = Vec::new();
    let mut slots: Vec<Slot> = Vec::new();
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
                    slots.push(Slot {
                        name: slot,
                        entity: Some(entities.len()),
                        marker: i,
                    });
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
                slots.push(Slot {
                    name: m.name.clone(),
                    entity: None,
                    marker: markers.len(),
                });
                markers.push(m);
            }
        }
    }

    // Slot names are unique by construction: entity names are unique, a kind's marker names are
    // unique, and a subject marker cannot contain the `.` every entity slot has.
    let by_name: HashMap<String, usize> = slots
        .iter()
        .enumerate()
        .map(|(i, s)| (s.name.clone(), i))
        .collect();
    debug_assert_eq!(by_name.len(), slots.len(), "slot names are unique");
    Ok(DomainSpec {
        kinds,
        entities,
        markers,
        window: settings.window.map(|(n, _)| n),
        score_alpha: settings.score_alpha.map(|(a, _)| a),
        slots,
        by_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::{CompileDslError, EvalCtx, Snapshot, compile_str, compile_with_domain};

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
            weight,
            drift: drift.map(|(delta, lambda)| Drift { delta, lambda }),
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
            "'score smoothed by' is declared twice (first at line 1)",
        );
        // A marker may still be called `window` or `score`: the keyword only opens a declaration.
        let d = parse_domain("marker window\nmarker score weight 1\n").unwrap();
        assert_eq!(slot_names(&d), ["window", "score"]);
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
}
