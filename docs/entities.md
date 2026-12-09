# Entities and categorical values: design note

Status: implemented (steps 1 to 5), 2026-10-02: categorical markers (`<marker>
is <value>`, codes, compile-time checks; see [rules-dsl.md](rules-dsl.md)), the `.domain` parser
with its registry (`tw_lang::domain_spec`; see "Grammar of `.domain`" below), kinds,
entities and selectors in rules (step 3 implemented: see "The rules surface" and
[rules-dsl.md](rules-dsl.md#entity-selectors-kindpick-marker-test) for the grammar), and the C ABI
(step 4, tw-ffi 0.4.0: see "The C ABI"), and the template with a worked conversion (step 5: see
"The template and the worked example"). Host metadata (`with` on a marker, `host` lines) and the
drift restart policy followed on 2026-10-03 (tw-ffi 0.5.0: see "Host metadata"). Since 2026-10-03 a selector also takes a per-entity filter
(`pilot(any where state is flying)`; see "Filters").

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
  `match` on names; a game host wrote its own RON format and C++ parser and turns it into
  `tw_config_add_marker` calls. A canonical declaration, parsed by the core, removes that duplication.

## Decisions

1. **Static entities only.** The entity table is fixed when the pack compiles. Dynamic membership
   (entities appearing at runtime) is a non-goal; a host with a known maximum declares that many
   entities. See "When the group is larger than the table" below.
2. **The domain belongs to the Thalweg user.** Thalweg does not ship domain content; it ships the
   **format**, its **parser**, and a **template** to start from.
3. **No new dependency in `tw-core`.** The domain declaration is a `.domain` text read by the same
   hand-written lexer as `.rules`, so it works natively, in WASM and through the C ABI.
4. **Categorical values are a marker type.** A marker is either numeric (as today) or categorical,
   with a declared value set.

## The domain declaration (`.domain`)

The template as first sketched (the shipped, annotated version is
[examples/domains/template.domain](../examples/domains/template.domain); see "The template and the
worked example"):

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
[rules-dsl.md](rules-dsl.md#lexical-rules)) and parsed by `tw_lang::parse_domain` into a
`DomainSpec`.

```ebnf
domain      = { kind | entity | marker | setting | host } ;
kind        = "kind" name ":" marker { marker } ;      (* markers indented deeper than "kind" *)
entity      = "entity" name "is" name [ "with" attribute { "," attribute } ] ;
attribute   = name name ;                              (* attribute name, then its value *)
marker      = "marker" name [ "=" formula ] { [ "," ] clause } [ [ "," ] metadata ] ;
formula     = comparison | "sum" "of" operand "over" duration ;   (* computed marker *)
comparison  = expr [ ">" expr ] ;                      (* 1.0 when it holds, else 0.0 *)
expr        = term { ( "+" | "-" ) term } ;
term        = factor { ( "*" | "/" ) factor } ;
factor      = number | operand | "(" comparison ")"
            | ( "min" | "max" ) "(" comparison "," comparison ")" ;
operand     = name | name "." name ;                   (* a marker declared above *)
clause      = "is" "one" "of" "[" name { "," name } "]"   (* categorical *)
            | "smoothed" smoothing                        (* per tick, or on the time axis *)
            | "weight" number                             (* share of the base score *)
            | "drift" number number [ restart ] ;         (* Page-Hinkley delta >= 0, lambda > 0 *)
restart     = "restart" | "no" "restart" ;               (* default: restart *)
metadata    = "with" entry { "," entry } ;            (* host metadata, the marker's last clause *)
entry       = name value ;                             (* keys unique per marker *)
smoothing   = "by" number                             (* alpha in (0, 1], per tick *)
            | "with" "half-life" duration ;            (* above 0, on the host's axis *)
duration    = number unit ;
unit        = "millisecond[s]" | "second[s]" | "minute[s]" | "hour[s]"
            | "unit[s]" ;                              (* only with `timebase units` *)
setting     = "window" number                         (* whole ticks, 1 .. 2^32-1 *)
            | "window" duration                       (* a span of the time axis, above 0 *)
            | "score" "smoothed" smoothing
            | "bands" number number number [ "hysteresis" number ] ;
host        = "host" name value ;                      (* keys unique per file *)
value       = scalar | "[" [ scalar { "," scalar } ] "]" ;
scalar      = ident | [ "-" ] number ;                 (* an ident here may contain "." *)
name        = ident without "." ;
```

- **Domain-level settings** (step 5). `window <ticks>` is how many ticks of history the windowed
  and temporal operators see; `score smoothed by <alpha>` is the smoothing of the fused score.
  Each is optional and declared at most once, anywhere at top level, and adds no slot. They are
  checked like the C setters (`window` a whole number from 1 to `u32::MAX`, alpha in `(0, 1]`) and
  stored as `DomainSpec::window` and `DomainSpec::score_alpha`; absent, the engine keeps its
  defaults (64 ticks, 0.25). `window` and `score` only open a declaration: a marker may still be
  called `window` (`marker window`).

- **Durations** (tw-ffi 0.6.0). `smoothed with half-life <duration>`, `window <duration>` and
  `score smoothed with half-life <duration>` put the smoothing and the window on the TIME axis, so
  the push cadence stops being part of the tuning. A half-life is the time for an old value's
  weight to halve: each tick blends with `1 - 0.5^(dt / half-life)`, where `dt` is the time since
  the previous tick (`tw_core::half_life_alpha`, computed with `+ - * /` only so it stays bit-exact
  natively and in WASM). A window span keeps the ticks of `(now - span, now]` plus the newest tick
  at or before `now - span` (so a rule window or a `for` as long as the span sees its whole length;
  a longer one is refused when the pair compiles), with a tick cap of 65 536 only to bound memory. The spec stores each length as an `AxisLength`: a real duration in
  seconds (`2 seconds`, `500 milliseconds`), or a count of units (`3 units`) for an axis that is not
  time (`timebase units` in the pack: cycles, turns, transaction numbers). `tw-markers` converts them
  with the pack's `timebase` when it compiles, and refuses a mismatch (seconds on a units axis, or
  units on a time axis), so the `.domain` needs no axis of its own. A unit is read
  only right after the number (`window 96` then `marker seconds` is a tick window and a marker).
  Each smoothing and each setting takes one form: `smoothed by` and `smoothed with` on one marker
  is "declares 'smoothed' twice".
- **What stays per tick.** The drift detector (Page-Hinkley) still counts ticks; see
  [computed-markers.md](computed-markers.md), last section. The bonus of an edge rule, one tick by
  default, is held for a duration with `for` ([rules-dsl.md](rules-dsl.md)).
- **Bands** (scaphe-director). `bands <watch> <actionable> <strong>` replaces the core's level
  cuts (20 / 45 / 70, `tw_core::level_of`) for this domain: the verdict's `level` is 1 from the
  watch cut, 2 from the actionable cut, 3 from the strong cut. `hysteresis <points>` after
  them makes a reached level sticky: it is left only once the score falls that many points
  under its cut (`tw_core::level_with`), so a score hovering on a cut does not flip the level
  every tick. Cuts strictly increasing in `(0, 100]`, hysteresis in `[0, watch cut)`; declared
  at most once; no slot. The score itself is untouched: only its banding changes. Stored as
  `DomainSpec::bands` and `DomainSpec::band_hysteresis`.

### Computed markers

A marker with `= <formula>` is COMPUTED (tw-ffi 0.8.0): the host does not push it, the domain
derives it each tick from markers declared above it. The host then pushes its raw observations
(states, counters) and the whole derivation lives in the reviewed text:

```
marker pings                                              # pushed: pings heard this tick
marker ping = pings > 0                                   # an impulse: 1 or 0
marker exposure = pings > 0, smoothed with half-life 2.4 seconds weight 0.6
marker sweep = sum of pings over 20 seconds               # a count over a duration
marker regime = sweep, drift 0.02 1.0                     # the same value, maintained again
```

- **Operations.** `+ - * /`, `min(a, b)`, `max(a, b)`, one comparison `a > b` (`1.0` or `0.0`,
  never holding when a side is NaN), parentheses and numbers; and `sum of <marker> over
  <duration>`, the sum of the operand's maintained values over a half-open span of the host's axis
  ending now (a subject younger than the span sums what it has). Nothing else: no conditional, no
  function of the user's, no other subject. A marker may simply name another (`regime = sweep`) to
  maintain the same value a second way. The grammar lives in `tw_lang::formula`, read by the
  `.domain` parser only: the `.rules` parser never sees a formula, so rules combine markers and
  never compute them.
- **Operands** are markers declared ABOVE the computed one (so there is no cycle and the evaluation
  order is the file order), numeric (a categorical code is not a magnitude), of the same subject:
  a subject marker or an `entity.marker` slot at subject level, the kind's own markers inside a
  `kind` (each entity then computes its own). A name declared below, unknown, or categorical is an
  error with its line. An operand is read as MAINTAINED this tick (after its own smoothing).
- **Not a slot.** Computed markers take the indices after every pushed slot, in file order
  (`DomainSpec::computed`, `DomainSpec::pushed_count`, `DomainSpec::index_count`): the value array
  a host pushes stays the pushed slots, the pushed indices do not move, and the pack,
  `slot_index` and the debug reads find a computed marker by name. A computed marker is numeric
  and takes every clause (`smoothed`, `weight`, `drift`, `with`).
- **Maintained like a push.** `tw-markers` evaluates the formula, then applies the marker's own
  smoothing. A non-finite result (a division by zero) is no evidence, like a non-finite push: a
  smoothed marker keeps its value, a raw one holds nothing a rule can match. A `sum` keeps its own
  history per subject (`tw_core::WindowSum`), bounded by the duration, summed in a fixed order so
  the same ticks give the same sum bit for bit; its duration follows the pack's axis like a
  half-life, and a mismatch is refused when the pair compiles.
- **Explained.** When a rule that read a computed marker fires, the verdict's `why` prints the
  derivation after the witness: `sonar_sweep[sweep >= 1.5 @ 42s; sweep = sum of pings over 20
  seconds = 3]`. Built only for fired rules, like the rest of provenance.
- **C ABI.** `tw_engine_ingest` takes the pushed values only (`tw_config_slot_count`);
  `tw_config_slot_name` names every index, pushed then computed; `tw_engine_marker` reads a computed
  value. See `tw_thalweg.h`, "COMPUTED MARKERS".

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
  C ABI (step 4) applies them. `drift <delta> <lambda>` may end with `restart` or `no restart`
  (`Drift::restart`); without either, the loader picks the core's default (restart on signal).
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

### Host metadata

A host often keeps data next to each marker that only it understands: a game host derives each
marker from its facts (`from: [damage_per_player], as: rate, window: 4, full:
max_hits_per_second`) and lists the flags its read cache refreshes. Rather than a second file
with its own parser, the `.domain` carries it, and the core keeps it **verbatim and never
interprets it**:

```
host cached-flags [regroup, withdraw, flank]
host cached-directives [spawn_scale, gap_scale]

marker kill-rate smoothed by 0.10 weight 0.75 with from damage_per_player, as rate,
                 window 4, full max_hits_per_second
marker assault smoothed by 0.5 with from [kills, damage_dealt], as impulse
marker regime smoothed by 0.15, drift 0.02 1.0 restart with as rate, window 4
```

- **`with <key> <value>, ...`** on a marker (subject or kind marker), always its LAST clause: its
  keys are free words, so a clause after it would read as one more key, and is an error. An entry
  that continues on a later line must start to the right of the `marker` keyword, so a trailing
  comma cannot swallow the next declaration as a key (an error with its line). Keys are names
  (no `.`), unique per marker. A categorical marker may carry metadata: it is not maintenance.
- **`host <key> <value>`** at top level: one entry per line, keys unique per file. Like `window`
  and `score`, `host` only opens a declaration (a marker may be called `host`).
- **Values** are a word (an identifier, dots allowed, keywords allowed), a number (optionally
  negative) or a list of them, possibly empty (`[]`); a list does not nest. A word in quotes is not
  a value.
- **No effect.** Metadata adds no slot, takes no part in compiling a pack, and changes no verdict:
  `Config::from_domain` ignores it, and a domain with and without it scores identically (tested).
  It is the host's, as the decision is the host's when a rule raises a flag.
- **Reading it.** `DomainSpec::slot_meta(slot, key)` and `DomainSpec::host_meta(key)` give a
  `MetaValue` (`Word`, `Number`, `List`). An entity slot exposes its KIND marker's metadata
  (`p1.hull` and `p2.hull` both read `marker hull`'s). Its text form (`Display`) is a word as
  written, a number in its shortest decimal form (`0.10` reads `0.1`, `4.0` reads `4`), a list as
  its items joined by `,` with no space; `MetaValue::items` gives a list's elements, or the scalar
  itself as one item. The C ABI exposes both forms (see "The C ABI").

**Registry.** `DomainSpec` implements `IndicatorRegistry`: a marker name in a `.rules` pack is a
slot name (`d1.state is engaged`, `kill-rate high`), and a categorical slot reports its value set.
`tw_lang::compile_with_domain(rules, domain)` parses both and returns the spec with the
compiled pack; `DomainSpec::slot_index` and `DomainSpec::value_code` let a host resolve names and
codes once at load. A kind's marker alone (`state`) is not a slot: it is reached through its
entity (`d1.state`) or a selector (`drone(any) state`).

## The rules surface

```
rule squad_engaged:
  when drone(any) state is engaged over the last 3 seconds
  then add 10 points
  because "A drone has been engaged on every tick of the last three seconds."

rule leader_down:
  when becomes drone(role command) state is destroyed
  then flag on regroup
  because "The squad lost its leader."

rule all_fleeing:
  when drone(all) state is fleeing
  then dampen by 0.5
  because "Every drone is fleeing."
```

(As first sketched, `squad_engaged` read `for at least 3 seconds`; a duration filter only feeds a
temporal operator, so a level rule says it with a window. The window quantifies each tick: some
drone was engaged on every one, not necessarily the same drone. The pack above is compiled by the
`the_documented_rules_surface_compiles` test.)

- **Selectors:** `kind(<entity name>)`, `kind(any)`, `kind(all)`, `kind(none)`, and
  `kind(<attribute> <value>)` (Maloya's `Presence(Kitchen)` becomes `presence(location kitchen)`).
  An attribute selector matching ONE entity is that entity's slot; matching SEVERAL, it reads as
  `any` (on a state: some of them; under `becomes`: one edge each). This is Maloya's reading of
  `Presence(Kitchen)`, and it degrades gracefully: a second kitchen sensor widens the rule instead
  of breaking the build. The alternative, an error, would make a domain edit break packs that
  compiled; a pack that means "every scout" writes it once `all` combines with an attribute (not
  in this step).
- **Filters:** `kind(<pick> where <filter>)` narrows the pick per entity with a test on the same
  entity's other markers: `pilot(any where state is flying) damage above 0.7` is "some flying
  pilot is damaged" (see "Filters" below).
- **Categorical tests:** `<marker> is <value>` and `becomes <marker> is <value>`. The existing
  numeric comparators (`high`, `above N`) stay for numeric markers.
- **A kind with one marker** can omit its name: `drone(any) is engaged`.
- **Selectors in groups:** `group fleet = drone(any) hull` names a slot set once for reuse across
  rules (`any` and `all` both name every matching slot; `none` is refused). A group cannot mix
  numeric and categorical markers, since `is high` and `is engaged` cannot apply to the same set,
  nor categorical markers of different value sets. A categorical group is tested with `any of g is
  engaged`, `all of g are engaged`, `none of g is engaged`.
- **Only against a domain.** A selector compiles with `compile_with_domain` (or against a
  `DomainSpec`); against a registry written in code it is an error saying a domain is required.
- **Kind names come from the domain.** Thalweg knows no kind: `drone` is the template's
  placeholder, and a host declares its own (`kind interceptor:` in a game, `kind card:` in fraud,
  `kind presence:` in a home). A kind name follows the identifier rule (`[A-Za-z][A-Za-z0-9_-]*`,
  lowercase with hyphens recommended, like `kill-rate`) and must not collide with a marker, a group
  or a keyword of the language (`any`, `all`, `none`); a collision is a compile error. (The
  `.domain` parser refuses the first and the last; the `.rules` resolver refuses a group named
  like a kind, an entity or a slot.)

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
| `pilot(any where state is flying) damage high` (a state) | `OR_i (F_i and T_i)` over the pilots, `F_i` the filter and `T_i` the test on pilot `i` |
| `becomes pilot(any where state is flying) damage high` (an event) | `{ becomes (F_1 and T_1) or ... }`, one edge per pilot |
| `pilot(all where ...)` / `pilot(none where ...)` | `(OR_i F_i) and AND_i (not F_i or T_i)` / `not OR_i (F_i and T_i)`; under `becomes`, the edge of that state |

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
quantified state, so it fires on the first loss only. (As built, the per-entity reading applies
when the selector is the whole state of the `becomes`; a parenthesis or a compound state, such as
`becomes drone(any) state is destroyed and kill-rate high`, takes the edge of the state as
written. The timeline above is the `the_three_drone_timeline` test.) A cumulative "each has become engaged at some
point" would need a new keyword (`each`), left out until a host needs it.

### Filters

```
rule flying_and_hit:
  when pilot(any where state is flying) damage above 0.7
  then flag on cover-me
  because "A flying pilot is badly damaged."
```

**Why.** A host's entity set is rarely full: a solo game has one pilot in a domain that declares
three slots, a squad loses members. Entities are static, so the empty slots still exist and still
hold a value every tick; a host cannot push NaN for them (the C ABI refuses non-finite values), so
it pushes a resting state (`absent`, listed first so an unpushed slot reads it) and whatever number
it has. A rule then needs to say "among the pilots that are flying", and the obvious spelling, two
selectors, says something else: `pilot(any) state is flying and pilot(any) damage above 0.7` fires
when p1 flies intact while the empty slot p2 reads damaged. The filter reads both tests on the SAME
entity.

**Grammar.** `<kind>(<pick> where <filter>) [<marker>] <test>`, `<pick>` any of the picks above.
The filter is `<marker> is <value>` or `<marker> high | strong | above N | below N` on a marker of
the kind, combined with `not`, `and`, `or` and parentheses. That is the whole of it, on purpose:
the filter is one entity's test on one tick, so windows, groups, selectors and events have no
meaning inside it, while the boolean connectives cost nothing (they expand per entity like a single
test) and cover the cases hosts have (`state is flying or state is docked`, `not state is
destroyed`). `below N` is a strict `<`, read per entity as the test or in the filter:
`pilot(any where state is flying) hull below 0.35` is "some flying pilot has hull < 0.35".

**How it compiles** (no engine change), with `F_i` the filter on entity `i`'s slots and `T_i` the
test on its slot, entities in slot order:

| Selector | As a state | Under `becomes` (selector alone) |
|---|---|---|
| `any where F` | `OR_i (F_i and T_i)` | `{ becomes (F_1 and T_1) or ... }`: one edge per entity |
| `all where F` | `(OR_i F_i) and AND_i (not F_i or T_i)` | the edge of that state |
| `none where F` | `not OR_i (F_i and T_i)` | the edge of that state |
| `<entity> where F` | `F and T` | the edge of `F and T` |
| `<attribute> <value> where F` | one match: as an entity; several: as `any` | the same |

The events follow "Quantifiers on events": `any` quantifies the event, so each entity has its own
edge of `F_i and T_i`. A pilot that takes off already damaged fires (the filter changed last), a
flying pilot whose damage crosses fires (the test changed last), and another pilot taking off
intact makes no edge for anyone. `all` and `none` take the edge of the filtered state.

**`all` with nobody passing the filter.** Logic says `all where F` is vacuously true when no entity
passes `F`. In a game that reads badly: `pilot(all where state is flying) damage high` would hold,
and its `becomes` would fire, at the moment the last pilot lands. So `all where F` also requires one
entity to pass `F`, which is what `all` over a set already does (it needs a member). A pack that
wants the vacuous reading writes it: `pilot(all where state is flying) damage high or pilot(none)
state is flying`. `none where F` keeps its plain reading and holds when nobody passes `F` ("no
flying pilot is damaged" is true with nobody flying).

**Groups refuse a filter** (a parse error, and a compile error for a group built in code): a group
is a fixed slot set named once, a filter changes every tick, and a group's quantifier comes later
(`any of g`), so no single slot set would mean the filter. The filter goes in the rule.

**Checks**, each naming the rule: a filter marker the kind does not declare (listing its markers),
`is` on a numeric marker, a comparator on a categorical one, a value the marker does not declare
(listing them). A filter error names the marker as a selector would (`pilot(any) state`).

**Provenance.** A level `any` lists each entity's branch and names the tested slot of the ones that
hold: `((p1.state is flying and p1.damage>=0.7) or (p2.state is flying and p2.damage>=0.7) or
(p3.state is flying and p3.damage>=0.7)) (matched p2.damage)`. An edge names its entity like any
per-entity edge: `or#1(becomes (p2.state is flying and p2.damage>=0.7))`. `all` and `none` render
their expansion. (The `any` expansion carries a marker the evaluator ignores, a one-item `or`
around the branches, which no written pack can produce; `Condition::per_entity_any`.)

The tests are in `crates/tw-lang/tests/entity_selectors.rs` (`a_filter_correlates_...`,
`all_and_none_with_a_filter_...`, `filtered_events_take_per_entity_edges`).

### Encoding and checks

- **Codes:** a categorical value is stored as its index in the value set. `Snapshot.markers` stays
  a `Vec<f64>`, so the layout does not change.
- **Type checks at compile time:** an unknown value is an error listing the valid ones
  (`is engagd` → "expected one of searching, engaged, fleeing, destroyed"); `is <value>` on a
  numeric marker, or `high` / `above` on a categorical one, is an error; a selector matching no
  entity is an error.
- **Refused on categorical markers:** smoothing, drift tracking and score weights. A categorical
  marker feeds rules, not the fused base.
- **Provenance:** the expansion keeps the slot names, so the explanation names the entity that
  matched, not only the rule. As built: `or#2(becomes d3.state is destroyed)` for one edge,
  `or#0,1(becomes d1.state is destroyed; becomes d2.state is destroyed)` for two on one tick (the
  rule fires once), `becomes all[d1.state, d2.state, d3.state] is engaged` for a quantified state,
  and `any[d1.state, d2.state, d3.state] is engaged (matched d2.state)` for a level `any`.
- **Determinism:** the slot order is the declaration order; quantifiers iterate it in that order.

## The C ABI

- `tw_config_from_domain(const char *text, char *err, size_t cap)` builds a configuration from a
  `.domain` text, replacing a hand-written sequence of `tw_config_add_*` calls (which stay, for
  hosts that build domains in code).
- `tw_config_slot_index(cfg, "d3.state")` and `tw_config_value_code(cfg, slot, "engaged")`
  resolve names once at load; the host then pushes codes in the value array like any other value.
- Header, smoke test and tw-ffi version follow the usual rules (a minor bump in 0.x).

As built (step 4, tw-ffi 0.4.0):

```c
TwConfig *tw_config_from_domain(const char *text, char *err, size_t err_cap);
int32_t tw_config_slot_index(const TwConfig *cfg, const char *name);
int32_t tw_config_value_code(const TwConfig *cfg, int32_t slot, const char *value);
```

- **One marker per slot, in slot order.** Marker index `i` is slot `i` (value array of
  `tw_engine_ingest`, index of `tw_engine_marker`). Hosts push every slot, every tick, in slot
  order.
- **Maintenance from the text.** Numeric: `smoothed by` gives a smoothed marker with that alpha,
  otherwise raw; `weight` (default 0); `drift` points the detector at that slot, restarting on
  signal unless the text says `no restart`. Categorical: raw, weight 0, no drift. Window and score
  smoothing come from the text's `window` and `score smoothed by` (step 5, tw-ffi 0.4.1), and keep their defaults
  (64 ticks, 0.25) when it does not declare them; `tw_config_set_window` and
  `tw_config_set_score_alpha` still override them, so a host built from a `.domain` needs no setter
  call.
- **The config keeps the `DomainSpec`**, and `tw_engine_create` compiles the pack against it, so
  selectors and `is <value>` work through the ABI and the provenance names entities and values
  (`contact[any[alpha.state, bravo.state, charlie.state] is engaged (matched bravo.state) @ 1s]`).
  A config built with `tw_config_new` has no domain: a selector in its pack is the core's "needs a
  domain declaration" error.
- **Lookups.** `tw_config_slot_index` is -1 for an unknown name, a kind marker alone (`state`) or a
  config without a domain; `tw_config_value_code` is -1 for an unknown or numeric slot, an unknown
  value or a config without a domain. Both return -1 on a NULL argument.
- **Ingestion refuses a bad code.** A categorical slot must hold an integral code of its value set
  (`0 .. n-1`); anything else (2.5, -1, n) makes `tw_engine_ingest` return false and change
  nothing, as a NaN does, since it would match no value.
- **A domain config keeps its slots.** `tw_config_add_marker` and `tw_config_add_smoothed_marker`
  return -1 on it; `tw_config_track_drift` refuses a categorical slot and otherwise replaces the
  drift the text declared.
- **Host metadata** (tw-ffi 0.5.0). Six reads, for a slot and for the domain level:

  ```c
  int32_t tw_config_slot_meta(const TwConfig *cfg, int32_t slot, const char *key, char *buf, size_t cap);
  int32_t tw_config_slot_meta_count(const TwConfig *cfg, int32_t slot, const char *key);
  int32_t tw_config_slot_meta_item(const TwConfig *cfg, int32_t slot, const char *key, int32_t index,
                                   char *buf, size_t cap);
  int32_t tw_config_host_meta(const TwConfig *cfg, const char *key, char *buf, size_t cap);
  int32_t tw_config_host_meta_count(const TwConfig *cfg, const char *key);
  int32_t tw_config_host_meta_item(const TwConfig *cfg, const char *key, int32_t index, char *buf,
                                   size_t cap);
  ```

  `_meta` copies the whole value as text (the `Display` form: a scalar such as `as` or `window`
  in one call); `_count` and `_item` read a list element by element (a scalar counts 1 and is its
  own item 0), so a C++ host never splits a string. A single comma-joined form would have been one
  function fewer, but would push a splitter onto every host for every list; a count and index
  alone would make the common scalar a two-call read. The text calls return the length of the
  whole text excluding the NUL even when truncated, like `snprintf` (a result `>= cap` means
  retry with `result + 1`; `buf` NULL and `cap` 0 measures); `buf` is NUL-terminated whenever it
  is non-NULL and `cap > 0`, the empty string on -1. Every call returns -1 for an absent key, an
  unknown or negative slot, an out-of-range index, a config without a domain, or a NULL `cfg` or
  `key`. They are reads, and a config stays readable whatever happens to an engine built from it
  (a poisoned engine included).
- **Drift restart.** `drift D L no restart` gives `restart_on_signal = false`, as
  `tw_config_track_drift(..., false)` would; `restart` or nothing keeps `true`.
- **Errors.** NULL, invalid UTF-8 or a `.domain` error gives NULL and a message in `err`
  (`domain error (line 4): entity 'd1' is of unknown kind 'tank': expected one of drone`), with
  the ABI's usual buffer guarantee: `err` is NUL-terminated whenever it is non-NULL and `cap > 0`,
  the empty string on success.

## What Thalweg ships, and what the user writes

| Thalweg | The Thalweg user |
|---|---|
| The `.domain` grammar, its parser and its compile-time checks | Their domain: kinds, entities, markers |
| `examples/domains/template.domain`, annotated | The `.rules` pack compiled against it |
| A native Rust template: `crates/tw-markers/examples/domain_template.rs` | How the game or service turns observations into values |
| `tw_config_from_domain` for C and C++ hosts | Their facts and derivations (a game host's derivation verbs stay host side) |
| Host metadata kept verbatim (`with`, `host`) and its C reads | What the metadata means: the core never reads it |

## The template and the worked example

As built (step 5):

- [examples/domains/template.domain](../examples/domains/template.domain) and
  [template.rules](../examples/domains/template.rules): a generic squad (kind `drone`, four entities
  with a `role` attribute, a categorical `state`, a smoothed numeric `damage`, two weighted subject
  markers, one with drift and an explicit `restart`, `window` and `score smoothed by`, a `with`
  clause on a kind marker and on a subject marker, a `host` line), every construct explained in
  comments, and a pack using every selector form (any, all, none, by name, by attribute, `becomes`
  on any and all, `becomes (... any ...)`, groups from selectors, categorical `is`, and since
  2026-10-03 a `where` filter), one commented rule each.
- The native Rust template, [crates/tw-markers/examples/domain_template.rs](../crates/tw-markers/examples/domain_template.rs)
  (`cargo run -p tw-markers --example domain_template`): it embeds the pair with `include_str!`,
  builds `Config::from_domain` and `MarkerDomain`, resolves slot and value names once, pushes a
  ten-tick scenario and prints each verdict with its explanation. A Rust host needs no `Domain`
  impl of its own, and runs the same engine a C host reaches through `tw_config_from_domain`.
- The generic domain itself lives in its own crate, `tw-markers`, next to `tw-gambling` and
  `tw-fraud`: it is a domain, so it stays out of `tw-core`, and a Rust host depends on it without
  pulling in the C ABI. It first lived in `tw-ffi`; a Rust game host's integration showed it
  depending on the C layer only for this domain, so it moved. `tw-ffi` re-exports it as
  `tw_ffi::domain`, so existing imports keep working.
- [examples/domains/watch.domain](../examples/domains/watch.domain) and
  [watch.rules](../examples/domains/watch.rules): tw-scaphe's patrol domain (a hand-written
  registry and `Domain` in Rust) converted. The vessels become entities of a kind `vessel` with a
  categorical state (the game's combat states, plus `lost` and `absent`), the `loss` impulse
  becomes the edge `becomes vessel(any) state is lost`, the constants become clauses, and `sweep`
  (a count of pings over twenty seconds) stays a subject marker the host computes and pushes,
  since counts stay out of rules.
- `crates/tw-markers/tests/domain_examples.rs` compiles both pairs and replays the template scenario
  and a patrol scenario with asserted flags, so neither can rot.

## When the group is larger than the table

Reported by a game host on 2026-10-03: its patrol domain declares three vessels, so a larger
reinforcement patrol is only partly visible to the director, and nothing says so. Static entities
are a decision (see "Decisions"), so the table will not grow at runtime; what matters is that a host
never truncates in silence.

- **Declare a margin.** Declare a few more entities than the usual group, and push the unused ones
  in a resting value that rules ignore (an `absent` state). A slot costs one value per tick.
- **Report the overflow.** When a group has more members than declared entities, the host logs it
  (once per group, not every tick), and its tests cover the case. Thalweg cannot see members the
  host does not push, so this check can only live on the host side.
- **Or make it another subject.** A reinforcement that acts as its own group can be its own subject,
  with its own entities and verdict.
- **Many anonymous members are not entities.** A school of fish (dozens of members that come and
  go, none worth naming in a rule) is described by aggregate subject markers: how many, how
  spread out, how close the nearest is. Entities are for members a rule names or selects (the
  leader, a wing, the scouts).
- **Reuse the slot of a lost member.** Members die and others arrive, so a table sized for the
  members alive at once fills up with `lost` slots over a long session. Once a member's `lost`
  state has been pushed (the pack's `becomes ... is lost` has fired), its slot can go to the next
  newcomer, which the rules read as a fresh `patrolling` member. Reusing a slot is not a loss and
  not an arrival of anything the rules test, so the pack needs no rule for it; the host's test
  checks that reclaiming a slot raises no `lost` edge.

What the reporting host did (2026-10-03): all its reinforcements, scheduled waves and squads the
director calls, land in ONE patrol, and a lost vessel kept its slot, so from the fourth arrival the
director saw nothing, silently. It now declares five vessels instead of three (its theme's patrols
have one or two), reuses the slot of a vessel whose loss has been pushed, and logs an overflow once
per patrol. Its reinforcements were already their own subject (one account after the theme's
patrols); one subject per squad would need dynamic patrols on the host side and is deferred.

## Declare only what a rule reads

The mirror case, from the Unreal host's migration (2026-10-03): its squads have pilots (three
slots, each with a crew, a state and a rate) and drones (up to twenty-four slots, three markers
each), and it declared and fed both, because both exist in the game. The pack reads the pilots
(`pilot(any where crew is human and state is flying) rate below 0.35` is a condition its C++
aggregates could not express) and reads no drone: the migration was "re-express only", so no rule
names or selects one. The drone slots cost 72 values per squad per tick, pushed at 1 Hz for up to
sixteen squads whether a squad has four drones or twenty, kept for the length of the window and
written to every recording, and buy no verdict.

- **An entity earns its slots with a rule.** "Many anonymous members are not entities" (above)
  is not only about members that come and go: it also says that a member no rule reads is noise in
  the window, however stable its identity. A kind should be declared when the first rule needs it,
  and the twenty-four drone slots should go unless the next design pass writes a drone rule. The
  pilots stay: three slots a rule already reads, with an explanation that names the pilot.
- **The size of the table is a design question, not a data question.** A domain is not a schema
  of the game state; it is the set of facts the director reasons on. The Unreal plugin's generator
  ([unreal-plugin.md](unreal-plugin.md)) should therefore not emit a kind for every Blueprint it can
  see, and a host that migrates an existing registry should not reproduce every aggregate as an
  entity.
- **What the C++ keeps.** The migration removed the host's domain parser (about 530 lines), not its
  business logic: `crew-size`, the `full` constants and the derived values are still computed and
  pushed by the host. Counts stay out of rules by design; derivations now have their place in the
  `.domain` (computed markers, tw-ffi 0.8.0, "Computed markers" above), which the host's next
  step can adopt.

## Non-goals

- Dynamic entities (runtime membership), cross-subject joins and windowed counts in rules. These
  stay out for the reasons in [rules-dsl.md](rules-dsl.md) (non-goals) and [analysis.md](analysis.md).
  Counts and arithmetic are computed in the domain instead ("Computed markers" above,
  [computed-markers.md](computed-markers.md)).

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
- (Step 3) An attribute selector matching several entities reads as `any` (see "The rules
  surface").

## Decisions taken on 2026-10-03

- Selectors take a per-entity filter, `kind(<pick> where <filter>)`, so a rule can skip the slots
  a host does not fill (see "Filters"). `all where F` needs one entity passing `F`; a group refuses
  a filter.
