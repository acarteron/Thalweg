# Entities and categorical values: design note

Status: proposed, 2026-10-02. Status: steps 1 and 2 implemented: categorical markers (`<marker>
is <value>`, codes, compile-time checks; see [rules-dsl.md](rules-dsl.md)) and the `.domain`
parser with its registry (`tw_core::dsl::domain_spec`; see "Grammar of `.domain`" below). Steps 3
to 5 are not.

A rule can name several **entities inside one subject** (the drones of a squad, the sensors of a
home, the cards of a customer) and test **categorical values** (`is engaged`, `becomes destroyed`).
Entities are **static**: each domain declares its entity table once, the pack compiles against it,
and the runtime engine does not change. This restores the entity model of Maloya, where the Thalweg
port had flattened it into an anonymous vector of markers.

## Why

- **Maloya had it.** The language described in the thesis (Carteron 2017, chapter 5) addressed
  interactions from a static table (name, location, kind, values), with parameterised operands
  (`Presence(Kitchen)`), an `Any` quantifier (`Commfailure(Any) becomes true`) and categorical
  values (`freezer becomes open`, `stove is on`). Its compiler still bound every event to one home
  (`user=X.user`): the expressivity was across entities **within** a subject, never across subjects.
  Thalweg keeps that boundary.
- **The hosts need it.** A squad has drones, a patrol has vessels in states (`searching`,
  `engaged`). Today a host encodes a state as a numeric marker and a threshold, and a set of drones
  as hand-maintained aggregates.
- **Each host reinvents the domain declaration.** tw-space writes `IndicatorRegistry` by hand with a
  `match` on names; bp-integration wrote its own RON format and C++ parser and turns it into
  `tw_config_add_marker` calls. A canonical declaration, parsed by the core, removes that duplication.

## Decisions

1. **Static entities only.** The entity table is fixed when the pack compiles. Dynamic membership
   (entities appearing at runtime) is a non-goal; a host with a known maximum declares that many
   entities.
2. **The domain belongs to the Thalweg user.** Thalweg does not ship domain content; it ships the
   **format**, its **parser**, and a **template** to start from.
3. **No new dependency in `tw-core`.** The domain declaration is a `.domain` text read by the same
   hand-written lexer as `.rules`, so it works natively, in WASM and through the C ABI.
4. **Categorical values are a marker type.** A marker is either numeric (as today) or categorical,
   with a declared value set.

## The domain declaration (`.domain`)

The template, as Thalweg would ship it in `examples/domains/template.domain`:

```
# A domain declares WHAT exists in one subject. It holds no threshold and no decision:
# those live in the .rules pack compiled against it.

kind drone:
  marker state is one of [searching, engaged, fleeing, destroyed]
  marker hull smoothed by 0.3

entity leader is drone with role command
entity d1 is drone
entity d2 is drone
entity d3 is drone

marker kill-rate smoothed by 0.25 weight 0.6, drift 0.02 0.3
marker under-fire smoothed by 0.4 weight 0.4
```

- `kind` declares a template: its markers, numeric (`smoothed by`, `weight`, drift as today) or
  categorical (`is one of [...]`).
- `entity` instantiates a kind, with optional attributes (`with role command`, `with location
  kitchen`). Attributes are labels used to select entities, not values that change.
- A bare `marker` is a subject-level marker, exactly as today.
- Every marker becomes one slot, named `<entity>.<marker>` (`d1.state`) or `<marker>`. The slot
  order is the declaration order, which is the order the host pushes values in.

### Grammar of `.domain` (as built)

The text is read by the `.rules` lexer (same comments, numbers, identifiers and line endings; see
[rules-dsl.md](rules-dsl.md#lexical-rules)) and parsed by `tw_core::dsl::parse_domain` into a
`DomainSpec`.

```ebnf
domain      = { kind | entity | marker } ;
kind        = "kind" name ":" marker { marker } ;      (* markers indented deeper than "kind" *)
entity      = "entity" name "is" name [ "with" attribute { "," attribute } ] ;
attribute   = name name ;                              (* attribute name, then its value *)
marker      = "marker" name { [ "," ] clause } ;
clause      = "is" "one" "of" "[" name { "," name } "]"   (* categorical *)
            | "smoothed" "by" number                      (* alpha in (0, 1] *)
            | "weight" number                             (* share of the base score *)
            | "drift" number number ;                     (* Page-Hinkley delta >= 0, lambda > 0 *)
name        = ident without "." ;
```

- **Where a kind ends.** The lexer is not indentation-sensitive, but it records each token's column,
  and the parser uses it at one place only: a `marker` belongs to the `kind` above it when the
  `marker` keyword sits in a column to the right of that `kind` keyword. A `marker` at the kind's
  column (or to its left) is a subject marker, and a `kind` or `entity` ends the block. So the
  template's layout (kind at column 1, its markers indented) reads as it looks, and a subject
  marker written right after a kind is never swallowed by it. A tab counts as one column. A kind
  with no indented marker is an error.
- **Clauses** come in any order, each at most once, optionally separated by commas (`smoothed by
  0.25 weight 0.6, drift 0.02 0.3`). A numeric marker without `smoothed by` is raw (used as
  pushed); without `weight` its weight is 0 (it feeds rules only). The spec stores these
  maintenance attributes; the native domains maintain their own indicators and ignore them, the
  C ABI (step 4) applies them. `drift` keeps no restart flag: the step 4 loader picks the core's
  default (restart on signal).
- **Attribute values** are names (words), not numbers.

**Slot order (the host's push order).** Subject markers and entities contribute slots in FILE
ORDER; a kind contributes nothing by itself, wherever it sits, and an entity may name a kind
declared below it. An entity contributes one slot per marker of its kind, in the kind's marker
order, so an entity's slots are contiguous (`EntityDecl::first_slot`). The template above gives:

```
0 leader.state   1 leader.hull   2 d1.state   3 d1.hull   4 d2.state   5 d2.hull
6 d3.state       7 d3.hull       8 kill-rate  9 under-fire
```

A slot the host does not push reads `0.0`, which for a categorical slot is the code of its FIRST
value: a host pushes every slot, every tick.

**Checks, each an error with its line** (the second declaration's line for a duplicate):

- a duplicate kind, entity or subject marker, or a duplicate marker inside a kind; kinds, entities
  and subject markers share one namespace, and a kind's marker cannot be named like a kind (a
  subject marker may share a kind marker's name: `hull` and `d1.hull` are different slots);
- an entity of an unknown kind (the message lists the declared kinds), a duplicate attribute on
  one entity;
- a kind, entity, marker or attribute named `any`, `all` or `none` (the selector keywords); a name
  or value containing `.` (it separates the entity from the marker in a slot name);
- an empty value set, a value listed twice;
- `smoothed by` outside `(0, 1]`, `drift` with `lambda <= 0`, a clause given twice; numbers are
  non-negative and finite by the lexical rules;
- `smoothed by`, `weight` or `drift` on a categorical marker (see "Refused on categorical markers");
- `drift` on more than one slot: the core has a single `drift rising` channel (a kind marker with
  `drift` is therefore valid for one entity only);
- a kind with no marker.

**Registry.** `DomainSpec` implements `IndicatorRegistry`: a marker name in a `.rules` pack is a
slot name (`d1.state is engaged`, `kill-rate high`), and a categorical slot reports its value set.
`tw_core::dsl::compile_with_domain(rules, domain)` parses both and returns the spec with the
compiled pack; `DomainSpec::slot_index` and `DomainSpec::value_code` let a host resolve names and
codes once at load. A kind's marker alone (`state`) is not a slot until selectors exist (step 3).

## The rules surface

```
rule squad_engaged:
  when drone(any) state is engaged for at least 3 seconds
  then add 10 points
  because "A drone has been engaged for three seconds."

rule leader_down:
  when becomes drone(role command) state is destroyed
  then flag on regroup
  because "The squad lost its leader."

rule all_fleeing:
  when drone(all) state is fleeing
  then dampen by 0.5
  because "Every drone is fleeing."
```

- **Selectors:** `kind(<entity name>)`, `kind(any)`, `kind(all)`, `kind(none)`, and
  `kind(<attribute> <value>)` (Maloya's `Presence(Kitchen)` becomes `presence(location kitchen)`).
- **Categorical tests:** `<marker> is <value>` and `becomes <marker> is <value>`. The existing
  numeric comparators (`high`, `above N`) stay for numeric markers.
- **A kind with one marker** can omit its name: `drone(any) is engaged`.
- **Selectors in groups:** `group fleet = drone(any) hull` names a slot set once for reuse across
  rules. A group cannot mix numeric and categorical markers, since `is high` and `is engaged` cannot
  apply to the same set.
- **Kind names come from the domain.** Thalweg knows no kind: `drone` is the template's
  placeholder, and a host declares its own (`kind hellblade:` in a game, `kind card:` in fraud,
  `kind presence:` in a home). A kind name follows the identifier rule (`[A-Za-z][A-Za-z0-9_-]*`,
  lowercase with hyphens recommended, like `kill-rate`) and must not collide with a marker, a group
  or a keyword of the language (`any`, `all`, `none`); a collision is a compile error.

## How it compiles

Everything resolves at compile time; the evaluator and the engine are unchanged.

| Source | Compiles to |
|---|---|
| `d1.state is engaged` | an equality on slot `d1.state` against the code of `engaged` |
| `becomes ... is engaged` | the existing rising-edge machinery over that equality |
| `drone(any) state is engaged` (a state) | an existential group over the matching slots |
| `drone(all)` / `drone(none)` (a state) | the universal / negated group, as `all of` / `none of` today |
| `becomes drone(any) state is destroyed` (an event) | `{ e1 or ... or en }`, one edge per entity, as Maloya compiled `Any`: fires each time any one becomes destroyed |
| `becomes drone(all) state is engaged` (an event) | the rising edge of the state "all are engaged": fires when the whole set is engaged together |
| `becomes drone(none) state is destroyed` (an event) | the rising edge of the state "none is destroyed" |
| `drone(role command)` | the slots of the entities whose attribute matches |
| `group fleet = drone(any) hull` | a group whose members are the matching slots |

**Quantifiers on events.** `any` quantifies the event; `all` and `none` quantify the state, and
`becomes` takes its edge. With three drones whose states run:

```
tick:        1    2    3    4    5    6
d1 state:    eng  eng  pat  pat  eng  eng
d2 state:    pat  eng  eng  eng  eng  eng
d3 state:    pat  pat  pat  eng  eng  eng
```

`becomes drone(all) state is engaged` fires at tick 5, the first tick all three hold together.
Firing at tick 4, when each has merely become engaged once, is deliberately not the reading: it is
rarely what an author means. `becomes drone(any) state is engaged` fires at ticks 1, 2, 4 and 5
(tick 1 because, with no earlier tick, a state that holds counts as an edge; two edges on the same
tick fire once, and the explanation names both entities).

The other readings stay expressible: `becomes (drone(any) state is destroyed)` is the edge of the
quantified state, so it fires on the first loss only. A cumulative "each has become engaged at some
point" would need a new keyword (`each`), left out until a host needs it.

- **Codes:** a categorical value is stored as its index in the value set. `Snapshot.markers` stays
  a `Vec<f64>`, so the layout does not change.
- **Type checks at compile time:** an unknown value is an error listing the valid ones
  (`is engagd` → "expected one of searching, engaged, fleeing, destroyed"); `is <value>` on a
  numeric marker, or `high` / `above` on a categorical one, is an error; a selector matching no
  entity is an error.
- **Refused on categorical markers:** smoothing, drift tracking and score weights. A categorical
  marker feeds rules, not the fused base.
- **Provenance:** the expansion keeps the slot names, so the explanation names the entity that
  matched ("d3.state became destroyed"), not only the rule.
- **Determinism:** the slot order is the declaration order; quantifiers iterate it in that order.

## The C ABI

- `tw_config_from_domain(const char *text, char *err, size_t cap)` builds a configuration from a
  `.domain` text, replacing a hand-written sequence of `tw_config_add_*` calls (which stay, for
  hosts that build domains in code).
- `tw_config_slot_index(cfg, "d3.state")` and `tw_config_value_code(cfg, "d3.state", "engaged")`
  resolve names once at load; the host then pushes codes in the value array like any other value.
- Header, smoke test and ABI version follow the usual rules (a minor bump in 0.x).

## What Thalweg ships, and what the user writes

| Thalweg | The Thalweg user |
|---|---|
| The `.domain` grammar, its parser and its compile-time checks | Their domain: kinds, entities, markers |
| `examples/domains/template.domain`, annotated | The `.rules` pack compiled against it |
| A native Rust template: a `Domain` whose registry comes from a `.domain` text | How the game or service turns observations into values |
| `tw_config_from_domain` for C and C++ hosts | Their facts and derivations (bp-integration's five verbs stay host side) |

## Non-goals

- Dynamic entities (runtime membership), cross-subject joins and windowed counts in rules. These
  stay out for the reasons in [rules-dsl.md](rules-dsl.md) (non-goals) and [analysis.md](analysis.md).

## Work items, in order

1. Categorical markers: type, value set, `is` / `becomes ... is`, codes, compile-time checks.
2. The `.domain` parser in `tw-core`, sharing the `.rules` lexer, with a native registry built from it.
3. Kinds, entities and selectors (`any`, `all`, `none`, by name, by attribute), expanded at compile
   time, with provenance naming the entity.
4. `tw_config_from_domain`, slot and value-code lookups in the C ABI; smoke test and header.
5. The template (`examples/domains/template.domain` plus the native Rust template) and a worked
   example converting one existing host domain.

## Decisions taken on 2026-10-02

- Selectors are allowed in group declarations (see "The rules surface").
- On events, `any` is the `or` of per-entity edges; `all` and `none` take the edge of the quantified
  state (see "How it compiles").
