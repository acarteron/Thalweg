//! Name resolution: binds the parser's textual names to indices against a domain's indicator
//! registry, inlines groups to their member indices, and validates channel weights. An unknown
//! marker or group name is a COMPILE ERROR, not a silent miss. Output is a [`Program<Resolved>`]
//! the evaluator can walk without further lookups.

use super::ast::*;
use std::collections::HashMap;

/// The domain's contract for the resolver: map a marker NAME (kebab, as written in the DSL) to
/// its stable index, and report how many markers exist. Each domain implements this over its
/// own indicator set (e.g. `rapid-losses` -> `Indicator::Losses.idx()`).
pub trait IndicatorRegistry {
    /// The index of `name`, or `None` if the domain has no such marker.
    fn marker_index(&self, name: &str) -> Option<usize>;
    /// The number of markers (the width of an indicator vector / a snapshot).
    fn marker_count(&self) -> usize;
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
            CompileError::InRule { rule, error } => write!(f, "in rule '{rule}': {error}"),
            CompileError::InChannel { channel, error } => {
                write!(f, "in channel '{channel}': {error}")
            }
            CompileError::InGroup { group, error } => write!(f, "in group '{group}': {error}"),
        }
    }
}

impl std::error::Error for CompileError {}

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
    // Build the group table (name -> member indices), erroring on a duplicate name or an
    // unknown member marker.
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for g in &prog.groups {
        if groups.contains_key(&g.name) {
            return Err(CompileError::DuplicateGroup(g.name.clone()));
        }
        let members = g
            .members
            .iter()
            .map(|m| marker(reg, m))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| CompileError::InGroup {
                group: g.name.clone(),
                error: Box::new(error),
            })?;
        groups.insert(g.name.clone(), members);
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

    // Collapse the recorded pairs into a table indexed like a snapshot. A marker the pack never
    // mentioned keeps an empty entry, and provenance falls back to `m{idx}` for it.
    let mut marker_names = vec![String::new(); recording.marker_count()];
    for (idx, name) in recording.seen.into_inner() {
        if let Some(slot) = marker_names.get_mut(idx) {
            *slot = name;
        }
    }

    Ok(Program {
        groups: prog.groups.clone(),
        rules,
        channels,
        alert: prog.alert.clone(),
        bonus_cap: prog.bonus_cap,
        timebase: prog.timebase,
        marker_names,
    })
}

fn marker(reg: &dyn IndicatorRegistry, name: &str) -> Result<usize, CompileError> {
    reg.marker_index(name)
        .ok_or_else(|| CompileError::UnknownMarker(name.to_string()))
}

fn group(groups: &HashMap<String, Vec<usize>>, name: &str) -> Result<Vec<usize>, CompileError> {
    groups
        .get(name)
        .cloned()
        .ok_or_else(|| CompileError::UnknownGroup(name.to_string()))
}

/// `score_ok` is whether `score` predicates are allowed here: true only under a channel's
/// `actionable` condition.
fn resolve_condition(
    c: &Condition<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &HashMap<String, Vec<usize>>,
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
        Condition::Pred(p) => Condition::Pred(resolve_predicate(p, reg, groups, score_ok)?),
    })
}

/// Resolves a rule's trigger: a level condition, or a Maloya event expression.
fn resolve_trigger(
    t: &Trigger<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &HashMap<String, Vec<usize>>,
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
    groups: &HashMap<String, Vec<usize>>,
    score_ok: bool,
) -> Result<EventExpr<Resolved>, CompileError> {
    let ev = |e: &EventExpr<Parsed>| resolve_event(e, reg, groups, score_ok);
    let st = |s: &StateExpr<Parsed>| resolve_state(s, reg, groups, score_ok);
    Ok(match e {
        EventExpr::Becomes(s) => EventExpr::Becomes(st(s)?),
        EventExpr::Occurs { event, state } => EventExpr::Occurs {
            event: Box::new(ev(event)?),
            state: st(state)?,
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
        EventExpr::Absent { event, state } => EventExpr::Absent {
            event: Box::new(ev(event)?),
            state: st(state)?,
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
    groups: &HashMap<String, Vec<usize>>,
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
    groups: &HashMap<String, Vec<usize>>,
    score_ok: bool,
) -> Result<Predicate<Resolved>, CompileError> {
    Ok(match p {
        Predicate::Marker { marker: m, cmp } => Predicate::Marker {
            marker: marker(reg, m)?,
            cmp: *cmp,
        },
        Predicate::AnyHigh(g) => Predicate::AnyHigh(group(groups, g)?),
        Predicate::AllHigh(g) => Predicate::AllHigh(group(groups, g)?),
        Predicate::NoneHigh(g) => Predicate::NoneHigh(group(groups, g)?),
        Predicate::DriftRising => Predicate::DriftRising,
        Predicate::AbovePopQuantile { marker: m, q } => Predicate::AbovePopQuantile {
            marker: marker(reg, m)?,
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
    use crate::dsl::parser::parse;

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
