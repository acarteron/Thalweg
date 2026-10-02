# Entities and categorical values: design note

Status: proposed, 2026-10-02. Nothing here is implemented yet.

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

## How it compiles

Everything resolves at compile time; the evaluator and the engine are unchanged.

| Source | Compiles to |
|---|---|
| `d1.state is engaged` | an equality on slot `d1.state` against the code of `engaged` |
| `becomes ... is engaged` | the existing rising-edge machinery over that equality |
| `drone(any) state is engaged` (a state) | an existential group over the matching slots |
| `drone(all)` / `drone(none)` (a state) | the universal / negated group, as `all of` / `none of` today |
| `becomes drone(any) state is destroyed` (an event) | `{ e1 or ... or en }`, one edge per entity, as Maloya compiled `Any` |
| `drone(role command)` | the slots of the entities whose attribute matches |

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

## Open questions

- Should a selector be allowed inside a group declaration (`group drones = drone(any)`), or only in
  rules?
- `drone(all)` over an event: fire once every entity has had the edge (as `{ and }`), or only when
  they have it on the same tick?
