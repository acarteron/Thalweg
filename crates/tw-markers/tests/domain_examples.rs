//! The shipped `.domain` examples cannot rot: the template pair and the watch conversion
//! (`examples/domains/`) compile, and scripted scenarios replay with the flags they promise. The
//! template scenario is the one `cargo run -p tw-markers --example domain_template` prints.

#[allow(dead_code)]
#[path = "../examples/domain_template.rs"]
mod template;

use template::{Host, Tick};
use tw_lang::{AxisLength, compile_with_domain};

const WATCH_DOMAIN: &str = include_str!("../../../examples/domains/watch.domain");
const WATCH_RULES: &str = include_str!("../../../examples/domains/watch.rules");

/// The ticks (1-based) on which `flag` was raised.
fn ticks_of(verdicts: &[tw_markers::Verdict], flag: &str) -> Vec<usize> {
    verdicts
        .iter()
        .enumerate()
        .filter(|(_, v)| v.flags.iter().any(|f| f == flag))
        .map(|(t, _)| t + 1)
        .collect()
}

#[test]
fn the_template_pair_compiles_with_every_selector_form() {
    let (spec, pack) = compile_with_domain(template::RULES, template::DOMAIN).unwrap();
    assert_eq!(spec.slots().len(), 10);
    assert_eq!(spec.slot_index("d1.state"), Some(2));
    assert_eq!(spec.slot_index("under-fire"), Some(9));
    assert_eq!((spec.window, spec.score_alpha), (Some(32), Some(0.5)));
    // Host metadata, kept as written: on a kind marker (every entity exposes it), on a subject
    // marker, and at domain level.
    let meta = |slot: &str, key: &str| {
        spec.slot_meta(spec.slot_index(slot).unwrap(), key)
            .map(ToString::to_string)
    };
    assert_eq!(meta("d3.damage", "from").as_deref(), Some("hull_lost"));
    assert_eq!(
        meta("kill-rate", "from").as_deref(),
        Some("kills,damage_dealt")
    );
    assert_eq!(meta("kill-rate", "window").as_deref(), Some("4"));
    assert_eq!(meta("under-fire", "as"), None);
    assert_eq!(
        spec.host_meta("cached-flags").map(|v| v.items().len()),
        Some(3)
    );
    let drift = tw_markers::Config::from_domain(spec.clone()).drift.unwrap();
    assert!(drift.restart_on_signal);
    assert_eq!(pack.compiled.len() + pack.simple.len(), 11);
}

#[test]
fn the_template_scenario_replays() {
    let verdicts = template::run_template().unwrap();
    assert_eq!(verdicts.len(), template::SCENARIO.len());
    assert_eq!(ticks_of(&verdicts, "scout-contact"), [2, 3, 4, 5]);
    assert_eq!(ticks_of(&verdicts, "first-loss"), [7]);
    assert_eq!(ticks_of(&verdicts, "drone-lost"), [7, 8, 9]);
    assert_eq!(ticks_of(&verdicts, "regroup"), [8]);
    assert_eq!(ticks_of(&verdicts, "wiped"), [9]);
    // The smoothed damage of every drone turns high at 4, but only d1 and d2 are engaged: one
    // firing, two edges, the leader and d3 left out.
    assert_eq!(ticks_of(&verdicts, "engaged-hit"), [4]);
    assert!(
        verdicts[3].why.contains(
            "or#1,2(becomes (d1.state is engaged and d1.damage>=0.35); becomes (d2.state is \
             engaged and d2.damage>=0.35))"
        ),
        "{}",
        verdicts[3].why
    );
    // Every rule of the pack fires at least once over the scenario.
    for id in [
        "squad_engaged",
        "scout_contact",
        "leader_down",
        "rear_breaks",
        "drone_lost",
        "engaged_and_hit",
        "first_loss",
        "squad_wiped",
        "all_fleeing",
        "holding_under_fire",
        "battered",
    ] {
        assert!(
            verdicts.iter().any(|v| v.why.contains(&format!("{id}["))),
            "{id} never fired"
        );
    }
    // The explanations name the entities and the values, never a code.
    assert!(verdicts[4].why.contains("rear_breaks[d3.state is fleeing"));
    assert_eq!(verdicts[5].dampen, 0.5, "all_fleeing dampens");
    assert!(
        verdicts[8]
            .why
            .contains("becomes d1.state is destroyed; becomes d2.state is destroyed")
    );
    // The window and the score smoothing come from the text: a second run is identical.
    let again = template::run_template().unwrap();
    let scores: Vec<f64> = verdicts.iter().map(|v| v.score).collect();
    assert_eq!(scores, again.iter().map(|v| v.score).collect::<Vec<_>>());
}

#[test]
fn a_bad_name_in_the_script_is_reported() {
    let bad = [Tick {
        states: &[("d1.state", "asleep")],
        numbers: &[],
    }];
    let err = Host::load(template::DOMAIN, template::RULES, &bad)
        .err()
        .unwrap();
    assert_eq!(err, "'asleep' is not a value of slot 'd1.state'");
}

#[test]
fn the_watch_conversion_compiles() {
    let (spec, pack) = compile_with_domain(WATCH_RULES, WATCH_DOMAIN).unwrap();
    // The host pushes the vessel states and three counters; the rest is computed and follows.
    let slots: Vec<&str> = spec.slots().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        slots,
        [
            "lead.state",
            "wing-1.state",
            "wing-2.state",
            "wing-3.state",
            "wing-4.state",
            "pings",
            "losses",
            "hits"
        ]
    );
    let computed: Vec<&str> = spec.computed().iter().map(|c| c.name.as_str()).collect();
    assert_eq!(computed, ["ping", "exposure", "strain", "hit", "sweep"]);
    assert_eq!(spec.slot_index("sweep"), Some(12));
    assert_eq!(
        spec.formula_text(12).as_deref(),
        Some("sum of pings over 20 seconds")
    );
    assert_eq!(
        (spec.window_span, spec.score_half_life),
        (
            Some(AxisLength::Seconds(96.0)),
            Some(AxisLength::Seconds(1.0))
        )
    );
    assert_eq!(pack.compiled.len() + pack.simple.len(), 8);
}

/// Two pings two seconds apart make the patrol converge (the domain counts `sweep` from the pushed
/// `pings`); a lost vessel calls reinforcements, and the lead's loss regroups the wings. The host
/// pushes counters only: `ping`, `exposure`, `strain` and `sweep` are derived.
#[test]
fn the_watch_conversion_replays() {
    let quiet = Tick {
        states: &[],
        numbers: &[("pings", 0.0)],
    };
    let script = [
        // 1: on patrol; the last three slots are empty for a patrol of two.
        Tick {
            states: &[
                ("wing-2.state", "absent"),
                ("wing-3.state", "absent"),
                ("wing-4.state", "absent"),
            ],
            numbers: &[],
        },
        // 2: a ping heard.
        Tick {
            states: &[("lead.state", "searching")],
            numbers: &[("pings", 1.0)],
        },
        Tick {
            states: &[],
            numbers: &[("pings", 0.0)],
        },
        // 4: a second ping within twenty seconds: converge.
        Tick {
            states: &[],
            numbers: &[("pings", 1.0)],
        },
        // 5: the wing is lost.
        Tick {
            states: &[("wing-1.state", "lost")],
            numbers: &[("pings", 0.0), ("losses", 1.0)],
        },
        // 6: the lead is lost.
        Tick {
            states: &[("lead.state", "lost")],
            numbers: &[],
        },
        Tick {
            states: &[],
            numbers: &[("losses", 0.0)],
        },
        quiet,
    ];
    let verdicts = Host::load(WATCH_DOMAIN, WATCH_RULES, &script)
        .unwrap()
        .run("patrol-0");
    assert_eq!(ticks_of(&verdicts, "converge"), [4]);
    assert_eq!(ticks_of(&verdicts, "reinforce"), [5, 6]);
    assert_eq!(ticks_of(&verdicts, "regroup"), [6]);
    assert!(
        verdicts[4].why.contains("becomes wing-1.state is lost"),
        "{}",
        verdicts[4].why
    );
    assert!(
        verdicts[1]
            .why
            .contains("ping_heard[ping >= 0.5 @ 2s; ping = pings > 0 = 1]"),
        "{}",
        verdicts[1].why
    );
    assert!(
        verdicts[3]
            .why
            .contains("sweep = sum of pings over 20 seconds = 2"),
        "{}",
        verdicts[3].why
    );
    assert!(
        verdicts[3].score > verdicts[1].score,
        "pings raise vigilance"
    );
    // An absent slot from the first tick is not a loss.
    assert!(verdicts[0].flags.is_empty(), "{:?}", verdicts[0].flags);
}
