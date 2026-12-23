//! Name resolution: binds the parser's textual names to indices against a domain's indicator
//! registry, inlines groups to their member indices, turns categorical values into their codes,
//! expands entity selectors (`drone(any) state`) into the slots they match against the registry's
//! domain declaration, and validates channel weights. An unknown marker, group or value is a COMPILE ERROR, not a
//! silent miss, and so is a test that does not fit the marker's type (`is <value>` on a numeric
//! marker, `high` on a categorical one). Output is a [`Program<Resolved>`] the evaluator can walk
//! without further lookups.

use super::ast::*;
use super::domain_spec::{DomainSpec, KindDecl};
use std::collections::HashMap;

/// The domain's contract for the resolver: map a marker NAME (kebab, as written in the DSL) to
/// its stable index, and report how many markers exist. Each domain implements this over its
/// own indicator set (e.g. `rapid-losses` -> `Indicator::Losses.idx()`).
pub trait IndicatorRegistry {
    /// The index of `name`, or `None` if the domain has no such marker.
    fn marker_index(&self, name: &str) -> Option<usize>;
    /// The number of markers (the width of an indicator vector / a snapshot).
    fn marker_count(&self) -> usize;
    /// The declared, ordered value set of marker `idx` if it is CATEGORICAL, `None` if it is
    /// numeric (the default, so a domain with numeric markers only implements nothing).
    ///
    /// A categorical marker carries a CODE in the snapshot: the index of its current value in this
    /// set, stored as an `f64` (`0.0` for the first value, `1.0` for the second, ...), so
    /// [`super::Snapshot::markers`] keeps its layout. `<marker> is <value>` compiles to an exact
    /// equality against that code; a NaN or non-integral value in the slot matches no value.
    ///
    /// Borrowed strings, so a registry can answer from `'static` tables or from names it owns.
    /// Asked only at compile time.
    fn marker_values(&self, _idx: usize) -> Option<Vec<&str>> {
        None
    }

    /// The domain declaration behind this registry, if it has one: the kinds and entities a
    /// selector (`drone(any) state`) is expanded against. `None` (the default) for a registry
    /// written in code, against which a selector is a compile error.
    fn domain(&self) -> Option<&DomainSpec> {
        None
    }
}

/// A resolution failure, with a message suitable for showing the rule author.
///
/// A failure inside a rule, channel or group comes wrapped in [`CompileError::InRule`] /
/// [`CompileError::InChannel`] / [`CompileError::InGroup`], so the message names WHERE it happened
/// ("in rule 'r': unknown marker 'zz'") and not only what. [`CompileError::cause`] strips the
/// context for a caller that wants to match on the failure itself.
#[derive(Clone, Debug, PartialEq)]
pub enum CompileError {
    UnknownMarker(String),
    UnknownGroup(String),
    DuplicateGroup(String),
    /// Two rules share an id: provenance names a rule by its id, so it would be ambiguous.
    DuplicateRule(String),
    /// Two channels share an id: an alert names a channel by its id, so it would be ambiguous.
    DuplicateChannel(String),
    /// A channel lists the same marker twice in its weights (which would pass the sum check with
    /// the marker counted twice).
    DuplicateWeight {
        channel: String,
        marker: String,
    },
    /// A channel's weights did not sum to 1.0 (within tolerance).
    BadChannelWeights {
        channel: String,
        sum: f64,
    },
    /// An alert referenced a channel that was never declared.
    UnknownChannel(String),
    /// A `score` predicate outside a channel's `actionable` condition. The score is a CHANNEL's
    /// banded score; a rule has none to read (the context default of 0 would make `score >= 0`
    /// always true and `score >= 1` never).
    ScoreOutsideChannel,
    /// `<marker> is <value>` on a NUMERIC marker: only a categorical marker has values.
    NotCategorical {
        marker: String,
        value: String,
    },
    /// `<marker> is <value>` with a value outside the marker's declared set. `expected` is the
    /// set, in declaration order, so the message can list it.
    UnknownValue {
        marker: String,
        value: String,
        expected: Vec<String>,
    },
    /// A magnitude test (`high`, `strong`, `above N`, `above population quantile Q`) on a
    /// CATEGORICAL marker, whose value is a code, not a magnitude. `test` is the test as written.
    NotNumeric {
        marker: String,
        test: String,
    },
    /// A group holding a categorical marker, used with `is high` / `are high`.
    CategoricalInGroup {
        group: String,
        marker: String,
    },
    /// A channel weighting a categorical marker: a code is not a magnitude to fuse into a score.
    CategoricalWeight {
        channel: String,
        marker: String,
    },
    /// A group mixing numeric and categorical markers: `is high` and `is <value>` cannot both
    /// apply to it.
    MixedGroup {
        group: String,
        numeric: String,
        categorical: String,
    },
    /// A group of categorical markers whose value sets differ: `is <value>` would mean a different
    /// code, or nothing, depending on the member.
    GroupValueSets {
        group: String,
        first: String,
        other: String,
    },
    /// `any of <group> is <value>` on a group of numeric markers.
    NumericGroup {
        group: String,
        value: String,
    },
    /// A `.rules` group named like a kind, an entity or a slot of the domain it compiles against.
    /// `what` says which (`kind`, `entity`, `slot`); the group is named by the [`Self::InGroup`]
    /// context around it.
    GroupNameTaken {
        what: &'static str,
    },
    /// A selector (`drone(any) state`, as written) compiled against a registry with no domain
    /// declaration.
    SelectorNeedsDomain(String),
    /// A selector naming a kind the domain does not declare. `expected` lists the declared ones.
    UnknownKind {
        kind: String,
        expected: Vec<String>,
    },
    /// A selector naming a marker its kind does not declare.
    UnknownKindMarker {
        kind: String,
        marker: String,
        expected: Vec<String>,
    },
    /// A selector omitting the marker of a kind that declares several.
    MarkerRequired {
        kind: String,
        expected: Vec<String>,
    },
    /// A selector naming an entity that is not one of its kind (unknown, or of another kind).
    UnknownEntity {
        kind: String,
        entity: String,
        expected: Vec<String>,
    },
    /// A selector naming an attribute no entity of its kind declares.
    UnknownAttribute {
        kind: String,
        attribute: String,
    },
    /// A selector naming an attribute value no entity of its kind has. `expected` lists the values
    /// the entities of the kind give that attribute.
    NoEntityMatches {
        kind: String,
        attribute: String,
        value: String,
        expected: Vec<String>,
    },
    /// A selector over a kind that has no entity.
    NoEntity(String),
    /// A group declared from a selector with a `where` filter (the selector, as written): the
    /// filter changes from tick to tick, a group is a fixed slot set.
    FilteredGroup(String),
    /// `error` happened while resolving rule `rule`.
    InRule {
        rule: String,
        error: Box<CompileError>,
    },
    /// `error` happened while resolving channel `channel`.
    InChannel {
        channel: String,
        error: Box<CompileError>,
    },
    /// `error` happened while resolving group `group`.
    InGroup {
        group: String,
        error: Box<CompileError>,
    },
}

impl CompileError {
    /// The failure itself, with any rule / channel / group context stripped.
    pub fn cause(&self) -> &CompileError {
        match self {
            CompileError::InRule { error, .. }
            | CompileError::InChannel { error, .. }
            | CompileError::InGroup { error, .. } => error.cause(),
            other => other,
        }
    }
}

impl core::fmt::Display for CompileError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            CompileError::UnknownMarker(m) => write!(f, "unknown marker '{m}'"),
            CompileError::UnknownGroup(g) => write!(f, "unknown group '{g}'"),
            CompileError::DuplicateGroup(g) => write!(f, "group '{g}' declared twice"),
            CompileError::DuplicateRule(r) => write!(f, "rule '{r}' declared twice"),
            CompileError::DuplicateChannel(c) => write!(f, "channel '{c}' declared twice"),
            CompileError::DuplicateWeight { channel, marker } => write!(
                f,
                "channel '{channel}' weights marker '{marker}' more than once"
            ),
            CompileError::BadChannelWeights { channel, sum } => write!(
                f,
                "channel '{channel}' weights sum to {sum:.4}, must sum to 1.0"
            ),
            CompileError::UnknownChannel(c) => write!(f, "alert references unknown channel '{c}'"),
            CompileError::ScoreOutsideChannel => write!(
                f,
                "a score predicate is only valid in a channel's actionable condition"
            ),
            CompileError::NotCategorical { marker, value } => write!(
                f,
                "marker '{marker}' is numeric: '{marker} is {value}' needs a categorical marker \
                 (test a numeric one with high / strong / above N / below N)"
            ),
            CompileError::UnknownValue {
                marker,
                value,
                expected,
            } => write!(
                f,
                "unknown value '{value}' for marker '{marker}': expected one of {}",
                expected.join(", ")
            ),
            CompileError::NotNumeric { marker, test } => write!(
                f,
                "marker '{marker}' is categorical: '{test}' compares a magnitude \
                 (test a value with '{marker} is <value>')"
            ),
            CompileError::CategoricalInGroup { group, marker } => write!(
                f,
                "group '{group}' holds categorical marker '{marker}': 'is high' compares magnitudes"
            ),
            CompileError::CategoricalWeight { channel, marker } => write!(
                f,
                "channel '{channel}' weights categorical marker '{marker}': only a numeric marker \
                 feeds a score"
            ),
            CompileError::MixedGroup {
                group,
                numeric,
                categorical,
            } => write!(
                f,
                "group '{group}' mixes numeric marker '{numeric}' and categorical marker \
                 '{categorical}': a group is tested with 'is high' or with 'is <value>', not both"
            ),
            CompileError::GroupValueSets {
                group,
                first,
                other,
            } => write!(
                f,
                "group '{group}' holds categorical markers '{first}' and '{other}' with different \
                 value sets"
            ),
            CompileError::NumericGroup { group, value } => write!(
                f,
                "group '{group}' holds numeric markers: 'is {value}' needs categorical ones \
                 (test a numeric group with 'is high')"
            ),
            CompileError::GroupNameTaken { what } => {
                write!(f, "the name is already a {what} of the domain")
            }
            CompileError::SelectorNeedsDomain(s) => write!(
                f,
                "selector '{s}' needs a domain declaration: compile the pack against a .domain \
                 (compile_with_domain)"
            ),
            CompileError::UnknownKind { kind, expected } => write!(
                f,
                "unknown kind '{kind}': {}",
                one_of(expected, "the domain declares no kind")
            ),
            CompileError::UnknownKindMarker {
                kind,
                marker,
                expected,
            } => write!(
                f,
                "kind '{kind}' has no marker '{marker}': expected one of {}",
                expected.join(", ")
            ),
            CompileError::MarkerRequired { kind, expected } => write!(
                f,
                "kind '{kind}' has several markers: name one after the selector ({})",
                expected.join(", ")
            ),
            CompileError::UnknownEntity {
                kind,
                entity,
                expected,
            } => write!(
                f,
                "'{entity}' is not an entity of kind '{kind}': {}",
                one_of(expected, "the kind has no entity")
            ),
            CompileError::UnknownAttribute { kind, attribute } => write!(
                f,
                "no entity of kind '{kind}' declares attribute '{attribute}'"
            ),
            CompileError::NoEntityMatches {
                kind,
                attribute,
                value,
                expected,
            } => write!(
                f,
                "no entity of kind '{kind}' has {attribute} '{value}': expected one of {}",
                expected.join(", ")
            ),
            CompileError::NoEntity(kind) => {
                write!(
                    f,
                    "kind '{kind}' has no entity: the selector matches nothing"
                )
            }
            CompileError::FilteredGroup(s) => write!(
                f,
                "selector '{s}' has a filter, which changes from tick to tick: a group names a \
                 fixed slot set (put the filter in the rule instead)"
            ),
            CompileError::InRule { rule, error } => write!(f, "in rule '{rule}': {error}"),
            CompileError::InChannel { channel, error } => {
                write!(f, "in channel '{channel}': {error}")
            }
            CompileError::InGroup { group, error } => write!(f, "in group '{group}': {error}"),
        }
    }
}

impl std::error::Error for CompileError {}

/// `expected one of a, b`, or `empty` when there is nothing to list.
fn one_of(expected: &[String], empty: &str) -> String {
    if expected.is_empty() {
        empty.to_string()
    } else {
        format!("expected one of {}", expected.join(", "))
    }
}

/// Tolerance for the channel weight-sum check.
const WEIGHT_SUM_TOL: f64 = 1e-6;

/// Remembers which NAME bound to which index, by wrapping the domain's registry.
///
/// Resolution is the only place both halves of that pair are in hand: after it, the tree holds
/// indices and the names are gone. Recording here rather than asking the registry for a reverse
/// lookup means EVERY domain gets named provenance for free, with no change to its
/// [`IndicatorRegistry`] impl - and the names are the ones the pack author actually typed.
///
/// Compile-time only: nothing in the evaluation path touches this.
struct Recording<'a> {
    inner: &'a dyn IndicatorRegistry,
    seen: core::cell::RefCell<Vec<(usize, String)>>,
}

impl IndicatorRegistry for Recording<'_> {
    fn marker_index(&self, name: &str) -> Option<usize> {
        let idx = self.inner.marker_index(name)?;
        self.seen.borrow_mut().push((idx, name.to_string()));
        Some(idx)
    }
    fn marker_count(&self) -> usize {
        self.inner.marker_count()
    }
    fn marker_values(&self, idx: usize) -> Option<Vec<&str>> {
        self.inner.marker_values(idx)
    }
    fn domain(&self) -> Option<&DomainSpec> {
        self.inner.domain()
    }
}

/// A group as the resolver keeps it: its member indices, the NAME of its first member (for
/// messages), and its value set if it is categorical. A group holds markers of one type only (see
/// [`group_values`]), so the value set is every member's, and one code tests them all.
struct GroupInfo {
    members: Vec<usize>,
    first: String,
    values: Option<Vec<String>>,
}

type Groups = HashMap<String, GroupInfo>;

/// What a selector expanded to: the matching slots, in slot order, and how a test over them is
/// quantified. `quant` is `None` when the selector names ONE entity (by name, or an attribute only
/// one entity has): then the single slot is tested directly.
struct Selection {
    slots: Vec<usize>,
    /// The slot names (`d1.state`), parallel to `slots`.
    names: Vec<String>,
    /// The entity names (`d1`), parallel to `slots`.
    entities: Vec<String>,
    quant: Option<Quantifier>,
}

/// Expands `sel` against the registry's domain declaration into slot indices.
///
/// The slots are looked up by NAME through `reg` (`d1.state`), so the recording proxy of
/// [`resolve`] learns their names and provenance can say which entity matched. Entities come in
/// declaration order, which is slot order: quantifiers and per-entity edges iterate it.
fn select(reg: &dyn IndicatorRegistry, sel: &Selector) -> Result<Selection, CompileError> {
    let Some(spec) = reg.domain() else {
        return Err(CompileError::SelectorNeedsDomain(sel.to_string()));
    };
    let Some(k) = spec.kind_index(&sel.kind) else {
        return Err(CompileError::UnknownKind {
            kind: sel.kind.clone(),
            expected: spec.kinds.iter().map(|k| k.name.clone()).collect(),
        });
    };
    let kind = &spec.kinds[k];
    let markers = || kind.markers.iter().map(|m| m.name.clone()).collect();
    let m = match &sel.marker {
        Some(name) => kind
            .markers
            .iter()
            .position(|m| m.name == *name)
            .ok_or_else(|| CompileError::UnknownKindMarker {
                kind: kind.name.clone(),
                marker: name.clone(),
                expected: markers(),
            })?,
        None if kind.markers.len() == 1 => 0,
        None => {
            return Err(CompileError::MarkerRequired {
                kind: kind.name.clone(),
                expected: markers(),
            });
        }
    };
    let of_kind: Vec<_> = spec.entities.iter().filter(|e| e.kind == k).collect();
    let (chosen, quant) = match &sel.pick {
        Pick::Any => (of_kind, Some(Quantifier::Any)),
        Pick::All => (of_kind, Some(Quantifier::All)),
        Pick::None => (of_kind, Some(Quantifier::None)),
        Pick::Entity(name) => match of_kind.iter().find(|e| e.name == *name) {
            Some(e) => (vec![*e], None),
            None => {
                return Err(CompileError::UnknownEntity {
                    kind: kind.name.clone(),
                    entity: name.clone(),
                    expected: of_kind.iter().map(|e| e.name.clone()).collect(),
                });
            }
        },
        Pick::Attribute { name, value } => {
            let mut expected: Vec<String> = Vec::new();
            for v in of_kind.iter().filter_map(|e| e.attribute(name)) {
                if !expected.iter().any(|x| x == v) {
                    expected.push(v.to_string());
                }
            }
            if expected.is_empty() {
                return Err(CompileError::UnknownAttribute {
                    kind: kind.name.clone(),
                    attribute: name.clone(),
                });
            }
            let hits: Vec<_> = of_kind
                .into_iter()
                .filter(|e| e.attribute(name) == Some(value.as_str()))
                .collect();
            if hits.is_empty() {
                return Err(CompileError::NoEntityMatches {
                    kind: kind.name.clone(),
                    attribute: name.clone(),
                    value: value.clone(),
                    expected,
                });
            }
            // Several entities sharing the attribute read as `any` (see docs/entities.md).
            let quant = (hits.len() > 1).then_some(Quantifier::Any);
            (hits, quant)
        }
    };
    if chosen.is_empty() {
        return Err(CompileError::NoEntity(kind.name.clone()));
    }
    let marker_name = &kind.markers[m].name;
    let names: Vec<String> = chosen
        .iter()
        .map(|e| format!("{}.{marker_name}", e.name))
        .collect();
    let slots = names
        .iter()
        .map(|n| marker(reg, n))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Selection {
        slots,
        names,
        entities: chosen.iter().map(|e| e.name.clone()).collect(),
        quant,
    })
}

/// A selector with a `where` filter, expanded per entity: for each matched entity `i`, in slot
/// order, its filter `F_i` (the filter's tests on that entity's slots) and its test `T_i` (the
/// selector's test on its slot). `quant` is the selection's: `None` for one entity.
struct Filtered {
    quant: Option<Quantifier>,
    branches: Vec<(Condition<Resolved>, Predicate<Resolved>)>,
}

/// Expands a filtered selector and its test (see [`Filtered`]). The filter is checked like the
/// test: its markers must belong to the kind, `is` needs a categorical marker and a declared
/// value, `high` / `above` a numeric one.
fn filtered(
    reg: &dyn IndicatorRegistry,
    sel: &Selector,
    filter: &Filter,
    test: &Test<Parsed>,
) -> Result<Filtered, CompileError> {
    let s = select(reg, sel)?;
    let test = resolve_test(reg, s.slots[0], &sel.to_string(), test)?;
    // `select` succeeded, so the domain declares the kind.
    let kind = reg
        .domain()
        .and_then(|spec| spec.kind_index(&sel.kind).map(|k| &spec.kinds[k]))
        .ok_or_else(|| CompileError::SelectorNeedsDomain(sel.to_string()))?;
    let branches = s
        .entities
        .iter()
        .zip(&s.slots)
        .map(|(entity, &slot)| {
            let f = filter_condition(reg, kind, sel, entity, filter)?;
            Ok((f, slot_predicate(slot, &test)))
        })
        .collect::<Result<Vec<_>, CompileError>>()?;
    Ok(Filtered {
        quant: s.quant,
        branches,
    })
}

/// The filter `f` on ONE entity: each test on `<entity>.<marker>`. An error names the filter's
/// marker as a selector would (`pilot(any) state`), the way a selector's own test does.
fn filter_condition(
    reg: &dyn IndicatorRegistry,
    kind: &KindDecl,
    sel: &Selector,
    entity: &str,
    f: &Filter,
) -> Result<Condition<Resolved>, CompileError> {
    let each = |items: &[Filter]| {
        items
            .iter()
            .map(|x| filter_condition(reg, kind, sel, entity, x))
            .collect::<Result<Vec<_>, _>>()
    };
    Ok(match f {
        Filter::Test { marker: m, test } => {
            if !kind.markers.iter().any(|k| k.name == *m) {
                return Err(CompileError::UnknownKindMarker {
                    kind: kind.name.clone(),
                    marker: m.clone(),
                    expected: kind.markers.iter().map(|k| k.name.clone()).collect(),
                });
            }
            let slot = marker(reg, &format!("{entity}.{m}"))?;
            let label = Selector {
                kind: sel.kind.clone(),
                pick: sel.pick.clone(),
                marker: Some(m.clone()),
                filter: None,
            };
            let test = resolve_test(reg, slot, &label.to_string(), test)?;
            Condition::Pred(slot_predicate(slot, &test))
        }
        Filter::Not(inner) => {
            Condition::Not(Box::new(filter_condition(reg, kind, sel, entity, inner)?))
        }
        Filter::All(items) => Condition::All(each(items)?),
        Filter::Any(items) => Condition::Any(each(items)?),
    })
}

/// `F_i and T_i`: entity `i` passes the filter and the test.
fn branch((f, t): (Condition<Resolved>, Predicate<Resolved>)) -> Condition<Resolved> {
    Condition::All(vec![f, Condition::Pred(t)])
}

/// The STATE a filtered selector and its test hold as:
///
/// - one entity: `F and T`;
/// - `any`: `OR_i (F_i and T_i)`, marked for provenance ([`Condition::per_entity_any`]);
/// - `all`: `(OR_i F_i) and AND_i (not F_i or T_i)`: every entity passing the filter passes the
///   test, AND at least one entity passes the filter. Not vacuous: like `all` over a set (which
///   needs a member), `pilot(all where state is flying) ...` does not hold while nobody flies
///   (see docs/entities.md, "Filters");
/// - `none`: `not OR_i (F_i and T_i)`, which holds while no entity passes the filter.
fn filtered_state(f: Filtered) -> Condition<Resolved> {
    let Filtered { quant, branches } = f;
    match quant {
        None => branches.into_iter().map(branch).next().unwrap(),
        Some(Quantifier::Any) => {
            Condition::per_entity_any(branches.into_iter().map(branch).collect())
        }
        Some(Quantifier::All) => {
            let mut passes: Vec<_> = branches.iter().map(|(f, _)| f.clone()).collect();
            let some_passes = if passes.len() == 1 {
                passes.remove(0)
            } else {
                Condition::Any(passes)
            };
            let mut items = vec![some_passes];
            items.extend(branches.into_iter().map(|(f, t)| {
                Condition::Any(vec![Condition::Not(Box::new(f)), Condition::Pred(t)])
            }));
            Condition::All(items)
        }
        Some(Quantifier::None) => Condition::Not(Box::new(Condition::Any(
            branches.into_iter().map(branch).collect(),
        ))),
    }
}

/// The test of a selector, checked against the type of its kind's marker (`idx` is any of the
/// matched slots: they share the marker, hence its type and value set). `label` is the selector
/// as written, for the messages.
fn resolve_test(
    reg: &dyn IndicatorRegistry,
    idx: usize,
    label: &str,
    test: &Test<Parsed>,
) -> Result<Test<Resolved>, CompileError> {
    let values = reg.marker_values(idx);
    match (test, values) {
        (Test::Cmp(cmp), None) => Ok(Test::Cmp(*cmp)),
        (Test::Cmp(cmp), Some(_)) => Err(CompileError::NotNumeric {
            marker: label.to_string(),
            test: comparator_text(*cmp),
        }),
        (Test::Is(value), None) => Err(CompileError::NotCategorical {
            marker: label.to_string(),
            value: value.clone(),
        }),
        (Test::Is(value), Some(values)) => match values.iter().position(|v| v == value) {
            Some(code) => Ok(Test::Is(code)),
            None => Err(CompileError::UnknownValue {
                marker: label.to_string(),
                value: value.clone(),
                expected: values.into_iter().map(str::to_string).collect(),
            }),
        },
    }
}

/// A resolved test on ONE slot, as the plain predicate it is (`d1.state is engaged`).
fn slot_predicate(slot: usize, test: &Test<Resolved>) -> Predicate<Resolved> {
    match test {
        Test::Cmp(cmp) => Predicate::Marker {
            marker: slot,
            cmp: *cmp,
        },
        Test::Is(value) => Predicate::Is {
            marker: slot,
            value: *value,
        },
    }
}

/// The value set shared by a group's members, `None` for a numeric group. A group mixing numeric
/// and categorical markers, or categorical markers of different value sets, is refused: no single
/// test (`is high`, `is <value>`) would mean the same thing on every member.
fn group_values(
    reg: &dyn IndicatorRegistry,
    group: &str,
    names: &[String],
    members: &[usize],
) -> Result<Option<Vec<String>>, CompileError> {
    let mut numeric: Option<&String> = None;
    let mut categorical: Option<(&String, Vec<&str>)> = None;
    for (name, &idx) in names.iter().zip(members) {
        match reg.marker_values(idx) {
            None => {
                if let Some((c, _)) = &categorical {
                    return Err(CompileError::MixedGroup {
                        group: group.to_string(),
                        numeric: name.clone(),
                        categorical: (*c).clone(),
                    });
                }
                numeric.get_or_insert(name);
            }
            Some(values) => {
                if let Some(n) = numeric {
                    return Err(CompileError::MixedGroup {
                        group: group.to_string(),
                        numeric: n.clone(),
                        categorical: name.clone(),
                    });
                }
                match &categorical {
                    Some((first, set)) if *set != values => {
                        return Err(CompileError::GroupValueSets {
                            group: group.to_string(),
                            first: (*first).clone(),
                            other: name.clone(),
                        });
                    }
                    Some(_) => {}
                    None => categorical = Some((name, values)),
                }
            }
        }
    }
    Ok(categorical.map(|(_, vs)| vs.into_iter().map(str::to_string).collect()))
}

/// What a `.rules` group name would shadow in `spec`, if anything.
fn domain_name(spec: &DomainSpec, name: &str) -> Option<&'static str> {
    if spec.kind_index(name).is_some() {
        Some("kind")
    } else if spec.entity_index(name).is_some() {
        Some("entity")
    } else if spec.slot_index(name).is_some() {
        Some("slot")
    } else {
        None
    }
}

/// Resolves a parsed program against `reg`. Returns the resolved program or the first error.
pub fn resolve(
    prog: &Program<Parsed>,
    reg: &dyn IndicatorRegistry,
) -> Result<Program<Resolved>, CompileError> {
    // Every marker lookup below funnels through `marker()`, hence through this proxy, so the name
    // table falls out of the resolution that was happening anyway.
    let recording = Recording {
        inner: reg,
        seen: core::cell::RefCell::new(Vec::new()),
    };
    let reg: &dyn IndicatorRegistry = &recording;
    // Build the group table (name -> member indices), erroring on a duplicate name, a name the
    // domain already gives to a kind / entity / slot, an unknown member marker or selector, or a
    // group mixing marker types.
    let mut groups: Groups = HashMap::new();
    let mut declared: Vec<Group> = Vec::with_capacity(prog.groups.len());
    for g in &prog.groups {
        if groups.contains_key(&g.name) {
            return Err(CompileError::DuplicateGroup(g.name.clone()));
        }
        let in_group = |error| CompileError::InGroup {
            group: g.name.clone(),
            error: Box::new(error),
        };
        if let Some(what) = reg.domain().and_then(|spec| domain_name(spec, &g.name)) {
            return Err(in_group(CompileError::GroupNameTaken { what }));
        }
        let (names, members) = match &g.selector {
            Some(sel) if sel.filter.is_some() => {
                return Err(in_group(CompileError::FilteredGroup(sel.to_string())));
            }
            Some(sel) => {
                let s = select(reg, sel).map_err(in_group)?;
                (s.names, s.slots)
            }
            None => {
                let members = g
                    .members
                    .iter()
                    .map(|m| marker(reg, m))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(in_group)?;
                (g.members.clone(), members)
            }
        };
        let values = group_values(reg, &g.name, &names, &members).map_err(in_group)?;
        groups.insert(
            g.name.clone(),
            GroupInfo {
                members,
                first: names[0].clone(),
                values,
            },
        );
        declared.push(Group {
            name: g.name.clone(),
            members: names,
            selector: g.selector.clone(),
        });
    }

    let mut rules: Vec<Rule<Resolved>> = Vec::with_capacity(prog.rules.len());
    for r in &prog.rules {
        if rules.iter().any(|seen| seen.id == r.id) {
            return Err(CompileError::DuplicateRule(r.id.clone()));
        }
        // A rule has no score of its own: `score` predicates belong to channel conditions only.
        let when = resolve_trigger(&r.when, reg, &groups, false).map_err(|error| {
            CompileError::InRule {
                rule: r.id.clone(),
                error: Box::new(error),
            }
        })?;
        rules.push(Rule {
            id: r.id.clone(),
            when,
            then: r.then.clone(),
            hold: r.hold,
            because: r.because.clone(),
        });
    }

    let mut channels: Vec<Channel<Resolved>> = Vec::with_capacity(prog.channels.len());
    for c in &prog.channels {
        if channels.iter().any(|seen| seen.id == c.id) {
            return Err(CompileError::DuplicateChannel(c.id.clone()));
        }
        let in_channel = |error| CompileError::InChannel {
            channel: c.id.clone(),
            error: Box::new(error),
        };
        let mut weights: Vec<(usize, f64)> = Vec::with_capacity(c.weights.len());
        let mut sum = 0.0;
        for (name, w) in &c.weights {
            let idx = marker(reg, name).map_err(in_channel)?;
            if reg.marker_values(idx).is_some() {
                return Err(CompileError::CategoricalWeight {
                    channel: c.id.clone(),
                    marker: name.clone(),
                });
            }
            // By index, not by name, so two names the registry binds to one marker are caught too.
            if weights.iter().any(|(seen, _)| *seen == idx) {
                return Err(CompileError::DuplicateWeight {
                    channel: c.id.clone(),
                    marker: name.clone(),
                });
            }
            weights.push((idx, *w));
            sum += *w;
        }
        if (sum - 1.0).abs() > WEIGHT_SUM_TOL {
            return Err(CompileError::BadChannelWeights {
                channel: c.id.clone(),
                sum,
            });
        }
        channels.push(Channel {
            id: c.id.clone(),
            weights,
            actionable: resolve_condition(&c.actionable, reg, &groups, true).map_err(in_channel)?,
        });
    }

    if let Some(alert) = &prog.alert {
        for ch in &alert.channels {
            if !channels.iter().any(|c| &c.id == ch) {
                return Err(CompileError::UnknownChannel(ch.clone()));
            }
        }
    }

    // The value sets, so provenance names a value instead of its code. Empty for a numeric marker.
    let marker_values = (0..reg.marker_count())
        .map(|idx| {
            reg.marker_values(idx)
                .map(|vs| vs.into_iter().map(str::to_string).collect())
                .unwrap_or_default()
        })
        .collect();
    // Collapse the recorded pairs into a table indexed like a snapshot. A marker the pack never
    // mentioned keeps an empty entry, and provenance falls back to `m{idx}` for it.
    let mut marker_names = vec![String::new(); recording.marker_count()];
    for (idx, name) in recording.seen.into_inner() {
        if let Some(slot) = marker_names.get_mut(idx) {
            *slot = name;
        }
    }

    Ok(Program {
        groups: declared,
        rules,
        channels,
        alert: prog.alert.clone(),
        bonus_cap: prog.bonus_cap,
        timebase: prog.timebase,
        marker_names,
        marker_values,
    })
}

fn marker(reg: &dyn IndicatorRegistry, name: &str) -> Result<usize, CompileError> {
    reg.marker_index(name)
        .ok_or_else(|| CompileError::UnknownMarker(name.to_string()))
}

/// A marker under a MAGNITUDE test (`test`, as written): refused if the marker is categorical.
fn numeric_marker(
    reg: &dyn IndicatorRegistry,
    name: &str,
    test: impl FnOnce() -> String,
) -> Result<usize, CompileError> {
    let idx = marker(reg, name)?;
    if reg.marker_values(idx).is_some() {
        return Err(CompileError::NotNumeric {
            marker: name.to_string(),
            test: test(),
        });
    }
    Ok(idx)
}

/// `<marker> is <value>`: the marker's index and the value's code (its position in the set).
fn categorical_value(
    reg: &dyn IndicatorRegistry,
    name: &str,
    value: &str,
) -> Result<(usize, usize), CompileError> {
    let idx = marker(reg, name)?;
    let Some(values) = reg.marker_values(idx) else {
        return Err(CompileError::NotCategorical {
            marker: name.to_string(),
            value: value.to_string(),
        });
    };
    match values.iter().position(|v| *v == value) {
        Some(code) => Ok((idx, code)),
        None => Err(CompileError::UnknownValue {
            marker: name.to_string(),
            value: value.to_string(),
            expected: values.into_iter().map(str::to_string).collect(),
        }),
    }
}

fn group<'g>(groups: &'g Groups, name: &str) -> Result<&'g GroupInfo, CompileError> {
    groups
        .get(name)
        .ok_or_else(|| CompileError::UnknownGroup(name.to_string()))
}

/// A group under `is high` / `are high`: the magnitude test on a numeric group. On a categorical
/// group it is refused, unless `high` is one of its VALUES: `any of g is high` then reads as the
/// categorical test it spells, as `<marker> is high` does on one marker.
fn high_group(
    groups: &Groups,
    name: &str,
    quant: Quantifier,
    high: fn(Vec<usize>) -> Predicate<Resolved>,
) -> Result<Predicate<Resolved>, CompileError> {
    let g = group(groups, name)?;
    let Some(values) = &g.values else {
        return Ok(high(g.members.clone()));
    };
    match values.iter().position(|v| v == "high") {
        Some(code) => Ok(Predicate::Quantified {
            quant,
            members: g.members.clone(),
            test: Test::Is(code),
        }),
        None => Err(CompileError::CategoricalInGroup {
            group: name.to_string(),
            marker: g.first.clone(),
        }),
    }
}

/// `any of <group> is <value>` (and `all` / `none`): the categorical test on every member.
fn quantified_group(
    groups: &Groups,
    name: &str,
    test: &Test<Parsed>,
) -> Result<(Vec<usize>, Test<Resolved>), CompileError> {
    let g = group(groups, name)?;
    let test = match (test, &g.values) {
        (Test::Cmp(cmp), None) => Test::Cmp(*cmp),
        (Test::Cmp(_), Some(_)) => {
            return Err(CompileError::CategoricalInGroup {
                group: name.to_string(),
                marker: g.first.clone(),
            });
        }
        (Test::Is(value), None) => {
            return Err(CompileError::NumericGroup {
                group: name.to_string(),
                value: value.clone(),
            });
        }
        (Test::Is(value), Some(values)) => match values.iter().position(|v| v == value) {
            Some(code) => Test::Is(code),
            None => {
                return Err(CompileError::UnknownValue {
                    marker: g.first.clone(),
                    value: value.clone(),
                    expected: values.clone(),
                });
            }
        },
    };
    Ok((g.members.clone(), test))
}

/// A comparator as the author wrote it, for an error message.
fn comparator_text(cmp: Comparator) -> String {
    match cmp {
        Comparator::High => "high".to_string(),
        Comparator::Strong => "strong".to_string(),
        Comparator::Above(t) => format!("above {t}"),
        Comparator::Below(t) => format!("below {t}"),
    }
}

/// `score_ok` is whether `score` predicates are allowed here: true only under a channel's
/// `actionable` condition.
fn resolve_condition(
    c: &Condition<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &Groups,
    score_ok: bool,
) -> Result<Condition<Resolved>, CompileError> {
    Ok(match c {
        Condition::All(v) => Condition::All(
            v.iter()
                .map(|c| resolve_condition(c, reg, groups, score_ok))
                .collect::<Result<_, _>>()?,
        ),
        Condition::Any(v) => Condition::Any(
            v.iter()
                .map(|c| resolve_condition(c, reg, groups, score_ok))
                .collect::<Result<_, _>>()?,
        ),
        Condition::Not(inner) => {
            Condition::Not(Box::new(resolve_condition(inner, reg, groups, score_ok)?))
        }
        Condition::Windowed {
            inner,
            span,
            quantifier,
        } => Condition::Windowed {
            inner: Box::new(resolve_condition(inner, reg, groups, score_ok)?),
            span: *span,
            quantifier: *quantifier,
        },
        // A filtered selector is a condition over its entities, not one predicate.
        Condition::Pred(Predicate::Select {
            selector:
                selector @ Selector {
                    filter: Some(filter),
                    ..
                },
            test,
        }) => filtered_state(filtered(reg, selector, filter, test)?),
        Condition::Pred(p) => Condition::Pred(resolve_predicate(p, reg, groups, score_ok)?),
    })
}

/// Resolves a rule's trigger: a level condition, or a Maloya event expression.
fn resolve_trigger(
    t: &Trigger<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &Groups,
    score_ok: bool,
) -> Result<Trigger<Resolved>, CompileError> {
    Ok(match t {
        Trigger::Level(c) => Trigger::Level(resolve_condition(c, reg, groups, score_ok)?),
        Trigger::Event(e) => Trigger::Event(resolve_event(e, reg, groups, score_ok)?),
    })
}

fn resolve_event(
    e: &EventExpr<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &Groups,
    score_ok: bool,
) -> Result<EventExpr<Resolved>, CompileError> {
    let ev = |e: &EventExpr<Parsed>| resolve_event(e, reg, groups, score_ok);
    let st = |s: &StateExpr<Parsed>| resolve_state(s, reg, groups, score_ok);
    Ok(match e {
        EventExpr::Becomes(s) => EventExpr::Becomes(st(s)?),
        EventExpr::BecomesSelected {
            selector:
                selector @ Selector {
                    filter: Some(filter),
                    ..
                },
            test,
            duration,
        } => {
            let f = filtered(reg, selector, filter, test)?;
            let edge = |cond: Condition<Resolved>| {
                EventExpr::Becomes(StateExpr {
                    cond,
                    duration: *duration,
                })
            };
            match f.quant {
                // `any` quantifies the EVENT: the edge of each entity's own `F_i and T_i`, so an
                // entity fires when it starts passing both, whichever of the two changed last,
                // and another entity's change never makes an edge for it.
                Some(Quantifier::Any) => {
                    let mut edges: Vec<_> =
                        f.branches.into_iter().map(|b| edge(branch(b))).collect();
                    if edges.len() == 1 {
                        edges.remove(0)
                    } else {
                        EventExpr::Or(edges)
                    }
                }
                // One entity: its own edge. `all` / `none`: the edge of the quantified state.
                _ => edge(filtered_state(f)),
            }
        }
        EventExpr::BecomesSelected {
            selector,
            test,
            duration,
        } => {
            let sel = select(reg, selector)?;
            let test = resolve_test(reg, sel.slots[0], &selector.to_string(), test)?;
            let edge = |cond: Predicate<Resolved>| {
                EventExpr::Becomes(StateExpr {
                    cond: Condition::Pred(cond),
                    duration: *duration,
                })
            };
            match sel.quant {
                // One entity: its own edge.
                None => edge(slot_predicate(sel.slots[0], &test)),
                // `any` quantifies the EVENT: one edge per entity, in slot order, fired when any
                // one of them has its edge (several on one tick fire once).
                Some(Quantifier::Any) => {
                    let mut edges: Vec<_> = sel
                        .slots
                        .iter()
                        .map(|&slot| edge(slot_predicate(slot, &test)))
                        .collect();
                    if edges.len() == 1 {
                        edges.remove(0)
                    } else {
                        EventExpr::Or(edges)
                    }
                }
                // `all` / `none` quantify the STATE, and `becomes` takes its edge.
                Some(quant) => edge(Predicate::Quantified {
                    quant,
                    members: sel.slots,
                    test,
                }),
            }
        }
        EventExpr::Occurs { event, state, run } => EventExpr::Occurs {
            event: Box::new(ev(event)?),
            state: st(state)?,
            run: *run,
        },
        EventExpr::OccursState {
            first,
            second,
            bound,
        } => EventExpr::OccursState {
            first: st(first)?,
            second: st(second)?,
            bound: *bound,
        },
        EventExpr::During { event, state } => EventExpr::During {
            event: Box::new(ev(event)?),
            state: st(state)?,
        },
        EventExpr::Absent { event, state, run } => EventExpr::Absent {
            event: Box::new(ev(event)?),
            state: st(state)?,
            run: *run,
        },
        EventExpr::Precedes { first, then, bound } => EventExpr::Precedes {
            first: Box::new(ev(first)?),
            then: Box::new(ev(then)?),
            bound: *bound,
        },
        EventExpr::Overlapping {
            first,
            second,
            bound,
        } => EventExpr::Overlapping {
            first: st(first)?,
            second: st(second)?,
            bound: *bound,
        },
        EventExpr::Or(items) => EventExpr::Or(items.iter().map(&ev).collect::<Result<_, _>>()?),
        EventExpr::And(items) => EventExpr::And(items.iter().map(&ev).collect::<Result<_, _>>()?),
    })
}

fn resolve_state(
    s: &StateExpr<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &Groups,
    score_ok: bool,
) -> Result<StateExpr<Resolved>, CompileError> {
    Ok(StateExpr {
        cond: resolve_condition(&s.cond, reg, groups, score_ok)?,
        duration: s.duration,
    })
}

fn resolve_predicate(
    p: &Predicate<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &Groups,
    score_ok: bool,
) -> Result<Predicate<Resolved>, CompileError> {
    Ok(match p {
        Predicate::Marker { marker: m, cmp } => Predicate::Marker {
            marker: numeric_marker(reg, m, || comparator_text(*cmp))?,
            cmp: *cmp,
        },
        Predicate::Is { marker: m, value } => {
            let (marker, value) = categorical_value(reg, m, value)?;
            Predicate::Is { marker, value }
        }
        Predicate::AnyHigh(g) => high_group(groups, g, Quantifier::Any, Predicate::AnyHigh)?,
        Predicate::AllHigh(g) => high_group(groups, g, Quantifier::All, Predicate::AllHigh)?,
        Predicate::NoneHigh(g) => high_group(groups, g, Quantifier::None, Predicate::NoneHigh)?,
        Predicate::Quantified {
            quant,
            members,
            test,
        } => {
            let (members, test) = quantified_group(groups, members, test)?;
            Predicate::Quantified {
                quant: *quant,
                members,
                test,
            }
        }
        // A filtered selector is expanded by `resolve_condition`, this function's only caller.
        Predicate::Select { selector, test } => {
            debug_assert!(
                selector.filter.is_none(),
                "a filtered selector is a condition"
            );
            let sel = select(reg, selector)?;
            let test = resolve_test(reg, sel.slots[0], &selector.to_string(), test)?;
            match sel.quant {
                None => slot_predicate(sel.slots[0], &test),
                Some(quant) => Predicate::Quantified {
                    quant,
                    members: sel.slots,
                    test,
                },
            }
        }
        Predicate::DriftRising => Predicate::DriftRising,
        Predicate::AbovePopQuantile { marker: m, q } => Predicate::AbovePopQuantile {
            marker: numeric_marker(reg, m, || format!("above population quantile {q}"))?,
            q: *q,
        },
        Predicate::ScoreAtLeast(_) | Predicate::ScoreAbovePopQuantile(_) if !score_ok => {
            return Err(CompileError::ScoreOutsideChannel);
        }
        Predicate::ScoreAtLeast(n) => Predicate::ScoreAtLeast(*n),
        Predicate::ScoreAbovePopQuantile(q) => Predicate::ScoreAbovePopQuantile(*q),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    /// A toy two-marker registry: `a` -> 0, `b` -> 1.
    struct Toy;
    impl IndicatorRegistry for Toy {
        fn marker_index(&self, name: &str) -> Option<usize> {
            match name {
                "a" => Some(0),
                "b" => Some(1),
                _ => None,
            }
        }
        fn marker_count(&self) -> usize {
            2
        }
    }

    #[test]
    fn resolves_markers_and_groups() {
        let prog = parse(
            "group g = [a, b]\nrule r:\n  when any of g is high and a above 0.5\n  then add 1 points\n  because \"x\"\n",
        )
        .unwrap();
        let r = resolve(&prog, &Toy).unwrap();
        match &r.rules[0].when {
            Trigger::Level(Condition::All(items)) => {
                assert!(
                    matches!(items[0], Condition::Pred(Predicate::AnyHigh(ref v)) if v == &vec![0, 1])
                );
                assert!(matches!(
                    items[1],
                    Condition::Pred(Predicate::Marker { marker: 0, .. })
                ));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn unknown_marker_is_a_compile_error() {
        let prog =
            parse("rule r:\n  when zzz above 0.5\n  then add 1 points\n  because \"x\"\n").unwrap();
        let err = resolve(&prog, &Toy).unwrap_err();
        assert_eq!(err.cause(), &CompileError::UnknownMarker("zzz".into()));
        // The message names the rule, and still names the marker (tw-ffi's smoke test relies on it).
        assert_eq!(err.to_string(), "in rule 'r': unknown marker 'zzz'");
    }

    #[test]
    fn errors_name_the_channel_or_group_they_happened_in() {
        let prog = parse("group g = [a, zz]\n").unwrap();
        assert_eq!(
            resolve(&prog, &Toy).unwrap_err().to_string(),
            "in group 'g': unknown marker 'zz'"
        );
        let prog =
            parse("channel c:\n  weights { a 0.5, zz 0.5 }\n  actionable when score >= 45\n")
                .unwrap();
        assert_eq!(
            resolve(&prog, &Toy).unwrap_err().to_string(),
            "in channel 'c': unknown marker 'zz'"
        );
    }

    #[test]
    fn duplicate_rule_id_is_a_compile_error() {
        let rule = "rule r:\n  when a above 0.5\n  then add 1 points\n  because \"x\"\n";
        let prog = parse(&format!("{rule}{rule}")).unwrap();
        assert_eq!(
            resolve(&prog, &Toy).err(),
            Some(CompileError::DuplicateRule("r".into()))
        );
    }

    #[test]
    fn duplicate_channel_id_is_a_compile_error() {
        let ch = "channel c:\n  weights { a 0.5, b 0.5 }\n  actionable when score >= 45\n";
        let prog = parse(&format!("{ch}{ch}")).unwrap();
        assert_eq!(
            resolve(&prog, &Toy).err(),
            Some(CompileError::DuplicateChannel("c".into()))
        );
    }

    /// `a 0.5, a 0.5` sums to 1.0, so the sum check alone let it through.
    #[test]
    fn duplicate_weight_is_a_compile_error() {
        let prog = parse("channel c:\n  weights { a 0.5, a 0.5 }\n  actionable when score >= 45\n")
            .unwrap();
        assert_eq!(
            resolve(&prog, &Toy).err(),
            Some(CompileError::DuplicateWeight {
                channel: "c".into(),
                marker: "a".into()
            })
        );
    }

    /// A rule has no score: `score >= 0` would read the context default and always fire. Rejected
    /// wherever it hides in a rule (top level, under a boolean, inside a temporal state).
    #[test]
    fn score_predicate_outside_a_channel_is_a_compile_error() {
        for when in [
            "score >= 0",
            "a above 0.5 and score above population quantile 0.9",
            "becomes score >= 10",
        ] {
            let prog = parse(&format!(
                "rule r:\n  when {when}\n  then add 1 points\n  because \"x\"\n"
            ))
            .unwrap();
            let err = resolve(&prog, &Toy).unwrap_err();
            assert_eq!(err.cause(), &CompileError::ScoreOutsideChannel, "{when}");
            assert!(err.to_string().starts_with("in rule 'r': "), "{err}");
        }
        // ...and still accepted where it means something.
        let prog = parse("channel c:\n  weights { a 0.5, b 0.5 }\n  actionable when score >= 45\n")
            .unwrap();
        assert!(resolve(&prog, &Toy).is_ok());
    }

    /// `a` numeric (0), `state` categorical (1), `hull` numeric (2).
    struct Squad;
    impl IndicatorRegistry for Squad {
        fn marker_index(&self, name: &str) -> Option<usize> {
            ["a", "state", "hull"].iter().position(|m| *m == name)
        }
        fn marker_count(&self) -> usize {
            3
        }
        fn marker_values(&self, idx: usize) -> Option<Vec<&str>> {
            (idx == 1).then(|| vec!["searching", "engaged", "fleeing", "destroyed"])
        }
    }

    fn resolve_when(when: &str) -> Result<Program<Resolved>, CompileError> {
        let src = format!("rule r:\n  when {when}\n  then add 1 points\n  because \"x\"\n");
        resolve(&parse(&src).unwrap(), &Squad)
    }

    #[test]
    fn a_categorical_value_resolves_to_its_code() {
        let p = resolve_when("state is fleeing").unwrap();
        assert!(matches!(
            p.rules[0].when,
            Trigger::Level(Condition::Pred(Predicate::Is {
                marker: 1,
                value: 2
            }))
        ));
        // The value set travels with the program, for provenance; a numeric marker has none.
        assert_eq!(
            p.marker_values[1],
            vec!["searching", "engaged", "fleeing", "destroyed"]
        );
        assert!(p.marker_values[0].is_empty() && p.marker_values[2].is_empty());
        // Inside the temporal layer too.
        let p = resolve_when("becomes state is destroyed").unwrap();
        assert!(matches!(
            &p.rules[0].when,
            Trigger::Event(EventExpr::Becomes(s))
                if matches!(s.cond, Condition::Pred(Predicate::Is { marker: 1, value: 3 }))
        ));
    }

    #[test]
    fn an_unknown_value_lists_the_valid_ones() {
        let err = resolve_when("state is engagd").unwrap_err();
        assert_eq!(
            err.cause(),
            &CompileError::UnknownValue {
                marker: "state".into(),
                value: "engagd".into(),
                expected: vec![
                    "searching".into(),
                    "engaged".into(),
                    "fleeing".into(),
                    "destroyed".into()
                ],
            }
        );
        assert_eq!(
            err.to_string(),
            "in rule 'r': unknown value 'engagd' for marker 'state': \
             expected one of searching, engaged, fleeing, destroyed"
        );
        // Wherever it hides.
        let err = resolve_when("becomes a high during not state is engagd").unwrap_err();
        assert!(
            matches!(err.cause(), CompileError::UnknownValue { .. }),
            "{err}"
        );
    }

    #[test]
    fn is_on_a_numeric_marker_is_a_compile_error() {
        let err = resolve_when("hull is engaged").unwrap_err();
        assert_eq!(
            err.cause(),
            &CompileError::NotCategorical {
                marker: "hull".into(),
                value: "engaged".into()
            }
        );
        assert!(
            err.to_string()
                .starts_with("in rule 'r': marker 'hull' is numeric"),
            "{err}"
        );
        // An unknown marker is still reported as such, not as a type error.
        assert_eq!(
            resolve_when("zz is engaged").unwrap_err().cause(),
            &CompileError::UnknownMarker("zz".into())
        );
    }

    #[test]
    fn a_magnitude_test_on_a_categorical_marker_is_a_compile_error() {
        for (when, test) in [
            ("state high", "high"),
            ("state strong", "strong"),
            ("state above 0.5", "above 0.5"),
            (
                "state above population quantile 0.9",
                "above population quantile 0.9",
            ),
            ("becomes state high", "high"),
        ] {
            let err = resolve_when(when).unwrap_err();
            assert_eq!(
                err.cause(),
                &CompileError::NotNumeric {
                    marker: "state".into(),
                    test: test.into()
                },
                "{when}"
            );
            assert!(err.to_string().starts_with("in rule 'r': "), "{err}");
        }
    }

    #[test]
    fn a_group_with_a_categorical_member_cannot_be_high() {
        for (pred, group) in [
            ("any of g is high", "g"),
            ("all of g are high", "g"),
            ("none of g is high", "g"),
        ] {
            let src = format!(
                "group g = [state]\nrule r:\n  when {pred}\n  then add 1 points\n  because \"x\"\n"
            );
            let err = resolve(&parse(&src).unwrap(), &Squad).unwrap_err();
            assert_eq!(
                err.cause(),
                &CompileError::CategoricalInGroup {
                    group: group.into(),
                    marker: "state".into()
                },
                "{pred}"
            );
            assert_eq!(
                err.to_string(),
                "in rule 'r': group 'g' holds categorical marker 'state': \
                 'is high' compares magnitudes"
            );
        }
        // Declaring a categorical group is not the error; using it with `is high` is. Declaring a
        // group that MIXES numeric and categorical markers is, wherever the categorical one sits.
        assert!(resolve(&parse("group g = [state]\n").unwrap(), &Squad).is_ok());
        for members in ["a, state, hull", "state, a"] {
            let err =
                resolve(&parse(&format!("group g = [{members}]\n")).unwrap(), &Squad).unwrap_err();
            assert!(
                matches!(err.cause(), CompileError::MixedGroup { .. }),
                "{err}"
            );
            assert!(
                err.to_string()
                    .starts_with("in group 'g': group 'g' mixes numeric marker")
            );
        }
        // A numeric group next to it still resolves.
        let src = "group g = [a, hull]\nrule r:\n  when any of g is high and state is engaged\n  then add 1 points\n  because \"x\"\n";
        assert!(resolve(&parse(src).unwrap(), &Squad).is_ok());
    }

    #[test]
    fn categorical_errors_in_a_channel_name_the_channel() {
        let prog =
            parse("channel c:\n  weights { a 0.5, hull 0.5 }\n  actionable when state high\n")
                .unwrap();
        let err = resolve(&prog, &Squad).unwrap_err();
        assert!(
            matches!(err.cause(), CompileError::NotNumeric { .. }),
            "{err}"
        );
        assert!(err.to_string().starts_with("in channel 'c': "), "{err}");
        // A categorical test is a valid actionable condition.
        let prog = parse(
            "channel c:\n  weights { a 0.5, hull 0.5 }\n  actionable when state is engaged\n",
        )
        .unwrap();
        assert!(resolve(&prog, &Squad).is_ok());
        // A code is not a magnitude to weigh into a score.
        let prog =
            parse("channel c:\n  weights { a 0.5, state 0.5 }\n  actionable when score >= 45\n")
                .unwrap();
        assert_eq!(
            resolve(&prog, &Squad).unwrap_err(),
            CompileError::CategoricalWeight {
                channel: "c".into(),
                marker: "state".into()
            }
        );
    }

    // ---- selectors, against a domain declaration -------------------------------------------------

    /// Slots: leader.state 0, leader.hull 1, d1.state 2, d1.hull 3, d2.state 4, d2.hull 5,
    /// d3.state 6, d3.hull 7, p1.detected 8, p2.detected 9, kill-rate 10.
    const FLEET: &str = "\
kind drone:
  marker state is one of [searching, engaged, fleeing, destroyed]
  marker hull smoothed by 0.3
kind presence:
  marker detected is one of [off, on]
kind beacon:
  marker level
entity leader is drone with role command
entity d1 is drone with role scout
entity d2 is drone with role scout
entity d3 is drone
entity p1 is presence with location kitchen
entity p2 is presence with location hall
marker kill-rate
";

    fn fleet() -> crate::DomainSpec {
        crate::parse_domain(FLEET).unwrap()
    }

    fn on_fleet(src: &str) -> Result<Program<Resolved>, CompileError> {
        resolve(&parse(src).unwrap(), &fleet())
    }

    fn fleet_when(when: &str) -> Result<Program<Resolved>, CompileError> {
        on_fleet(&format!(
            "rule r:\n  when {when}\n  then add 1 points\n  because \"x\"\n"
        ))
    }

    /// The level predicate a one-rule pack resolves to.
    fn level_pred(when: &str) -> Predicate<Resolved> {
        match fleet_when(when).unwrap().rules.remove(0).when {
            Trigger::Level(Condition::Pred(p)) => p,
            other => panic!("{when}: expected a single predicate, got {other:?}"),
        }
    }

    fn quantified(p: &Predicate<Resolved>) -> (Quantifier, Vec<usize>, String) {
        match p {
            Predicate::Quantified {
                quant,
                members,
                test,
            } => (*quant, members.clone(), format!("{test:?}")),
            other => panic!("expected a quantified predicate, got {other:?}"),
        }
    }

    #[test]
    fn every_selector_form_resolves_on_a_state() {
        let states = vec![0, 2, 4, 6];
        let hulls = vec![1, 3, 5, 7];
        for (when, quant, members, test) in [
            (
                "drone(any) state is engaged",
                Quantifier::Any,
                &states,
                "Is(1)",
            ),
            (
                "drone(all) state is fleeing",
                Quantifier::All,
                &states,
                "Is(2)",
            ),
            (
                "drone(none) state is destroyed",
                Quantifier::None,
                &states,
                "Is(3)",
            ),
            ("drone(any) hull high", Quantifier::Any, &hulls, "Cmp(High)"),
            (
                "drone(all) hull strong",
                Quantifier::All,
                &hulls,
                "Cmp(Strong)",
            ),
            (
                "drone(none) hull above 0.5",
                Quantifier::None,
                &hulls,
                "Cmp(Above(0.5))",
            ),
            // An attribute several entities share reads as `any`.
            (
                "drone(role scout) state is engaged",
                Quantifier::Any,
                &vec![2, 4],
                "Is(1)",
            ),
            (
                "drone(role scout) hull high",
                Quantifier::Any,
                &vec![3, 5],
                "Cmp(High)",
            ),
            // A one-marker kind may omit its marker, numeric or categorical.
            ("presence(any) is on", Quantifier::Any, &vec![8, 9], "Is(1)"),
            (
                "presence(all) detected is off",
                Quantifier::All,
                &vec![8, 9],
                "Is(0)",
            ),
            ("beacon(any) high", Quantifier::Any, &vec![], "Cmp(High)"),
        ] {
            if members.is_empty() {
                // `beacon` has no entity: a selector matching nothing is an error.
                let err = fleet_when(when).unwrap_err();
                assert_eq!(err.cause(), &CompileError::NoEntity("beacon".into()));
                continue;
            }
            assert_eq!(
                quantified(&level_pred(when)),
                (quant, members.clone(), test.to_string()),
                "{when}"
            );
        }
        // One entity, by name or by an attribute only it has: its slot, as a plain predicate.
        for (when, marker, value) in [
            ("drone(d1) state is engaged", 2, 1),
            ("drone(role command) state is destroyed", 0, 3),
            ("presence(location kitchen) is on", 8, 1),
        ] {
            assert!(
                matches!(level_pred(when), Predicate::Is { marker: m, value: v } if m == marker && v == value),
                "{when}"
            );
        }
        assert!(matches!(
            level_pred("drone(d3) hull above 0.5"),
            Predicate::Marker { marker: 7, cmp: Comparator::Above(t) } if t == 0.5
        ));
        // The slots' names reach the provenance table.
        let p = fleet_when("drone(any) state is engaged").unwrap();
        assert_eq!(p.marker_names[4], "d2.state");
        // A selector inside the boolean and temporal layers.
        assert!(
            fleet_when(
                "not drone(any) state is destroyed and kill-rate high over the last 3 events"
            )
            .is_ok()
        );
        assert!(fleet_when("becomes kill-rate high during drone(all) hull high").is_ok());
    }

    /// The event reading: `any` (or an attribute several entities share) is one edge per entity;
    /// `all` / `none`, and any selector in parentheses, is the edge of the quantified state.
    #[test]
    fn every_selector_form_resolves_on_an_event() {
        let event = |when: &str| match fleet_when(when).unwrap().rules.remove(0).when {
            Trigger::Event(e) => e,
            other => panic!("{when}: expected an event, got {other:?}"),
        };
        let edge_on = |e: &EventExpr<Resolved>| match e {
            EventExpr::Becomes(s) => match &s.cond {
                Condition::Pred(Predicate::Is { marker, .. }) => *marker,
                Condition::Pred(Predicate::Marker { marker, .. }) => *marker,
                other => panic!("expected a one-slot edge, got {other:?}"),
            },
            other => panic!("expected a becomes, got {other:?}"),
        };
        for (when, slots) in [
            ("becomes drone(any) state is destroyed", vec![0, 2, 4, 6]),
            ("becomes drone(role scout) state is engaged", vec![2, 4]),
            ("becomes drone(any) hull above 0.5", vec![1, 3, 5, 7]),
            ("becomes presence(any) is on", vec![8, 9]),
        ] {
            match event(when) {
                EventExpr::Or(items) => {
                    assert_eq!(
                        items.iter().map(edge_on).collect::<Vec<_>>(),
                        slots,
                        "{when}"
                    )
                }
                other => panic!("{when}: expected an or, got {other:?}"),
            }
        }
        // One entity: its own edge.
        assert_eq!(edge_on(&event("becomes drone(d2) state is fleeing")), 4);
        assert_eq!(
            edge_on(&event("becomes drone(role command) state is destroyed")),
            0
        );
        // The quantified state's edge.
        for (when, quant) in [
            ("becomes drone(all) state is engaged", Quantifier::All),
            ("becomes drone(none) state is destroyed", Quantifier::None),
            ("becomes (drone(any) state is destroyed)", Quantifier::Any),
            (
                "becomes (drone(role scout) state is engaged)",
                Quantifier::Any,
            ),
        ] {
            match event(when) {
                EventExpr::Becomes(s) => match &s.cond {
                    Condition::Pred(p) => assert_eq!(quantified(p).0, quant, "{when}"),
                    other => panic!("{when}: {other:?}"),
                },
                other => panic!("{when}: expected a becomes, got {other:?}"),
            }
        }
        // A duration filter goes on each entity's edge.
        match event("becomes drone(any) state is engaged for at least 3 seconds") {
            EventExpr::Or(items) => assert!(items.iter().all(
                |e| matches!(e, EventExpr::Becomes(s) if s.duration == Some(Duration::AtLeast(3)))
            )),
            other => panic!("expected an or, got {other:?}"),
        }
    }

    #[test]
    fn a_selector_needs_a_domain() {
        let err = resolve_when("drone(any) state is engaged").unwrap_err();
        assert_eq!(
            err.cause(),
            &CompileError::SelectorNeedsDomain("drone(any) state".into())
        );
        assert_eq!(
            err.to_string(),
            "in rule 'r': selector 'drone(any) state' needs a domain declaration: compile the \
             pack against a .domain (compile_with_domain)"
        );
        let err = resolve(
            &parse("group g = drone(role command) hull\n").unwrap(),
            &Squad,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .starts_with("in group 'g': selector 'drone(role command) hull' needs a domain"),
            "{err}"
        );
        let err = resolve_when("becomes drone(any) state is engaged").unwrap_err();
        assert!(
            matches!(err.cause(), CompileError::SelectorNeedsDomain(_)),
            "{err}"
        );
    }

    #[test]
    fn selector_errors_name_what_is_wrong_and_where() {
        for (when, message) in [
            (
                "dron(any) state is engaged",
                "unknown kind 'dron': expected one of drone, presence, beacon",
            ),
            (
                "drone(any) status is engaged",
                "kind 'drone' has no marker 'status': expected one of state, hull",
            ),
            (
                "drone(any) is engaged",
                "kind 'drone' has several markers: name one after the selector (state, hull)",
            ),
            (
                "drone(p1) state is engaged",
                "'p1' is not an entity of kind 'drone': expected one of leader, d1, d2, d3",
            ),
            (
                "drone(d9) state is engaged",
                "'d9' is not an entity of kind 'drone'",
            ),
            (
                "drone(location kitchen) state is engaged",
                "no entity of kind 'drone' declares attribute 'location'",
            ),
            (
                "drone(role pilot) state is engaged",
                "no entity of kind 'drone' has role 'pilot': expected one of command, scout",
            ),
            (
                "drone(any) state is engagd",
                "unknown value 'engagd' for marker 'drone(any) state': expected one of \
                 searching, engaged, fleeing, destroyed",
            ),
            (
                "drone(all) state high",
                "marker 'drone(all) state' is categorical: 'high' compares a magnitude",
            ),
            (
                "presence(any) above 0.5",
                "marker 'presence(any)' is categorical: 'above 0.5'",
            ),
            (
                "drone(d1) hull is engaged",
                "marker 'drone(d1) hull' is numeric",
            ),
            (
                "beacon(any) high",
                "kind 'beacon' has no entity: the selector matches nothing",
            ),
            // In the temporal layer too.
            (
                "becomes drone(any) state is engagd",
                "unknown value 'engagd' for marker 'drone(any) state'",
            ),
            (
                "becomes kill-rate high during dron(all) hull high",
                "unknown kind 'dron'",
            ),
        ] {
            let err = fleet_when(when).unwrap_err().to_string();
            assert!(
                err.starts_with(&format!("in rule 'r': {message}")),
                "{when}: {err}"
            );
        }
        // A kind's marker alone is still not a slot.
        assert_eq!(
            fleet_when("state is engaged").unwrap_err().cause(),
            &CompileError::UnknownMarker("state".into())
        );
        // A selector error in a group names the group.
        let err = on_fleet("group g = drone(role pilot) hull\n").unwrap_err();
        assert!(
            err.to_string()
                .starts_with("in group 'g': no entity of kind 'drone' has role"),
            "{err}"
        );
    }

    #[test]
    fn a_group_cannot_take_a_name_of_the_domain() {
        for (name, what) in [
            ("drone", "kind"),
            ("d1", "entity"),
            ("kill-rate", "slot"),
            ("d1.state", "slot"),
        ] {
            let err = on_fleet(&format!("group {name} = [kill-rate]\n")).unwrap_err();
            assert_eq!(
                err.cause(),
                &CompileError::GroupNameTaken { what },
                "{name}"
            );
            assert_eq!(
                err.to_string(),
                format!("in group '{name}': the name is already a {what} of the domain")
            );
        }
        // Without a domain, nothing to collide with.
        assert!(resolve(&parse("group drone = [a]\n").unwrap(), &Squad).is_ok());
    }

    #[test]
    fn groups_from_selectors() {
        let src = "\
group hulls = drone(any) hull
group states = drone(all) state
group scouts = drone(role scout) state
group lead = drone(leader) hull
group rooms = presence(any)
rule a:
  when any of hulls is high
  then add 1 points
  because \"x\"
rule b:
  when all of states are engaged and none of scouts is destroyed
  then add 1 points
  because \"x\"
rule c:
  when any of rooms is on or any of lead is high
  then add 1 points
  because \"x\"
";
        let p = on_fleet(src).unwrap();
        // The resolved groups list their slots by name, in slot order.
        let members: Vec<(&str, Vec<&str>)> = p
            .groups
            .iter()
            .map(|g| {
                (
                    g.name.as_str(),
                    g.members.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            members,
            [
                (
                    "hulls",
                    vec!["leader.hull", "d1.hull", "d2.hull", "d3.hull"]
                ),
                (
                    "states",
                    vec!["leader.state", "d1.state", "d2.state", "d3.state"]
                ),
                ("scouts", vec!["d1.state", "d2.state"]),
                ("lead", vec!["leader.hull"]),
                ("rooms", vec!["p1.detected", "p2.detected"]),
            ]
        );
        assert!(matches!(
            &p.rules[0].when,
            Trigger::Level(Condition::Pred(Predicate::AnyHigh(m))) if *m == vec![1, 3, 5, 7]
        ));
        match &p.rules[1].when {
            Trigger::Level(Condition::All(items)) => {
                let Condition::Pred(all) = &items[0] else {
                    panic!("{items:?}")
                };
                let Condition::Pred(none) = &items[1] else {
                    panic!("{items:?}")
                };
                assert_eq!(
                    quantified(all),
                    (Quantifier::All, vec![0, 2, 4, 6], "Is(1)".into())
                );
                assert_eq!(
                    quantified(none),
                    (Quantifier::None, vec![2, 4], "Is(3)".into())
                );
            }
            other => panic!("{other:?}"),
        }
        // A group from a selector refuses `none` at parse time (it would name no slot).
        assert!(parse("group g = drone(none) hull\n").is_err());
    }

    #[test]
    fn group_tests_must_fit_the_group_type() {
        let rule = |when: &str| {
            format!(
                "group hulls = drone(any) hull\ngroup states = drone(any) state\n\
                 rule r:\n  when {when}\n  then add 1 points\n  because \"x\"\n"
            )
        };
        let err = |when: &str| on_fleet(&rule(when)).unwrap_err();
        assert_eq!(
            err("any of hulls is engaged").to_string(),
            "in rule 'r': group 'hulls' holds numeric markers: 'is engaged' needs categorical \
             ones (test a numeric group with 'is high')"
        );
        assert_eq!(
            err("all of states are engagd").cause(),
            &CompileError::UnknownValue {
                marker: "leader.state".into(),
                value: "engagd".into(),
                expected: vec![
                    "searching".into(),
                    "engaged".into(),
                    "fleeing".into(),
                    "destroyed".into()
                ],
            }
        );
        assert!(matches!(
            err("any of states is high").cause(),
            CompileError::CategoricalInGroup { .. }
        ));
        // Markers of different value sets cannot share a group.
        let e = on_fleet("group g = [d1.state, p1.detected]\n").unwrap_err();
        assert_eq!(
            e.to_string(),
            "in group 'g': group 'g' holds categorical markers 'd1.state' and 'p1.detected' \
             with different value sets"
        );
        // A group of one categorical kind is fine as a list too.
        assert!(on_fleet("group g = [d1.state, d3.state]\n").is_ok());
    }

    /// A categorical value literally called `high` is reachable through a group quantifier: on a
    /// categorical group `is high` is the value, as on one marker.
    #[test]
    fn a_value_named_high_is_a_value_on_a_categorical_group() {
        let spec = crate::parse_domain(
            "kind gauge:\n  marker band is one of [low, high]\nentity g1 is gauge\nentity g2 is gauge\n",
        )
        .unwrap();
        let src = "group bands = gauge(any)\nrule r:\n  when any of bands is high\n  then add 1 points\n  because \"x\"\n";
        let p = resolve(&parse(src).unwrap(), &spec).unwrap();
        match &p.rules[0].when {
            Trigger::Level(Condition::Pred(q)) => {
                assert_eq!(quantified(q), (Quantifier::Any, vec![0, 1], "Is(1)".into()))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn channel_weights_must_sum_to_one() {
        let prog = parse("channel c:\n  weights { a 0.6, b 0.3 }\n  actionable when score >= 45\n")
            .unwrap();
        match resolve(&prog, &Toy) {
            Err(CompileError::BadChannelWeights { channel, sum }) => {
                assert_eq!(channel, "c");
                assert!((sum - 0.9).abs() < 1e-9);
            }
            other => panic!("expected weight-sum error, got {other:?}"),
        }
    }
}
