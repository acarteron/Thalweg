//! Entity selectors end to end (docs/entities.md, work item 3): a `.rules` pack naming kinds and
//! entities (`drone(any) state is engaged`, `becomes drone(all) ...`, `group fleet = drone(any)
//! hull`) compiled against a `.domain` with `compile_with_domain`, evaluated tick by tick, and
//! explained. The selectors are expanded at compile time; what is checked here is what a host
//! sees: when a rule fires, and which entity its explanation names.

use tw_core::dsl::{CompiledPack, DomainSpec, EvalCtx, Snapshot, compile_str, compile_with_domain};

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

/// Three drones and a leader-less squad, as in the design note's timeline. `patrolling` is the
/// first value, so an unpushed state reads as patrolling.
const SQUAD: &str = "\
kind drone:
  marker state is one of [patrolling, engaged, fleeing, destroyed]
  marker hull smoothed by 0.3

entity d1 is drone with role command
entity d2 is drone with role scout
entity d3 is drone with role scout

marker kill-rate
";

/// Pushes ticks through a pack as a host would, and records what fired and why.
struct Run<'a> {
    spec: &'a DomainSpec,
    pack: &'a CompiledPack,
    window: Vec<Snapshot>,
}

/// One tick's outcome: the ids of the rules that fired, with their witness detail.
type Fired = Vec<(String, String)>;

impl<'a> Run<'a> {
    fn new(spec: &'a DomainSpec, pack: &'a CompiledPack) -> Self {
        Run {
            spec,
            pack,
            window: Vec::new(),
        }
    }

    /// Pushes one tick, every slot set by NAME (categorical by value, numeric by number), and
    /// returns what fired.
    fn tick(&mut self, states: &[(&str, &str)], numbers: &[(&str, f64)]) -> Fired {
        let mut markers = vec![0.0; self.spec.slots().len()];
        for (slot, value) in states {
            let i = self.spec.slot_index(slot).unwrap();
            markers[i] = self.spec.value_code(i, value).unwrap() as f64;
        }
        for (slot, v) in numbers {
            markers[self.spec.slot_index(slot).unwrap()] = *v;
        }
        self.window.push(Snapshot {
            seconds: self.window.len() as i64 + 1,
            markers,
            drift_rising: false,
        });
        let ctx = Ctx {
            window: self.window.clone(),
        };
        let out = self.pack.evaluate(&ctx);
        out.fired
            .iter()
            .map(|f| {
                let e = self.pack.explain(f, &ctx);
                (e.id.to_string(), e.witness.detail)
            })
            .collect()
    }
}

fn rule(id: &str, when: &str) -> String {
    format!("rule {id}:\n  when {when}\n  then flag on {id}\n  because \"{id}\"\n")
}

fn ids(fired: &Fired) -> Vec<&str> {
    fired.iter().map(|(id, _)| id.as_str()).collect()
}

/// The design note's three-drone timeline, verbatim. `all` quantifies the state, so it fires the
/// first tick all three hold together (5), not when each has merely become engaged once (4).
/// `any` quantifies the event: one edge per drone, so it fires at 1, 2, 4 and 5. In parentheses it
/// is the edge of the quantified state again, so it fires once, at 1 (some drone is engaged from
/// tick 1 to tick 6).
#[test]
fn the_three_drone_timeline() {
    let pack_src = [
        rule("all", "becomes drone(all) state is engaged"),
        rule("any", "becomes drone(any) state is engaged"),
        rule("any_state", "becomes (drone(any) state is engaged)"),
        rule("none", "becomes drone(none) state is fleeing"),
    ]
    .concat();
    let (spec, pack) = compile_with_domain(&pack_src, SQUAD).unwrap();
    let mut run = Run::new(&spec, &pack);
    let (e, p) = ("engaged", "patrolling");
    let timeline = [
        [e, p, p], // 1
        [e, e, p], // 2
        [p, e, p], // 3
        [p, e, e], // 4
        [e, e, e], // 5
        [e, e, e], // 6
    ];
    let mut fired_at: Vec<(usize, Vec<String>)> = Vec::new();
    for (t, [s1, s2, s3]) in timeline.iter().enumerate() {
        let fired = run.tick(&[("d1.state", s1), ("d2.state", s2), ("d3.state", s3)], &[]);
        fired_at.push((t + 1, ids(&fired).iter().map(|s| s.to_string()).collect()));
    }
    let ticks_of = |id: &str| -> Vec<usize> {
        fired_at
            .iter()
            .filter(|(_, ids)| ids.iter().any(|x| x == id))
            .map(|(t, _)| *t)
            .collect()
    };
    assert_eq!(ticks_of("all"), [5]);
    assert_eq!(ticks_of("any"), [1, 2, 4, 5]);
    assert_eq!(ticks_of("any_state"), [1]);
    // No drone ever flees: the state "none is fleeing" holds from the first tick, one edge.
    assert_eq!(ticks_of("none"), [1]);
}

/// The explanation names the entity that matched: one edge names its slot, two edges on one tick
/// fire the rule once and name both, a quantified state names its members, and a level `any`
/// names the members that hold.
#[test]
fn provenance_names_the_matching_entities() {
    let pack_src = [
        rule("lost", "becomes drone(any) state is destroyed"),
        rule(
            "leader_lost",
            "becomes drone(role command) state is destroyed",
        ),
        rule("wiped", "becomes drone(all) state is destroyed"),
        rule("engaged", "drone(any) state is engaged"),
        rule("damaged", "drone(any) hull above 0.5"),
    ]
    .concat();
    let (spec, pack) = compile_with_domain(&pack_src, SQUAD).unwrap();
    let mut run = Run::new(&spec, &pack);

    // Tick 1: d2 engaged, d3 damaged. Nothing destroyed.
    let fired = run.tick(&[("d2.state", "engaged")], &[("d3.hull", 0.8)]);
    assert_eq!(ids(&fired), ["engaged", "damaged"]);
    assert_eq!(
        fired[0].1,
        "any[d1.state, d2.state, d3.state] is engaged (matched d2.state)"
    );
    assert_eq!(
        fired[1].1,
        "any[d1.hull, d2.hull, d3.hull]>=0.5 (matched d3.hull)"
    );

    // Tick 2: d3 is destroyed. One edge, named by its slot.
    let fired = run.tick(&[("d2.state", "engaged"), ("d3.state", "destroyed")], &[]);
    assert_eq!(ids(&fired), ["lost", "engaged"]);
    assert_eq!(fired[0].1, "or#2(becomes d3.state is destroyed)");

    // Tick 3: d1 (the leader) and d2 are destroyed on the same tick: `lost` fires ONCE and names
    // both; the leader rule names the leader; the squad is wiped out.
    let destroyed = [
        ("d1.state", "destroyed"),
        ("d2.state", "destroyed"),
        ("d3.state", "destroyed"),
    ];
    let fired = run.tick(&destroyed, &[]);
    assert_eq!(ids(&fired), ["lost", "leader_lost", "wiped"]);
    assert_eq!(
        fired[0].1,
        "or#0,1(becomes d1.state is destroyed; becomes d2.state is destroyed)"
    );
    assert_eq!(fired[1].1, "becomes d1.state is destroyed");
    assert_eq!(
        fired[2].1,
        "becomes all[d1.state, d2.state, d3.state] is destroyed"
    );

    // Tick 4: nothing new.
    assert!(run.tick(&destroyed, &[]).is_empty());
}

/// Groups declared from selectors work with the existing quantifiers, numeric and categorical,
/// and a categorical group takes `is <value>`.
#[test]
fn groups_from_selectors_evaluate() {
    let pack_src = "\
group hulls = drone(any) hull
group scouts = drone(role scout) state

rule battered:
  when all of hulls are high
  then dampen by 0.5
  because \"Every hull is damaged.\"

rule scouting:
  when any of scouts is engaged and none of scouts is destroyed
  then add 5 points
  because \"A scout is engaged and none is lost.\"
";
    let (spec, pack) = compile_with_domain(pack_src, SQUAD).unwrap();
    let mut run = Run::new(&spec, &pack);
    let hulls = |h: f64| [("d1.hull", h), ("d2.hull", h), ("d3.hull", h)];
    assert!(run.tick(&[], &hulls(0.2)).is_empty());
    // Only the leader engaged: not a scout.
    assert!(run.tick(&[("d1.state", "engaged")], &hulls(0.2)).is_empty());
    let fired = run.tick(&[("d3.state", "engaged")], &hulls(0.9));
    assert_eq!(ids(&fired), ["battered", "scouting"]);
    assert_eq!(fired[0].1, "all[d1.hull, d2.hull, d3.hull]>=0.35");
    assert_eq!(
        fired[1].1,
        "(any[d2.state, d3.state] is engaged (matched d3.state) and none[d2.state, d3.state] is \
         destroyed)"
    );
    // A scout lost: the `none` side fails.
    let fired = run.tick(
        &[("d3.state", "engaged"), ("d2.state", "destroyed")],
        &hulls(0.9),
    );
    assert_eq!(ids(&fired), ["battered"]);
}

/// Numeric selectors on a state, by name, by attribute and quantified; the single-entity forms
/// compile to the plain slot test (here a fast-path rule).
#[test]
fn numeric_selectors_evaluate() {
    let pack_src = [
        "rule leader_hit:\n  when drone(role command) hull above 0.5\n  then add 3 points\n  because \"x\"\n",
        &rule("d2_hit", "drone(d2) hull high"),
        &rule("none_hit", "drone(none) hull strong"),
    ]
    .concat();
    let (spec, pack) = compile_with_domain(&pack_src, SQUAD).unwrap();
    assert_eq!(
        pack.simple.len(),
        1,
        "a one-entity numeric selector is a simple rule"
    );
    assert_eq!(pack.simple[0].marker, spec.slot_index("d1.hull").unwrap());
    let mut run = Run::new(&spec, &pack);
    let fired = run.tick(&[], &[("d1.hull", 0.6), ("d2.hull", 0.4)]);
    assert_eq!(ids(&fired), ["leader_hit", "d2_hit", "none_hit"]);
    assert_eq!(fired[0].1, "d1.hull >= 0.5");
    assert_eq!(fired[1].1, "d2.hull>=0.35");
    assert_eq!(fired[2].1, "none[d1.hull, d2.hull, d3.hull]>=0.70");
    let fired = run.tick(&[], &[("d3.hull", 0.9)]);
    assert!(ids(&fired).is_empty(), "{fired:?}");
}

/// The rules of the design note's "rules surface" section, against its template domain.
#[test]
fn the_documented_rules_surface_compiles() {
    let domain = "\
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
    let rules = "\
group fleet = drone(any) hull

rule squad_engaged:
  when drone(any) state is engaged over the last 3 seconds
  then add 10 points
  because \"A drone has been engaged for three seconds.\"

rule leader_down:
  when becomes drone(role command) state is destroyed
  then flag on regroup
  because \"The squad lost its leader.\"

rule all_fleeing:
  when drone(all) state is fleeing
  then dampen by 0.5
  because \"Every drone is fleeing.\"

rule first_loss:
  when becomes (drone(any) state is destroyed)
  then flag on first-loss
  because \"The squad lost its first drone.\"

rule damaged:
  when any of fleet is high
  then add 1 points
  because \"A drone is damaged.\"
";
    let (spec, pack) = compile_with_domain(rules, domain).unwrap();
    assert_eq!(spec.entities.len(), 4);
    assert_eq!(pack.compiled.len(), 5);
}

/// Without a domain there is no kind to select from: the same pack fails with a message that says
/// what to do.
#[test]
fn a_selector_without_a_domain_says_a_domain_is_required() {
    struct Plain;
    impl tw_core::dsl::IndicatorRegistry for Plain {
        fn marker_index(&self, name: &str) -> Option<usize> {
            (name == "kill-rate").then_some(0)
        }
        fn marker_count(&self) -> usize {
            1
        }
    }
    let err = compile_str(&rule("r", "drone(any) state is engaged"), &Plain)
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "in rule 'r': selector 'drone(any) state' needs a domain declaration: compile the pack \
         against a .domain (compile_with_domain)"
    );
}

/// Expansion iterates entities in declaration order, and evaluation is a pure function of the
/// window: two runs of the same stream explain identically.
#[test]
fn expansion_and_explanations_are_deterministic() {
    let pack_src = rule("lost", "becomes drone(any) state is destroyed");
    let stream = [
        [("d3.state", "destroyed"), ("d1.state", "destroyed")],
        [("d2.state", "destroyed"), ("d1.state", "destroyed")],
    ];
    let runs: Vec<Vec<Fired>> = (0..2)
        .map(|_| {
            let (spec, pack) = compile_with_domain(&pack_src, SQUAD).unwrap();
            let mut run = Run::new(&spec, &pack);
            stream.iter().map(|t| run.tick(t, &[])).collect()
        })
        .collect();
    assert_eq!(runs[0], runs[1]);
    // Named in slot order (d1 before d3), whatever order the host set them in.
    assert_eq!(
        runs[0][0][0].1,
        "or#0,2(becomes d1.state is destroyed; becomes d3.state is destroyed)"
    );
    assert_eq!(runs[0][1][0].1, "or#1(becomes d2.state is destroyed)");
}
