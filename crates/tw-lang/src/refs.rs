//! Which markers a resolved rule reads. Provenance uses it: when a rule that read a COMPUTED
//! marker fires, the domain can print the marker's formula and value next to the witness, so an
//! explanation never stops at a name nobody can see the derivation of.
//!
//! A read-only walk of the resolved AST, in a module of its own so the evaluator stays untouched.

use super::ast::{Condition, EventExpr, Predicate, Resolved, StateExpr, Trigger};

/// The marker indices a trigger reads, each once, in reading order.
pub fn trigger_markers(t: &Trigger<Resolved>) -> Vec<usize> {
    let mut out = Vec::new();
    match t {
        Trigger::Level(c) => condition_markers(c, &mut out),
        Trigger::Event(e) => event_markers(e, &mut out),
    }
    out
}

fn push(out: &mut Vec<usize>, m: usize) {
    if !out.contains(&m) {
        out.push(m);
    }
}

fn condition_markers(c: &Condition<Resolved>, out: &mut Vec<usize>) {
    match c {
        Condition::All(v) | Condition::Any(v) => v.iter().for_each(|c| condition_markers(c, out)),
        Condition::Not(inner) => condition_markers(inner, out),
        Condition::Windowed { inner, .. } => condition_markers(inner, out),
        Condition::Pred(p) => match p {
            Predicate::Marker { marker, .. }
            | Predicate::Is { marker, .. }
            | Predicate::AbovePopQuantile { marker, .. } => push(out, *marker),
            Predicate::AnyHigh(g) | Predicate::AllHigh(g) | Predicate::NoneHigh(g) => {
                g.iter().for_each(|m| push(out, *m));
            }
            Predicate::Quantified { members, .. } => members.iter().for_each(|m| push(out, *m)),
            Predicate::Select { selector, .. } => match *selector {},
            Predicate::DriftRising
            | Predicate::ScoreAtLeast(_)
            | Predicate::ScoreAbovePopQuantile(_) => {}
        },
    }
}

fn state_markers(s: &StateExpr<Resolved>, out: &mut Vec<usize>) {
    condition_markers(&s.cond, out);
}

fn event_markers(e: &EventExpr<Resolved>, out: &mut Vec<usize>) {
    match e {
        EventExpr::Becomes(s) => state_markers(s, out),
        EventExpr::BecomesSelected { selector, .. } => match *selector {},
        EventExpr::Occurs { event, state }
        | EventExpr::During { event, state }
        | EventExpr::Absent { event, state } => {
            event_markers(event, out);
            state_markers(state, out);
        }
        EventExpr::OccursState { first, second, .. }
        | EventExpr::Overlapping { first, second, .. } => {
            state_markers(first, out);
            state_markers(second, out);
        }
        EventExpr::Precedes { first, then, .. } => {
            event_markers(first, out);
            event_markers(then, out);
        }
        EventExpr::Or(items) | EventExpr::And(items) => {
            items.iter().for_each(|e| event_markers(e, out));
        }
    }
}
