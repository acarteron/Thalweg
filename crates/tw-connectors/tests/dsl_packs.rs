//! End-to-end: the shipped `gambling.rules` pack, compiled and loaded through
//! `Gambling::from_dsl_str`, run over the synthetic profiles through the Engine, against the
//! hand-written `default_pack` + corroboration gate.

use tw_connectors::synthetic::{self, Profile};
use tw_core::Engine;
use tw_gambling::{Assessment, Gambling, GamblingConfig, rules};

const PROFILES: [Profile; 3] = [
    Profile::StableRecreational,
    Profile::ProgressiveEscalation,
    Profile::ChasingAfterLoss,
];

/// The DSL-only rules that ADD points (the dampener `level_only` is the gate, so it is shared).
const DSL_ONLY_ADD: [&str; 2] = ["loss_chasing", "sustained_escalation"];

fn run(dom: Gambling, profile: Profile) -> (Vec<Assessment>, Option<i64>) {
    let mut eng = Engine::new(dom);
    let mut out: Vec<Assessment> = synthetic::generate(profile)
        .into_iter()
        .filter_map(|ev| eng.ingest(ev))
        .collect();
    out.extend(eng.flush("demo"));
    let first_flag = eng.state("demo").and_then(|s| s.first_flag_day);
    (out, first_flag)
}

fn dsl_domain() -> Gambling {
    Gambling::from_dsl_str(GamblingConfig::default(), rules::DSL_SOURCE)
        .unwrap_or_else(|e| panic!("gambling.rules must compile: {e}"))
}

#[test]
fn gambling_dsl_pack_agrees_with_the_default_pack_end_to_end() {
    for profile in PROFILES {
        let (hand, hand_flag) = run(Gambling::new(), profile);
        let (dsl, dsl_flag) = run(dsl_domain(), profile);
        assert_eq!(dsl.len(), hand.len(), "{profile:?}: same closed days");

        let mut diverged = false;
        for (d, h) in dsl.iter().zip(&hand) {
            let at = format!("{profile:?} day {}", d.day);
            // The simple rules ARE default_pack: they fire on exactly the same days.
            let hand_ids: Vec<&str> = h.triggers.iter().map(|t| t.id).collect();
            let dsl_simple: Vec<&str> = d
                .dsl_fired
                .iter()
                .map(String::as_str)
                .filter(|id| *id != "level_only" && !DSL_ONLY_ADD.contains(id))
                .collect();
            assert_eq!(dsl_simple, hand_ids, "{at}: simple rules");

            diverged |= d
                .dsl_fired
                .iter()
                .any(|id| DSL_ONLY_ADD.contains(&id.as_str()));
            if diverged {
                // Extra bonuses only ever raise the smoothed score (same dampener either side).
                assert!(d.score >= h.score - 1e-9, "{at}: {} < {}", d.score, h.score);
            } else {
                // Same base, same bonus, same gate: byte-identical scoring.
                assert!(
                    (d.score - h.score).abs() < 1e-9,
                    "{at}: {} vs {}",
                    d.score,
                    h.score
                );
                assert_eq!(d.level, h.level, "{at}: level");
            }
        }

        // The detection leads do not move: the DSL-only tail adds points but never changes the
        // first actionable day on these trajectories.
        assert_eq!(dsl_flag, hand_flag, "{profile:?}: first flag day");
    }
}

#[test]
fn gambling_dsl_pack_flags_the_at_risk_profiles_only() {
    let (_, stable) = run(dsl_domain(), Profile::StableRecreational);
    assert_eq!(
        stable, None,
        "the stable recreational player is never flagged"
    );
    for profile in [Profile::ProgressiveEscalation, Profile::ChasingAfterLoss] {
        let (_, flag) = run(dsl_domain(), profile);
        assert!(
            flag.is_some(),
            "{profile:?} must be flagged by the DSL pack"
        );
    }
}
