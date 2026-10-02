//! The native Rust template: a domain declared in a `.domain` text, a `.rules` pack compiled
//! against it, and a host loop that pushes values by NAME.
//!
//! Run it with `cargo run -p tw-ffi --example domain_template`.
//!
//! It lives in `tw-ffi` because that crate holds the generic marker-driven domain
//! ([`MarkerDomain`]): the same engine a C or C++ host reaches through `tw_config_from_domain`,
//! here used directly from Rust (the crate is also an `rlib`). A Rust host needs no `Domain` impl
//! of its own: `Config::from_domain` turns the declaration into the markers, their smoothing,
//! weights and drift, the window and the score smoothing.
//!
//! What the host does, and what this file shows:
//! 1. load the two texts (here embedded with `include_str!`; a host may read them from disk to
//!    edit them without recompiling),
//! 2. build the engine, which checks the pack against the domain (an unknown entity, a value
//!    outside a set, a numeric test on a state: compile errors, with their line),
//! 3. resolve every slot name and value name it will push ONCE, at load,
//! 4. each tick, push every slot in slot order and read the verdict and its explanation.
//!
//! `tests/domain_examples.rs` includes this file and replays [`SCENARIO`] with asserted flags, so
//! the template cannot rot.

use tw_core::Engine;
use tw_core::dsl::parse_domain;
use tw_ffi::domain::{Config, MarkerDomain, Sample, Verdict};

/// The declaration and the pack, as a user would copy them.
pub const DOMAIN: &str = include_str!("../../../examples/domains/template.domain");
pub const RULES: &str = include_str!("../../../examples/domains/template.rules");

/// One scripted tick: what CHANGED, by name. Categorical slots by value name, numeric slots by
/// value. The host keeps the rest as it was, since it pushes every slot every tick.
pub struct Tick {
    pub states: &'static [(&'static str, &'static str)],
    pub numbers: &'static [(&'static str, f64)],
}

/// A short engagement, one tick per second: contact, damage, a rout, three losses, a wipe.
pub const SCENARIO: [Tick; 10] = [
    // 1: on patrol, all searching (the first value, so nothing to push).
    Tick {
        states: &[],
        numbers: &[("kill-rate", 0.1)],
    },
    // 2: scout d1 makes contact and the squad comes under fire.
    Tick {
        states: &[("d1.state", "engaged")],
        numbers: &[("under-fire", 0.8)],
    },
    // 3: d2 joins; damage lands on every drone.
    Tick {
        states: &[("d2.state", "engaged")],
        numbers: &[
            ("leader.damage", 0.9),
            ("d1.damage", 0.9),
            ("d2.damage", 0.9),
            ("d3.damage", 0.9),
        ],
    },
    // 4: still engaged.
    Tick {
        states: &[],
        numbers: &[],
    },
    // 5: the rear drone breaks.
    Tick {
        states: &[("d3.state", "fleeing")],
        numbers: &[],
    },
    // 6: the whole squad flees.
    Tick {
        states: &[
            ("leader.state", "fleeing"),
            ("d1.state", "fleeing"),
            ("d2.state", "fleeing"),
        ],
        numbers: &[("under-fire", 0.0)],
    },
    // 7: d3 is destroyed: the first loss.
    Tick {
        states: &[("d3.state", "destroyed")],
        numbers: &[],
    },
    // 8: the leader is destroyed.
    Tick {
        states: &[("leader.state", "destroyed")],
        numbers: &[],
    },
    // 9: both scouts are destroyed on the same tick.
    Tick {
        states: &[("d1.state", "destroyed"), ("d2.state", "destroyed")],
        numbers: &[],
    },
    // 10: nothing new: an edge fires once.
    Tick {
        states: &[],
        numbers: &[],
    },
];

/// The host side of one run: the engine, and the script with every name resolved to a slot index
/// and every value name to its code.
pub struct Host {
    engine: Engine<MarkerDomain>,
    /// The current value of every slot, in slot order: what is pushed each tick.
    values: Vec<f64>,
    /// Per tick, the (slot, value) changes, resolved at load.
    script: Vec<Vec<(usize, f64)>>,
}

impl Host {
    /// Parses the domain, compiles the pack against it, and resolves the script's names. Every
    /// failure is a message naming what is wrong.
    pub fn load(domain: &str, rules: &str, scenario: &[Tick]) -> Result<Self, String> {
        let spec = parse_domain(domain).map_err(|e| e.to_string())?;
        let slot = |name: &str| {
            spec.slot_index(name)
                .ok_or_else(|| format!("unknown slot '{name}'"))
        };
        let mut script = Vec::with_capacity(scenario.len());
        for tick in scenario {
            let mut changes = Vec::new();
            for (name, value) in tick.states {
                let i = slot(name)?;
                let code = spec
                    .value_code(i, value)
                    .ok_or_else(|| format!("'{value}' is not a value of slot '{name}'"))?;
                changes.push((i, code as f64));
            }
            for (name, v) in tick.numbers {
                changes.push((slot(name)?, *v));
            }
            script.push(changes);
        }
        let values = vec![0.0; spec.slots().len()];
        let domain = MarkerDomain::new(Config::from_domain(spec), rules)?;
        Ok(Host {
            engine: Engine::new(domain),
            values,
            script,
        })
    }

    /// Plays the script for `subject`, one tick per second, and returns each tick's verdict.
    pub fn run(&mut self, subject: &str) -> Vec<Verdict> {
        let mut verdicts = Vec::with_capacity(self.script.len());
        for (t, changes) in self.script.iter().enumerate() {
            for &(i, v) in changes {
                self.values[i] = v;
            }
            let verdict = self.engine.ingest(Sample {
                subject: subject.to_string(),
                ts: t as i64 + 1,
                raw: self.values.clone(),
            });
            verdicts.push(verdict.expect("the marker domain gives a verdict every tick"));
        }
        verdicts
    }
}

/// Loads the template pair and plays [`SCENARIO`].
pub fn run_template() -> Result<Vec<Verdict>, String> {
    Ok(Host::load(DOMAIN, RULES, &SCENARIO)?.run("squad-1"))
}

fn main() {
    let verdicts = match run_template() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("template: {e}");
            std::process::exit(1);
        }
    };
    for (t, v) in verdicts.iter().enumerate() {
        println!(
            "tick {}  score {:5.1}  level {}  flags [{}]",
            t + 1,
            v.score,
            v.level,
            v.flags.join(", ")
        );
        // `why` joins one `id[witness @ Ns]` per fired rule with "; " (a witness may hold "; " too).
        let rules: Vec<&str> = v.why.split("]; ").filter(|w| !w.is_empty()).collect();
        for (i, why) in rules.iter().enumerate() {
            let close = if i + 1 < rules.len() { "]" } else { "" };
            println!("    {why}{close}");
        }
    }
}
