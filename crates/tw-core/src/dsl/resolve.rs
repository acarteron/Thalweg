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
#[derive(Clone, Debug, PartialEq)]
pub enum CompileError {
    UnknownMarker(String),
    UnknownGroup(String),
    DuplicateGroup(String),
    /// A channel's weights did not sum to 1.0 (within tolerance).
    BadChannelWeights {
        channel: String,
        sum: f64,
    },
    /// An alert referenced a channel that was never declared.
    UnknownChannel(String),
}

impl core::fmt::Display for CompileError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            CompileError::UnknownMarker(m) => write!(f, "unknown marker '{m}'"),
            CompileError::UnknownGroup(g) => write!(f, "unknown group '{g}'"),
            CompileError::DuplicateGroup(g) => write!(f, "group '{g}' declared twice"),
            CompileError::BadChannelWeights { channel, sum } => write!(
                f,
                "channel '{channel}' weights sum to {sum:.4}, must sum to 1.0"
            ),
            CompileError::UnknownChannel(c) => write!(f, "alert references unknown channel '{c}'"),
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
        let mut members = Vec::with_capacity(g.members.len());
        for m in &g.members {
            members.push(marker(reg, m)?);
        }
        groups.insert(g.name.clone(), members);
    }

    let rules = prog
        .rules
        .iter()
        .map(|r| {
            Ok(Rule {
                id: r.id.clone(),
                when: resolve_trigger(&r.when, reg, &groups)?,
                then: r.then.clone(),
                because: r.because.clone(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    let channels = prog
        .channels
        .iter()
        .map(|c| {
            let mut weights = Vec::with_capacity(c.weights.len());
            let mut sum = 0.0;
            for (name, w) in &c.weights {
                weights.push((marker(reg, name)?, *w));
                sum += *w;
            }
            if (sum - 1.0).abs() > WEIGHT_SUM_TOL {
                return Err(CompileError::BadChannelWeights {
                    channel: c.id.clone(),
                    sum,
                });
            }
            Ok(Channel {
                id: c.id.clone(),
                weights,
                actionable: resolve_condition(&c.actionable, reg, &groups)?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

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

fn resolve_condition(
    c: &Condition<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &HashMap<String, Vec<usize>>,
) -> Result<Condition<Resolved>, CompileError> {
    Ok(match c {
        Condition::All(v) => Condition::All(
            v.iter()
                .map(|c| resolve_condition(c, reg, groups))
                .collect::<Result<_, _>>()?,
        ),
        Condition::Any(v) => Condition::Any(
            v.iter()
                .map(|c| resolve_condition(c, reg, groups))
                .collect::<Result<_, _>>()?,
        ),
        Condition::Not(inner) => Condition::Not(Box::new(resolve_condition(inner, reg, groups)?)),
        Condition::Windowed {
            inner,
            span,
            quantifier,
        } => Condition::Windowed {
            inner: Box::new(resolve_condition(inner, reg, groups)?),
            span: *span,
            quantifier: *quantifier,
        },
        Condition::Pred(p) => Condition::Pred(resolve_predicate(p, reg, groups)?),
    })
}

/// Resolves a rule's trigger: a level condition, or a Maloya event expression.
fn resolve_trigger(
    t: &Trigger<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &HashMap<String, Vec<usize>>,
) -> Result<Trigger<Resolved>, CompileError> {
    Ok(match t {
        Trigger::Level(c) => Trigger::Level(resolve_condition(c, reg, groups)?),
        Trigger::Event(e) => Trigger::Event(resolve_event(e, reg, groups)?),
    })
}

fn resolve_event(
    e: &EventExpr<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &HashMap<String, Vec<usize>>,
) -> Result<EventExpr<Resolved>, CompileError> {
    let ev = |e: &EventExpr<Parsed>| resolve_event(e, reg, groups);
    let st = |s: &StateExpr<Parsed>| resolve_state(s, reg, groups);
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
) -> Result<StateExpr<Resolved>, CompileError> {
    Ok(StateExpr {
        cond: resolve_condition(&s.cond, reg, groups)?,
        duration: s.duration,
    })
}

fn resolve_predicate(
    p: &Predicate<Parsed>,
    reg: &dyn IndicatorRegistry,
    groups: &HashMap<String, Vec<usize>>,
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
        assert_eq!(
            resolve(&prog, &Toy).err(),
            Some(CompileError::UnknownMarker("zzz".into()))
        );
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
