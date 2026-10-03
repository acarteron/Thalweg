//! tw-demo: the public demonstration on SYNTHETIC trajectories. Two layers:
//!   1. A rich, domain-specific narrative for the gambling synthetic profiles (lead vs the
//!      incident, the drift signal, the message and the top contributions).
//!   2. The domain-PARAMETRIC harness (`tw_eval::evaluate`) that runs ANY `Domain` and reports
//!      a confusion matrix, median lead and an operating point under a false-positive budget.
//!      It is driven here for BOTH the gambling and the fraud domains.
//!
//! The engine is pure, so this replay runs the same logic as a production stream and as the
//! private study runners (`tw-studies`); only the data differs. No real data here: real
//! datasets, the validation numbers and the validated rule packs live in `tw-studies`.

use tw_connectors::synthetic::Profile;
use tw_connectors::{EventSource, SyntheticSource};
use tw_core::{Engine, level_label};
use tw_eval::print_metrics;
use tw_fraud::{Fraud, Transaction};
use tw_gambling::event::PlayerEvent;
use tw_gambling::{Assessment, Gambling};

/// Layer 1: the gambling narrative (domain-specific explainability).
fn narrate(profile: Profile) {
    let events = SyntheticSource(profile).into_events();
    let mut engine = Engine::new(Gambling::new());

    let mut assessments: Vec<Assessment> = Vec::new();
    for ev in events {
        // One assessment per calendar day: a day without events comes as a gap day.
        if let Some(a) = engine.ingest(ev) {
            assessments.extend(a.into_days());
        }
    }
    if let Some(a) = engine.flush("demo") {
        assessments.push(a);
    }

    println!("\n------------------------------------------------------------------");
    println!("Profile: {}", profile.label());
    println!("------------------------------------------------------------------");

    print!("drift  ");
    for a in assessments.iter().step_by(7) {
        print!("{:>3.0}|", a.score);
    }
    println!();
    print!("expos  ");
    for a in assessments.iter().step_by(7) {
        print!("{:>3.0}|", a.exposure);
    }
    println!();

    let first_flag = engine.state("demo").and_then(|s| s.first_flag_day);
    let incident = engine.state("demo").and_then(|s| s.intervention_day);
    let last = assessments.last().expect("at least one assessment");

    match (first_flag, incident) {
        (Some(f), Some(i)) => println!(
            "First actionable signal: day {} | incident: day {} | lead: {} days",
            f,
            i,
            i - f
        ),
        (Some(f), None) => println!("First actionable signal: day {} | no incident", f),
        (None, _) => println!("No actionable signal. Continued monitoring, no all-clear."),
    }

    println!(
        "Last day: score {:.0} ({})",
        last.score,
        level_label(last.level)
    );
    // The steps from the indicators to the score, so the figure above can be checked by hand:
    // base (the weighted indicator sum, 0..1) times 100, plus the rule bonus, smoothed, times the
    // post-smoothing factor (the corroboration gate).
    println!(
        "Score  : base {:.0} + bonus {:.0} -> smoothed {:.1} x {:.2} = {:.1}{}",
        last.base * 100.0,
        last.bonus,
        last.smoothed,
        last.factor,
        last.score,
        if last.clipped { " (clamped)" } else { "" }
    );
    if let Some(d) = last.drift_day {
        println!("Drift (Page-Hinkley) detected on day {}", d);
    }
    println!("Message: {}", last.message.headline);
    if let Some(h) = last.message.help {
        println!("Help   : {}", h);
    }
    // Each indicator's value (0..1) and what it weighs in the base: `value x weight`.
    print!("Why    : ");
    let top: Vec<String> = last
        .top_contributions()
        .into_iter()
        .take(3)
        .map(|c| format!("{} {:.2} x {:.2}", c.indicator.label(), c.value, c.weight))
        .collect();
    println!("{}", top.join(" \u{b7} "));
}

/// The gambling profiles the metrics run over, one subject each.
const GAMBLING_PROFILES: [Profile; 3] = [
    Profile::StableRecreational,
    Profile::ChasingAfterLoss,
    Profile::ProgressiveEscalation,
];

/// Cards in the synthetic fraud population: steady legitimate ones and compromised ones.
const LEGIT_CARDS: usize = 8;
const FRAUD_CARDS: usize = 4;

/// The three gambling profiles as three distinct subjects in one stream.
fn gambling_population() -> Vec<PlayerEvent> {
    let mut out = Vec::new();
    for p in GAMBLING_PROFILES {
        let id = p.label().replace(' ', "_");
        for mut e in SyntheticSource(p).into_events() {
            e.account = id.clone();
            out.push(e);
        }
    }
    out.sort_by_key(|e| e.ts);
    out
}

/// A small fraud population: several steady legitimate cards and a few compromised ones,
/// each a distinct subject. (Real PaySim / Sparkov data is the meaningful test, in
/// `tw-studies`; this only sanity-checks the harness over many subjects.)
fn fraud_population() -> Vec<Transaction> {
    use tw_fraud::synthetic::{Profile as F, generate};
    let mut out = Vec::new();
    for i in 0..LEGIT_CARDS {
        for mut e in generate(F::Legit) {
            e.card = format!("legit_{i:02}");
            out.push(e);
        }
    }
    for i in 0..FRAUD_CARDS {
        for mut e in generate(F::Fraud) {
            e.card = format!("fraud_{i:02}");
            out.push(e);
        }
    }
    out.sort_by_key(|e| e.ts);
    out
}

fn main() {
    println!("tw-demo: demonstration on synthetic trajectories");
    println!("(synthetic data; validates the logic, not the clinical relevance)");

    println!("\n=== Gambling: per-profile narrative =============================");
    narrate(Profile::StableRecreational);
    narrate(Profile::ChasingAfterLoss);
    narrate(Profile::ProgressiveEscalation);

    println!("\n=== Domain-parametric metrics (one harness, two domains) ========");
    let g = tw_eval::evaluate(Gambling::new(), gambling_population());
    print_metrics(
        &format!("Gambling (synthetic, {} subjects)", GAMBLING_PROFILES.len()),
        &g,
        "days",
        1.0,
    );
    let f = tw_eval::evaluate(Fraud::new(), fraud_population());
    print_metrics(
        &format!("Fraud (synthetic, {} subjects)", LEGIT_CARDS + FRAUD_CARDS),
        &f,
        "hours",
        1.0 / 3600.0,
    );

    println!(
        "\n(real datasets, the validation numbers and the validated rule packs live in the\n private tw-studies crate; this demo is synthetic only)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// First actionable day and incident day for one synthetic profile, as `narrate` reads them.
    fn flag_and_incident(profile: Profile) -> (Option<i64>, Option<i64>) {
        let mut engine = Engine::new(Gambling::new());
        for ev in SyntheticSource(profile).into_events() {
            engine.ingest(ev);
        }
        engine.flush("demo");
        let st = engine.state("demo");
        (
            st.and_then(|s| s.first_flag_day),
            st.and_then(|s| s.intervention_day),
        )
    }

    /// Locks the demo narrative: the stable player is never flagged, and the chasing and
    /// escalation profiles are flagged ahead of their incident with the lead the demo prints.
    #[test]
    fn narrative_flags_and_lead_days() {
        assert_eq!(flag_and_incident(Profile::StableRecreational).0, None);
        assert_eq!(
            flag_and_incident(Profile::ChasingAfterLoss),
            (Some(52), Some(63)),
            "chasing: 11 days of lead"
        );
        assert_eq!(
            flag_and_incident(Profile::ProgressiveEscalation),
            (Some(58), Some(83)),
            "escalation: 25 days of lead"
        );
    }
}
