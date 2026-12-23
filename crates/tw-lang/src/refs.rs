//! Which markers a resolved rule reads. Provenance uses it: when a rule that read a COMPUTED
//! marker fires, the domain can print the marker's formula and value next to the witness, so an
//! explanation never stops at a name nobody can see the derivation of.
//!
//! A read-only walk of the resolved AST, in a module of its own so the evaluator stays untouched.

use super::ast::{Condition, EventExpr, Predicate, Resolved, Trigger};

/// The marker indices a trigger reads, each once, in reading order.
pub fn trigger_markers(t: &Trigger<Resolved>) -> Vec<usize> {
    let mut out = Vec::new();
    each_predicate(t, &mut |p| predicate_markers(p, &mut out));
    out
}

/// Does the trigger test a marker or the score against a population quantile?
pub fn reads_population_quantile(t: &Trigger<Resolved>) -> bool {
    let mut found = false;
    each_predicate(t, &mut |p| {
        found |= matches!(
            p,
            Predicate::AbovePopQuantile { .. } | Predicate::ScoreAbovePopQuantile(_)
        );
    });
    found
}

/// Visits every predicate of a trigger, in reading order.
fn each_predicate(t: &Trigger<Resolved>, visit: &mut dyn FnMut(&Predicate<Resolved>)) {
    match t {
        Trigger::Level(c) => in_condition(c, visit),
        Trigger::Event(e) => in_event(e, visit),
    }
}

fn push(out: &mut Vec<usize>, m: usize) {
    if !out.contains(&m) {
        out.push(m);
    }
}

fn predicate_markers(p: &Predicate<Resolved>, out: &mut Vec<usize>) {
    match p {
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
    }
}

fn in_condition(c: &Condition<Resolved>, visit: &mut dyn FnMut(&Predicate<Resolved>)) {
    match c {
        Condition::All(v) | Condition::Any(v) => v.iter().for_each(|c| in_condition(c, visit)),
        Condition::Not(inner) | Condition::Windowed { inner, .. } => in_condition(inner, visit),
        Condition::Pred(p) => visit(p),
    }
}

fn in_event(e: &EventExpr<Resolved>, visit: &mut dyn FnMut(&Predicate<Resolved>)) {
    match e {
        EventExpr::Becomes(s) => in_condition(&s.cond, visit),
        EventExpr::BecomesSelected { selector, .. } => match *selector {},
        EventExpr::Occurs { event, state, .. }
        | EventExpr::During { event, state }
        | EventExpr::Absent { event, state, .. } => {
            in_event(event, visit);
            in_condition(&state.cond, visit);
        }
        EventExpr::OccursState { first, second, .. }
        | EventExpr::Overlapping { first, second, .. } => {
            in_condition(&first.cond, visit);
            in_condition(&second.cond, visit);
        }
        EventExpr::Precedes { first, then, .. } => {
            in_event(first, visit);
            in_event(then, visit);
        }
        EventExpr::Or(items) | EventExpr::And(items) => {
            items.iter().for_each(|e| in_event(e, visit));
        }
    }
}
