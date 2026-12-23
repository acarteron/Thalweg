//! Entity selectors end to end (docs/entities.md, work item 3): a `.rules` pack naming kinds and
//! entities (`drone(any) state is engaged`, `becomes drone(all) ...`, `group fleet = drone(any)
//! hull`) compiled against a `.domain` with `compile_with_domain`, evaluated tick by tick, and
//! explained. The selectors are expanded at compile time; what is checked here is what a host
//! sees: when a rule fires, and which entity its explanation names.

use tw_lang::{CompiledPack, DomainSpec, EvalCtx, Snapshot, compile_str, compile_with_domain};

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
            fired_in_run: Vec::new(),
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
    impl tw_lang::IndicatorRegistry for Plain {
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

// ---- filters: `<kind>(<pick> where <filter>)` ---------------------------------------------------

/// Three pilot SLOTS, of which a host fills what it has: a solo game pushes `absent` (the first
/// value, so also an unpushed slot) for the two it does not use. `damage` is 0 intact, 1 wrecked.
const PILOTS: &str = "\
kind pilot:
  marker state is one of [absent, docked, flying, destroyed]
  marker damage

entity p1 is pilot with role lead
entity p2 is pilot with role wing
entity p3 is pilot with role wing

marker threat
";

/// The filter and the test are read on the SAME entity: a flying pilot that is intact and an
/// absent slot that reads damaged do not make "a flying pilot is damaged". The unfiltered pair of
/// selectors does make it, which is the mistake the filter exists to avoid.
#[test]
fn a_filter_correlates_with_the_test_on_the_same_entity() {
    let pack_src = [
        rule(
            "flying_damaged",
            "pilot(any where state is flying) damage above 0.7",
        ),
        rule(
            "uncorrelated",
            "pilot(any) state is flying and pilot(any) damage above 0.7",
        ),
    ]
    .concat();
    let (spec, pack) = compile_with_domain(&pack_src, PILOTS).unwrap();
    let mut run = Run::new(&spec, &pack);

    // p1 flies intact; p2 is absent and its slot reads damaged.
    let fired = run.tick(
        &[("p1.state", "flying")],
        &[("p1.damage", 0.2), ("p2.damage", 0.9)],
    );
    assert_eq!(ids(&fired), ["uncorrelated"]);

    // p2 takes off, still damaged: now a flying pilot is damaged, and the explanation names it.
    let fired = run.tick(
        &[("p1.state", "flying"), ("p2.state", "flying")],
        &[("p1.damage", 0.2), ("p2.damage", 0.9)],
    );
    assert_eq!(ids(&fired), ["flying_damaged", "uncorrelated"]);
    assert_eq!(
        fired[0].1,
        "((p1.state is flying and p1.damage>=0.7) or (p2.state is flying and p2.damage>=0.7) or \
         (p3.state is flying and p3.damage>=0.7)) (matched p2.damage)"
    );
}

/// `all where F` holds when every entity passing F passes the test AND at least one passes F: an
/// empty filter does not make it hold (as `all` over a set needs a member). `none where F` holds
/// when no entity passes both, so it holds on an empty filter. The vacuous reading of `all` is
/// written with an explicit `or`.
#[test]
fn all_and_none_with_a_filter_and_the_empty_filter() {
    let pack_src = [
        rule("all", "pilot(all where state is flying) damage above 0.7"),
        rule("none", "pilot(none where state is flying) damage above 0.7"),
        rule(
            "all_or_empty",
            "pilot(all where state is flying) damage above 0.7 or pilot(none) state is flying",
        ),
    ]
    .concat();
    let (spec, pack) = compile_with_domain(&pack_src, PILOTS).unwrap();
    let mut run = Run::new(&spec, &pack);

    // Nobody flies (every slot absent, p2 reads damaged): `all` does not hold, `none` does.
    let fired = run.tick(&[], &[("p2.damage", 0.9)]);
    assert_eq!(ids(&fired), ["none", "all_or_empty"]);

    // The only flier is damaged: `all` holds, whatever the absent slots read.
    let fired = run.tick(
        &[("p1.state", "flying")],
        &[("p1.damage", 0.9), ("p2.damage", 0.1)],
    );
    assert_eq!(ids(&fired), ["all", "all_or_empty"]);
    assert_eq!(
        fired[0].1,
        "((p1.state is flying or p2.state is flying or p3.state is flying) and (not p1.state is \
         flying or p1.damage>=0.7) and (not p2.state is flying or p2.damage>=0.7) and (not \
         p3.state is flying or p3.damage>=0.7))"
    );

    // Two fliers, one damaged: neither.
    let fired = run.tick(
        &[("p1.state", "flying"), ("p2.state", "flying")],
        &[("p1.damage", 0.9), ("p2.damage", 0.1)],
    );
    assert!(fired.is_empty(), "{fired:?}");

    // Two fliers, both intact, a docked pilot damaged: `none` holds.
    let fired = run.tick(
        &[
            ("p1.state", "flying"),
            ("p2.state", "flying"),
            ("p3.state", "docked"),
        ],
        &[("p1.damage", 0.1), ("p2.damage", 0.1), ("p3.damage", 0.9)],
    );
    assert_eq!(ids(&fired), ["none"]);
    assert_eq!(
        fired[0].1,
        "not ((p1.state is flying and p1.damage>=0.7) or (p2.state is flying and \
         p2.damage>=0.7) or (p3.state is flying and p3.damage>=0.7))"
    );
}

/// Under `becomes`, `any where F` is each entity's own edge of `F and T`: a pilot that takes off
/// already damaged fires (the filter changed last), a pilot whose damage crosses while it flies
/// fires (the test changed last), and another pilot taking off intact makes no edge for anyone.
/// `all` and `none` take the edge of the quantified filtered state.
#[test]
fn filtered_events_take_per_entity_edges() {
    let pack_src = [
        rule(
            "any",
            "becomes pilot(any where state is flying) damage above 0.7",
        ),
        rule(
            "all",
            "becomes pilot(all where state is flying) damage above 0.7",
        ),
        rule(
            "none",
            "becomes pilot(none where state is flying) damage above 0.7",
        ),
    ]
    .concat();
    let (spec, pack) = compile_with_domain(&pack_src, PILOTS).unwrap();
    let mut run = Run::new(&spec, &pack);
    let (d, f) = ("docked", "flying");
    // (p1 state, p1 damage, p2 state, p2 damage), per tick.
    let timeline = [
        (d, 0.9, d, 0.1), // 1: p1 damaged on the deck.
        (f, 0.9, d, 0.1), // 2: p1 takes off damaged.
        (f, 0.9, f, 0.1), // 3: p2 takes off intact.
        (f, 0.9, f, 0.8), // 4: p2 is hit in flight.
        (d, 0.9, f, 0.8), // 5: p1 lands.
        (d, 0.9, f, 0.8), // 6: nothing changes.
    ];
    let mut fired_at: Vec<Fired> = Vec::new();
    for (s1, d1, s2, d2) in timeline {
        fired_at.push(run.tick(
            &[("p1.state", s1), ("p2.state", s2)],
            &[("p1.damage", d1), ("p2.damage", d2)],
        ));
    }
    let ticks_of = |id: &str| -> Vec<usize> {
        (0..fired_at.len())
            .filter(|&t| ids(&fired_at[t]).contains(&id))
            .map(|t| t + 1)
            .collect()
    };
    assert_eq!(ticks_of("any"), [2, 4]);
    // Every flier damaged at 2 (p1 alone) and at 4 (both); p2 intact breaks it at 3.
    assert_eq!(ticks_of("all"), [2, 4]);
    // No flier damaged at 1 only (the first tick holding counts as an edge).
    assert_eq!(ticks_of("none"), [1]);
    // The edge names the entity it belongs to.
    assert_eq!(
        fired_at[1][0].1,
        "or#0(becomes (p1.state is flying and p1.damage>=0.7))"
    );
    assert_eq!(
        fired_at[3][0].1,
        "or#1(becomes (p2.state is flying and p2.damage>=0.7))"
    );
}

/// The filter composes with every pick: an entity by name (its own `F and T`), an attribute (the
/// entities that have it, read as `any`), and `not` / `and` / `or` inside the filter.
#[test]
fn filters_compose_with_picks_and_booleans() {
    let pack_src = [
        rule("named", "pilot(p2 where state is flying) damage high"),
        rule(
            "wing",
            "pilot(role wing where state is flying or state is docked) damage high",
        ),
        rule(
            "alive",
            "pilot(all where not (state is absent or state is destroyed)) damage strong",
        ),
        rule(
            "hit_and_flying",
            "pilot(any where state is flying and damage above 0.1) state is flying",
        ),
    ]
    .concat();
    let (spec, pack) = compile_with_domain(&pack_src, PILOTS).unwrap();
    let mut run = Run::new(&spec, &pack);
    let fired = run.tick(
        &[("p2.state", "flying"), ("p3.state", "destroyed")],
        &[("p2.damage", 0.8), ("p3.damage", 0.1)],
    );
    assert_eq!(ids(&fired), ["named", "wing", "alive", "hit_and_flying"]);
    assert_eq!(fired[0].1, "(p2.state is flying and p2.damage>=0.35)");
    assert_eq!(
        fired[1].1,
        "(((p2.state is flying or p2.state is docked) and p2.damage>=0.35) or ((p3.state is \
         flying or p3.state is docked) and p3.damage>=0.35)) (matched p2.damage)"
    );
    assert!(
        fired[3].1.ends_with(" (matched p2.state)"),
        "{}",
        fired[3].1
    );
    // p3 docked and intact: the wing still matches p2 only; p2 is not strong enough for `alive`.
    let fired = run.tick(
        &[("p2.state", "flying"), ("p3.state", "docked")],
        &[("p2.damage", 0.5), ("p3.damage", 0.1)],
    );
    assert_eq!(ids(&fired), ["named", "wing", "hit_and_flying"]);
}

/// A filter is checked like a test, and its errors name the rule.
#[test]
fn filter_errors_name_the_rule_and_the_mistake() {
    let err = |when: &str| match compile_with_domain(&rule("r", when), PILOTS) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("{when}: compiled"),
    };
    assert_eq!(
        err("pilot(any where fuel high) damage high"),
        "in rule 'r': kind 'pilot' has no marker 'fuel': expected one of state, damage"
    );
    assert_eq!(
        err("pilot(any where damage is flying) damage high"),
        "in rule 'r': marker 'pilot(any) damage' is numeric: 'pilot(any) damage is flying' needs \
         a categorical marker (test a numeric one with high / strong / above N / below N)"
    );
    assert_eq!(
        err("pilot(any where state high) damage high"),
        "in rule 'r': marker 'pilot(any) state' is categorical: 'high' compares a magnitude (test \
         a value with 'pilot(any) state is <value>')"
    );
    assert_eq!(
        err("becomes pilot(all where state is flyin) damage high"),
        "in rule 'r': unknown value 'flyin' for marker 'pilot(all) state': expected one of \
         absent, docked, flying, destroyed"
    );
    // The selector's own test is checked as before, and named with its filter.
    assert_eq!(
        err("pilot(any where state is flying) damage is flying"),
        "in rule 'r': marker 'pilot(any where state is flying) damage' is numeric: 'pilot(any \
         where state is flying) damage is flying' needs a categorical marker (test a numeric one \
         with high / strong / above N / below N)"
    );
    // A group is a fixed slot set: a filter is refused where the group is declared.
    let e = compile_with_domain(
        "group fliers = pilot(any where state is flying) damage\n",
        PILOTS,
    )
    .unwrap_err()
    .to_string();
    assert!(
        e.contains("group 'fliers': 'where state is flying' changes from tick to tick"),
        "{e}"
    );
}

/// `below N` is a strict `value < N` on a numeric marker: a value equal to N is not below it, and
/// the explanation reads `<N`. A `below` rule with `add` is not a fast-path rule (that one is a
/// `>=` threshold), so it still fires. A NaN is neither above nor below anything, which is why
/// `below` is its own comparator and not `not ... above`.
#[test]
fn below_is_strict_on_a_plain_marker() {
    let pack_src = [
        rule("low", "threat below 0.35"),
        rule("high", "threat above 0.35"),
        rule("not_above", "not threat above 0.35"),
        "rule points:\n  when threat below 0.35\n  then add 2 points\n  because \"calm\"\n"
            .to_string(),
    ]
    .concat();
    let (spec, pack) = compile_with_domain(&pack_src, PILOTS).unwrap();
    let mut run = Run::new(&spec, &pack);

    let fired = run.tick(&[], &[("threat", 0.35)]);
    assert_eq!(ids(&fired), ["high"]);

    let fired = run.tick(&[], &[("threat", 0.34)]);
    assert_eq!(ids(&fired), ["low", "not_above", "points"]);
    assert_eq!(fired[0].1, "threat<0.35");
    assert_eq!(fired[2].1, "threat<0.35");

    let fired = run.tick(&[], &[("threat", f64::NAN)]);
    assert_eq!(ids(&fired), ["not_above"]);
}

/// `below` composes with windows, durations and edges like any comparator.
#[test]
fn below_inside_windows_and_temporal_operators() {
    let pack_src = [
        rule("calm_3", "threat below 0.35 over the last 3 events"),
        rule(
            "calm_once",
            "threat below 0.2 at least once over the last 3 events",
        ),
        rule("calms", "becomes threat below 0.35"),
        rule(
            "calm_2s",
            "becomes threat below 0.35 for at least 2 seconds",
        ),
        rule(
            "spike_then_calm",
            "becomes threat above 0.7 precedes becomes threat below 0.35",
        ),
    ]
    .concat();
    let (spec, pack) = compile_with_domain(&pack_src, PILOTS).unwrap();
    let mut run = Run::new(&spec, &pack);
    let timeline = [0.8, 0.1, 0.3, 0.35, 0.2, 0.2, 0.2];
    let mut fired_at: Vec<Fired> = Vec::new();
    for v in timeline {
        fired_at.push(run.tick(&[], &[("threat", v)]));
    }
    let ticks_of = |id: &str| -> Vec<usize> {
        (0..fired_at.len())
            .filter(|&t| ids(&fired_at[t]).contains(&id))
            .map(|t| t + 1)
            .collect()
    };
    assert_eq!(ticks_of("calm_3"), [7]);
    // 0.1 at tick 2 stays in sight until tick 4; the later 0.2 is not below 0.2.
    assert_eq!(ticks_of("calm_once"), [2, 3, 4]);
    assert_eq!(ticks_of("calms"), [2, 5]);
    // The run from 2 lasts one second (2 to 3); the run from 5 reaches two seconds at 7.
    assert_eq!(ticks_of("calm_2s"), [7]);
    assert_eq!(ticks_of("spike_then_calm"), [2]);
}

/// `below` under a selector is per entity: `any where F` is `OR_i (F_i and value_i < N)`, so an
/// absent slot that reads low does not make a flying pilot low. The boundary and the explanation
/// are the plain marker's.
#[test]
fn below_under_a_filter_correlates_per_entity() {
    let pack_src = rule(
        "flying_low",
        "pilot(any where state is flying) damage below 0.35",
    );
    let (spec, pack) = compile_with_domain(&pack_src, PILOTS).unwrap();
    let mut run = Run::new(&spec, &pack);

    // p1 flies damaged; p2 is absent and reads low.
    let fired = run.tick(
        &[("p1.state", "flying")],
        &[("p1.damage", 0.9), ("p2.damage", 0.1), ("p3.damage", 0.9)],
    );
    assert!(fired.is_empty(), "{fired:?}");

    // p2 takes off: a flying pilot is below.
    let fired = run.tick(
        &[("p1.state", "flying"), ("p2.state", "flying")],
        &[("p1.damage", 0.9), ("p2.damage", 0.1), ("p3.damage", 0.9)],
    );
    assert_eq!(ids(&fired), ["flying_low"]);
    assert_eq!(
        fired[0].1,
        "((p1.state is flying and p1.damage<0.35) or (p2.state is flying and p2.damage<0.35) or \
         (p3.state is flying and p3.damage<0.35)) (matched p2.damage)"
    );

    // At the bound, p2 is not below.
    let fired = run.tick(
        &[("p1.state", "flying"), ("p2.state", "flying")],
        &[("p1.damage", 0.9), ("p2.damage", 0.35), ("p3.damage", 0.9)],
    );
    assert!(fired.is_empty(), "{fired:?}");
}

/// Every pick takes `below`, with and without a filter, as the test or inside the filter, and
/// under `becomes`.
#[test]
fn below_with_every_pick() {
    let pack_src = [
        rule("any", "pilot(any) damage below 0.35"),
        rule("all", "pilot(all) damage below 0.35"),
        rule("none", "pilot(none) damage below 0.35"),
        rule("named", "pilot(p1) damage below 0.35"),
        rule(
            "all_flying",
            "pilot(all where state is flying) damage below 0.35",
        ),
        rule(
            "none_flying",
            "pilot(none where state is flying) damage below 0.35",
        ),
        rule(
            "intact_flier",
            "pilot(any where damage below 0.35) state is flying",
        ),
        rule(
            "becomes_any",
            "becomes pilot(any where state is flying) damage below 0.35",
        ),
    ]
    .concat();
    let (spec, pack) = compile_with_domain(&pack_src, PILOTS).unwrap();
    let mut run = Run::new(&spec, &pack);
    let (f, d) = ("flying", "docked");
    // (p1 state, p2 state, damages), per tick.
    let timeline = [
        (f, d, [0.9, 0.9, 0.9]), // 1: every slot high, p1 flying.
        (f, d, [0.1, 0.9, 0.9]), // 2: p1 repaired in flight.
        (f, f, [0.1, 0.9, 0.9]), // 3: p2 takes off high.
        (f, f, [0.1, 0.1, 0.1]), // 4: everyone low.
    ];
    let mut fired_at: Vec<Fired> = Vec::new();
    for (s1, s2, [d1, d2, d3]) in timeline {
        fired_at.push(run.tick(
            &[("p1.state", s1), ("p2.state", s2)],
            &[("p1.damage", d1), ("p2.damage", d2), ("p3.damage", d3)],
        ));
    }
    let ticks_of = |id: &str| -> Vec<usize> {
        (0..fired_at.len())
            .filter(|&t| ids(&fired_at[t]).contains(&id))
            .map(|t| t + 1)
            .collect()
    };
    assert_eq!(ticks_of("any"), [2, 3, 4]);
    assert_eq!(ticks_of("all"), [4]);
    assert_eq!(ticks_of("none"), [1]);
    assert_eq!(ticks_of("named"), [2, 3, 4]);
    assert_eq!(ticks_of("all_flying"), [2, 4]);
    assert_eq!(ticks_of("none_flying"), [1]);
    assert_eq!(ticks_of("intact_flier"), [2, 3, 4]);
    // p1's edge at 2, p2's at 4 (p1 still holding makes no new edge).
    assert_eq!(ticks_of("becomes_any"), [2, 4]);
    let edge = fired_at[3].iter().find(|(id, _)| id == "becomes_any");
    assert_eq!(
        edge.unwrap().1,
        "or#1(becomes (p2.state is flying and p2.damage<0.35))"
    );
}

/// `below` compares a magnitude: on a categorical marker it is a compile error naming the rule,
/// as `above` is.
#[test]
fn below_is_refused_on_a_categorical_marker() {
    let err = |when: &str| match compile_with_domain(&rule("r", when), PILOTS) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("{when}: compiled"),
    };
    assert_eq!(
        err("p1.state below 0.5"),
        "in rule 'r': marker 'p1.state' is categorical: 'below 0.5' compares a magnitude (test a \
         value with 'p1.state is <value>')"
    );
    assert_eq!(
        err("pilot(any) state below 0.5"),
        "in rule 'r': marker 'pilot(any) state' is categorical: 'below 0.5' compares a magnitude \
         (test a value with 'pilot(any) state is <value>')"
    );
    assert_eq!(
        err("pilot(any where state below 0.5) damage high"),
        "in rule 'r': marker 'pilot(any) state' is categorical: 'below 0.5' compares a magnitude \
         (test a value with 'pilot(any) state is <value>')"
    );
}
