# Rules DSL

A small declarative language for the combination layer of Thalweg. It does not recompute the
indicator time-series (that stays in the domain layer, in Rust) and it is not a second engine:
it is a front end that parses to an AST and reduces onto the existing `RulePack<K>` plus a tiny
tree-walker in `tw-core`. It ships in WASM with the core, so the visualization tool can parse and
evaluate a rule live in the browser.

This is the Maloya lineage. It has two layers over ONE grammar, parser, resolver and evaluator:

- a LEVEL layer (the classic one): a rule fires WHILE a boolean/windowed combination of markers
  holds. The gambling pack uses only this layer, and it is unchanged.
- a TEMPORAL layer (Maloya, added 2026-07-16): a rule fires ON THE INSTANT a Maloya EVENT fires,
  where events are built from operators derived from Allen's interval algebra (`becomes`,
  `occurs while`, `during`, `no ... during` (absence), `precedes`, `overlapping`, `{ or }`,
  `{ and }`).

The temporal layer does NOT break the "no CEP over raw events" principle. It reasons over the
timeline of already-computed marker STATES (the snapshot window of ticks), never over raw domain
events. A STATE is a level condition over markers (something that HOLDS over an interval); an
EVENT is an instant derived from how those states start, stop and superpose across ticks. So the
DSL still only combines already-computed scalars - it now also expresses their temporal structure.
The two sorts (state vs event) are distinct in the AST and checked at parse/resolve time, so an
operator fed the wrong sort (a state where it needs an event, or vice versa) is a compile error.

## What it is and is not

- It references MARKERS by name. Markers are the per-tick outputs of a domain's indicators
  (`rapid-losses`, `drift`, `amount-anomaly`, ...). The DSL never recomputes them.
- Indicator maths (rolling windows, baselines, slope, Page-Hinkley) stays in the domain layer,
  in Rust. The DSL combines already-computed scalars, and (temporal layer) their history across
  ticks - it never touches a raw domain event.
- It is domain-agnostic. Gambling and fraud use the SAME grammar, parser, resolver, evaluator
  and AST. Only marker names, the time unit, and the optional channel/alert blocks differ. See
  `rules/gambling.rules` and `rules/fraud.rules`. The gambling pack is level-only; the fraud pack
  uses the temporal layer (`new_payee_spree` is a `precedes within` event rule).

## CEP boundary (what this is not, and will not become)

The temporal layer looks CEP-shaped, so the boundary is worth stating outright: this is a
temporal COMBINATION layer over pre-computed markers, not a complex-event-processing engine, and
it is not meant to grow into one.

The dividing line is the INPUT. A CEP engine matches patterns directly over a stream of typed
events with attributes (`Deposit`, `BetLost { stake }`, ...). This layer only ever sees a per-tick
vector of already-computed scalar MARKERS (`Snapshot { seconds, markers, drift_rising }`), at the
domain's tick grain (a closed day for gambling - `tw-gambling`'s DSL path pushes one `Snapshot` per
closed day). The domain folds raw events into features and indicators BEFORE the DSL runs, so a rule
can say "drift rising while intensity high" but never "a `Deposit` then three `BetLost` of
increasing stake". That blindness is the point: it is what keeps the language domain-agnostic and
every fired point explainable.

What a real CEP adds and this does NOT have:

- Event model: typed events with named attributes; sub-tick ordering; BINDINGS across matched
  events (`A.amount < B.amount`, "same card"). The DSL sees anonymous scalars - none of this is
  expressible.
- Pattern operators: Kleene / repetition (`A{2,5}`, `A+`), relaxed vs strict contiguity
  (`followedBy` vs `next`), configurable skip/consumption policies, and absence over the RAW event
  stream ("event A not followed by event B within T"). Here: binary Allen operators plus `and`/`or`,
  and one absence operator (`no E during S`) - but over the marker-STATE timeline, not raw events,
  and with no repetition, contiguity modes or skip policies.
- Windows and aggregation IN the language: sliding / tumbling / session windows, `count/sum/avg
  within T`. Here all aggregation lives in the domain indicators, in Rust.
- Time semantics: timers that fire on time passing with no event ("A not followed by B within 5
  min"); event-time vs processing-time; out-of-order arrival, watermarks, late data. Evaluation is
  tick-driven and assumes ordered replay.
- Partitioning / correlation: a DSL-level `partition by`, and JOINS across subjects (fraud rings,
  collusion). The engine partitions per subject; the DSL cannot see across subjects.
- Execution: incremental NFA evaluation with bounded partial-match state, instead of re-walking the
  retained snapshot window each tick.

The decision: do NOT chase these. Full CEP is a different engine with different guarantees, and it
would cost this core its defining properties - deterministic replay, per-point explainability, the
domain-agnostic marker abstraction, and the no-dependency WASM build. The sanctioned escape hatch is
unchanged: raw-event order/absence logic lives in a domain INDICATOR (Rust), which exposes its
result as one more marker the DSL combines. If in-DSL raw-event patterns ever become a real
requirement, the bounded move is typed events + a small per-partition NFA (quantifiers, absence)
whose match still emits a marker/bonus into the same `fuse` (so explainability survives) - not the
adoption of a general CEP runtime.

## Grammar (EBNF)

```ebnf
program    = [ timebase ] { "bonus" "cap" number | group | rule | channel | alert } ;
timebase   = "timebase" ( "seconds" | "milliseconds" | "units" ) ;   (* default: seconds *)
group      = "group" ident "=" "[" ident { "," ident } "]"
           | "group" ident "=" selector [ ident ] ;   (* domain only; not "none", no "where";
                                                         marker optional for a one-marker kind *)
rule       = "rule" ident ":" "when" trigger "then" effect [ hold ] "because" string ;
hold       = "for" number timeunit ;                  (* event rules only; above 0 *)
channel    = "channel" ident ":" "weights" "{" weight { "," weight } "}"
                                 "actionable" "when" condition ;
weight     = ident number ;
alert      = "alert" "=" ident { "or" ident } [ "present separately" ] ;

(* a rule fires WHILE a level condition holds, OR on the INSTANT a Maloya event fires *)
trigger    = event | condition ;

(* ---- LEVEL layer (classic; unchanged) ---- *)
condition  = disj ;
disj       = conj { "or" conj } ;
conj       = term { "and" term } ;
term       = [ "not" ] atom [ window ] ;
atom       = predicate | "(" condition ")" ;

window     = [ "at least once" ] "over the last" number unit
           | "sustained over" number "days" ;        (* sugar: maps to Days *)
unit       = "event[s]" | "day[s]" | timeunit ;      (* event/day counts must be whole *)

predicate  = marker comparator
           | marker "is" value                       (* categorical marker only *)
           | selector [ ident ] test                 (* domain only; see "Entity selectors" *)
           | "any of" ident "is" ( "high" | value )  (* value: categorical group only *)
           | "all of" ident "are" ( "high" | value )
           | "none of" ident "is" ( "high" | value )
           | "drift rising"
           | marker "above population quantile" number
           | "score" ">=" number                     (* channel score, not a marker *)
           | "score above population quantile" number ;
comparator = "high" | "strong" | "above" number      (* numeric marker only *)
           | "below" number ;
value      = ident ;                                 (* one of the marker's declared values *)
selector   = ident "(" pick [ "where" filter ] ")" ; (* a kind of the domain *)
pick       = "any" | "all" | "none"
           | ident                                   (* an entity of the kind *)
           | ident ident ;                           (* an attribute and its value *)
test       = comparator | "is" value ;
filter     = fconj { "or" fconj } ;                  (* per entity, on its own markers; see
                                                        "Filters" *)
fconj      = fterm { "and" fterm } ;
fterm      = "not" fterm | "(" filter ")" | ident test ;  (* ident: a marker of the kind *)
effect     = "add" number "points" | "dampen by" number | "flag on" ident
           | "set" ident "to" [ "-" ] number ;      (* a named number for the host *)

(* ---- TEMPORAL layer (Maloya / Allen); operators are left-associative ---- *)
state      = condition [ duration ] ;                 (* something that HOLDS over an interval *)
duration   = "for at least" span | "less than" span ; (* run-length filter on the state *)
event      = "becomes" state                          (* rising edge of a state -> an instant  *)
           | "becomes" selector [ ident ] test [ duration ]
                                                      (* the selector IS the state: "any" is one
                                                         edge per entity; see "Entity selectors" *)
           | event "occurs" "while" state             (* first tick event fires within a state run;
                                                         no bound: an event has no length *)
           | state "occurs" [ bound ] "while" state   (* first partial superposition of two states *)
           | event "during"      state                (* EACH time event fires while state holds *)
           | "no" event "during" state                (* absence: event fires at NO tick of the run *)
           | event "precedes"    [ bound ] event      (* first immediately precedes then *)
           | state "overlapping" [ bound ] state      (* first starts, second starts during it, ... *)
           | "{" event { "or" event } "}"             (* fires when any sub-event fires *)
           | "{" event { "and" event } "}"            (* fires once every sub-event has fired *)
           | "(" event ")" ;
bound      = "within" span                            (* upper bound on the composition span *)
           | "by" span                                (* precedes: lower bound on the gap *)
           | "for" span ;                             (* overlapping / occurs: lower bound *)
span       = number timeunit ;
timeunit   = "millisecond[s]" | "second[s]" | "minute[s]" | "hour[s]" ;   (* one table: spans and windows *)
```

### Lexical rules

- `number` is decimal digits with an optional fraction: `12`, `0.7`, `3.`. There is no exponent
  (`1e5` is rejected with a message saying so) and no leading `.` (`.5` is not a number). A number
  must end at a space or a symbol: `5points` and `0.7then` are errors, not a number followed by a
  word. A literal too large to be finite (hundreds of digits) is rejected: `inf` would poison the
  score (`dampen by inf` next to `dampen by 0` makes the dampen product NaN).
- A number is non-negative everywhere except the value of `set .. to`, which takes an optional
  leading `-` (`set wave_delay to -2`): a directive means whatever the host says, so an offset may
  be negative. Points, dampen factors, counts, spans, thresholds and quantiles are magnitudes, and a
  `-` there is a parse error rather than a silent sign flip.
- `string` is `"` to the next `"` on the same line, taken verbatim: there are no escapes, so a
  `because` text cannot contain a `"` or a line break.
- `ident` is `[A-Za-z][A-Za-z0-9_-]*`, optionally followed by `.`-separated segments of the same
  shape: `d1.state` is one name, the slot of entity `d1`'s marker `state` in a domain declared by
  a `.domain` file (see [entities.md](entities.md#grammar-of-domain-as-built)). A `.` continues a
  name only when a letter follows it, so `0.3` is still a number and `a.` is an error. Keywords
  are not reserved. The same lexer reads `.domain` files.
- `#` starts a comment to the end of the line. A line ends at `\n`, `\r\n` or a lone `\r`, so error
  line numbers are right whatever editor wrote the pack. Non-ASCII text is fine in strings and
  comments; anywhere else it is an error naming the actual character.

`high` means value >= 0.35 (the explanation threshold); `strong` means >= 0.70; `above N`
means >= N; `below N` means < N, strictly (a value equal to N is not below it), and its provenance reads
`hull<0.35`. A NaN marker is never high, above or below (every comparison against it is false),
which is why `below N` is its own comparator and not sugar for `not ... above N` (that negation
would call a NaN below; the C ABI refuses non-finite values anyway, so only an in-process host can
push one). Under a selector it is per entity like any test: `pilot(any where state is flying) hull
below 0.35` is "some flying pilot has hull < 0.35". `none of g is high` is defined as the
negation of `any of g is high`, so a NaN member makes neither of them lie. The two
window forms parse to the same node; `sustained over N days` is gambling-friendly sugar for
`over the last N days`.

### Window quantifier: `over the last` vs `at least once over the last`

A bare window is UNIVERSAL, as it always was: `x high over the last 5 events` means x was high on
every one of those five ticks. It asks *is this the situation*, which is the right question for a
sustained level.

`at least once` makes it EXISTENTIAL: one qualifying tick anywhere in the span is enough. It asks
*has this happened lately* - a question no level condition could put before, because the temporal
operators reason on impulses, so a state that merely flickered inside the window was invisible
unless it happened to be up on the tick being evaluated.

The two edge cases follow the quantifier, on the principle that a window nothing can be true in is
false rather than vacuously true:

| Case | `over the last` (universal) | `at least once over the last` (existential) |
|---|---|---|
| Zero-length span (`0 events`, `0 seconds`, ...) | true (nothing contradicts it) | **false** (nothing can occur in it) |
| Window shorter than the span | false (refuses to answer) | **evaluated over the ticks that exist** |

For a span in time units (`minutes`, `hours`), "shorter than the span" means the oldest retained
tick is younger than the cutoff (`now - span`): `x high over the last 10 minutes` with a single
tick in the window is false, as `x high over the last 10 events` would be. This holds whether the
history is short because the session is young or because the host's window cap trimmed it, so the
cap must be wide enough to reach back over the longest time span a pack asks for. The ticks judged
are those stamped at or after the cutoff (`seconds >= now - span`, so a tick exactly at the cutoff
is judged); an older tick only proves coverage.

A window may be nested in another's condition: `(x high over the last 2 events) over the last 3
events`. The inner window is evaluated as of each tick the outer one visits, over the history up
to that tick, so it needs its own span of history behind the oldest visited tick.

The partial-window rule keeps the existential predicate monotone as a session fills up: a rule that
fired at tick 3 does not un-fire at tick 4. Neither reading introduces a timer - both are pure
functions of the window the host maintains.

`sustained` says universal in its own name and takes no prefix.

### Categorical markers: `<marker> is <value>`

A marker is either NUMERIC (a magnitude, tested with `high` / `strong` / `above N` / `below N` /
`above population quantile Q`) or CATEGORICAL, with an ordered value set the domain declares
through its registry (`IndicatorRegistry::marker_values`). A categorical marker is tested with `is`:

```
rule leader_engaged:
  when becomes state is engaged precedes within 5 seconds becomes state is destroyed
  then flag on regroup
  because "Engaged, then lost within five seconds."
```

`state is engaged` is a level predicate like any other, so it goes everywhere a state goes: in a
level rule, under `not`, `and` / `or`, a window (`over the last N events`, `at least once`), a
duration filter (`for at least t`), as an operand of the temporal operators, and under `becomes`,
whose rising edge is then "the marker took that value" (with no earlier tick, a value that holds
counts as an edge, as for every state, provided the window holds the whole history: see
"`becomes` at the window's edge").

- **Codes.** The snapshot carries a categorical marker as a CODE: the index of its current value in
  the declared set, as an `f64` (`0.0` for the first value, `1.0` for the second, ...).
  `Snapshot.markers` keeps its layout; the host pushes codes like any other value.
- **Exact, NaN-safe equality.** `state is engaged` is `marker == code`, exactly. A NaN or a
  non-integral value (`1.5`, `1.0000001`) in the slot matches NO value, rather than the nearest
  one, so `not state is engaged` holds over it. A slot the snapshot does not carry reads `0.0`
  through `EvalCtx::marker`, which is the FIRST value's code: a host must push every slot.
- **Grammar.** `is` after a marker name was a parse error before, and the group aggregators (`any
  of g is high`, `none of g is high`) consume their own `is`, so no existing pack changes meaning. The
  value is any word; whether it is declared is a resolution check.
- **Groups.** A group holds markers of ONE type: numeric, or categorical with one value set (a
  mixed group, or categorical members whose value sets differ, is a compile error at the group). A
  categorical group takes `any of g is <value>`, `all of g are <value>`, `none of g is <value>`;
  `is high` stays the magnitude test of a numeric group, except on a categorical group that
  declares a value called `high`, where it is that value.

### Entity selectors: `<kind>(<pick>) <marker> <test>`

Against a domain declaration (`.domain`, compiled with `compile_with_domain`; see
[entities.md](entities.md)), a rule can name the entities of a kind instead of one slot:

```
group fleet = drone(any) hull

rule squad_engaged:
  when drone(any) state is engaged over the last 3 seconds
  then add 10 points
  because "Some drone has been engaged on every tick of the last three seconds."

rule leader_down:
  when becomes drone(role command) state is destroyed
  then flag on regroup
  because "The squad lost its leader."
```

| Pick | Matches | As a state | Under `becomes` (selector alone) |
|---|---|---|---|
| `any` | every entity of the kind | at least one holds | one edge per entity, `{ e1 or ... or en }` |
| `all` | every entity of the kind | every one holds | the edge of "all hold" |
| `none` | every entity of the kind | not one holds | the edge of "none holds" |
| `<entity>` | that entity | its slot | its slot's edge |
| `<attribute> <value>` | the entities declared `with <attribute> <value>` | one match: its slot; several: as `any` | one match: its edge; several: as `any` |

- **Expansion.** Everything resolves at compile time to the slots the selector matches, in slot
  (declaration) order: a one-entity selector becomes the plain slot test (`d1.state is engaged`;
  a numeric one with `add` is a fast-path rule), a several-entity one a quantified predicate over
  the slots, and `becomes <kind>(any) ...` an `{ or }` of per-entity edges. The engine is
  unchanged.
- **The marker** is the kind's marker; a kind with exactly one marker may omit it (`presence(location
  kitchen) is on`). After a selector, `high`, `strong`, `above`, `below` and `is` start the test, so a kind
  marker named after one of them is reachable only by its slot name (`d1.high high`).
- **`becomes` and parentheses.** The per-entity reading of `any` applies when the selector is the
  WHOLE state of the `becomes`: `becomes drone(any) state is destroyed` fires each time one drone is
  destroyed (two on one tick fire once). Anything else is the edge of the state as written:
  `becomes (drone(any) state is destroyed)` fires on the first loss only, and so does a compound
  state (`becomes drone(any) state is destroyed and kill-rate high`, `becomes not ...`, a window).
  A duration filter goes on each entity's edge (`becomes drone(any) state is engaged for at least 3
  seconds`).
- **An attribute several entities share reads as `any`.** It is how Maloya read `Presence(Kitchen)`
  (some presence sensor in the kitchen), and it degrades gracefully: adding a second kitchen sensor
  to the domain widens the rule instead of breaking the build. A pack that means "every one" says
  `all` explicitly, which an attribute cannot express today (see entities.md).
- **Groups.** `group fleet = drone(any) hull` names the matching slots; `any` and `all` both mean
  every matching slot, and `none` is a parse error (it names no slot). A group from a selector is
  used like any other (`any of fleet is high`, `all of states are engaged`).
- **Checks** (compile errors, naming the rule or group): a selector against a registry with no
  domain; an unknown kind (listing the declared ones), an unknown marker of the kind, an omitted
  marker on a kind with several, an entity that is not of the kind, an attribute no entity of the
  kind declares, a value no entity has (listing the values), a kind with no entity; the test must
  fit the marker's type (`is <value>` with a declared value on a categorical marker, a comparator on
  a numeric one). A `.rules` group may not take the name of a kind, an entity or a slot of the
  domain. A kind's marker alone (`state`) is not a slot and stays an unknown marker.
- **Provenance** names slots, so the explanation says which entity matched: a per-entity edge reads
  `or#2(becomes d3.state is destroyed)`, two on one tick `or#0,1(becomes d1.state is destroyed;
  becomes d2.state is destroyed)`, a quantified state `all[d1.state, d2.state, d3.state] is
  engaged`, and a level `any` adds the members that hold on the tick explained: `any[d1.state,
  d2.state, d3.state] is engaged (matched d2.state)`.

#### Filters: `<kind>(<pick> where <filter>) <marker> <test>`

A filter narrows the pick, per entity and per tick, with a test on other markers of the SAME
entity: `pilot(any where state is flying) damage above 0.7` is "some pilot that is flying has
damage above 0.7", not "some pilot flies and some pilot is damaged". It is how a rule skips the
slots a host declares but does not use (a solo game in a three-pilot domain pushes `absent` for the
two empty slots; it cannot push a NaN, which the C ABI refuses).

- **The filter** is `<marker> is <value>` or `<marker> high | strong | above N | below N` on a
  marker of the kind, combined with `not`, `and`, `or` and parentheses (`and` binds tighter than `or`, `not`
  tighter than both). Nothing else of the condition language belongs here: no window, group,
  selector or event, since the filter is one entity's test on one tick. The marker is always named.
- **Expansion**, per matched entity `i` in slot order, with `F_i` the filter on its slots and `T_i`
  the test on its slot (the evaluator is unchanged):

| Selector | As a state | Under `becomes` (selector alone) |
|---|---|---|
| `any where F` | `OR_i (F_i and T_i)` | `{ becomes (F_1 and T_1) or ... }`, one edge per entity |
| `all where F` | `(OR_i F_i) and AND_i (not F_i or T_i)` | the edge of that state |
| `none where F` | `not OR_i (F_i and T_i)` | the edge of that state |
| `<entity> where F` | `F and T` on its slots | the edge of `F and T` |
| `<attribute> <value> where F` | one match: as an entity; several: as `any` | the same |

- **`all` is not vacuous.** `all where F` also needs one entity to pass `F`: `pilot(all where state
  is flying) damage high` does not hold while nobody flies, as `all` over a set needs a member.
  The vacuous reading is written out: `pilot(all where state is flying) damage high or pilot(none)
  state is flying`. `none where F` does hold when nobody passes `F`.
- **Groups** refuse a filter (a parse error): a group is a fixed slot set, a filter changes every
  tick.
- **Checks** as for a test: a filter marker the kind does not declare, `is` on a numeric marker,
  a comparator on a categorical one, an undeclared value; each names the rule.
- **Provenance.** A level `any` lists each entity's branch and names the slot tested on the ones
  that hold: `((p1.state is flying and p1.damage>=0.7) or (p2.state is flying and p2.damage>=0.7))
  (matched p2.damage)`; an edge reads `or#1(becomes (p2.state is flying and p2.damage>=0.7))`.

### `timebase`: what the host's timestamps are counted in

Every temporal bound above is compared against the timestamps the HOST stamps its events with, and
those two have to agree on a unit. `timebase` is where the pack says which one:

```
timebase milliseconds

rule riposte:
  when becomes hit high precedes within 500 milliseconds becomes kill high
  ...
```

Durations are always AUTHORED in human units (`milliseconds`, `seconds`, `minutes`, `hours`, each
also in the singular); the directive only says how to count them out on the host's axis. With
`timebase milliseconds`, `within 2 seconds` compiles to `2000`, and the host is expected to stamp
milliseconds. Seconds is the default and the
identity, so a pack that says nothing behaves exactly as packs did before the directive existed.

**An axis that is not time: `timebase units`.** Some hosts stamp a counter that is not time: a
machine cycle, a game turn, a transaction number, a sample index. Writing `within 3 seconds` there
would mean "3 cycles" while saying something else. With `timebase units`, durations are written in
`units` (`within 3 units`, `for at least 2 units`, `over the last 10 units`, `then add 5 points for 3
units`) and kept as written; a real unit is a compile error ("this pack's timebase is `units`, which
is not time"), and `units` on a time axis is one too. The two can never mix in silence. Witnesses
read `@ 42u`, and `tw_engine_units_per_second` returns -1 (there is no second to convert to). This
is distinct from `over the last N events`, which counts ticks on any axis.

The authored value is scaled first and only then required to be a whole number of axis units, so
`within 0.5 seconds` is `500` under `timebase milliseconds` but a compile error under seconds, and
`500 milliseconds` is likewise refused under seconds (`2000 milliseconds` is fine: it is `2`). A
duration that does not fit the axis (`5000000 hours` exceeds a u32 under either timebase) is also a
compile error, never a silently saturated or truncated bound. Window counts (`events`, `days`) must
be whole numbers: `over the last 2.9 events` is refused rather than read as 2.

It exists because the unit used to be implicit. A host sampling faster than 1 Hz cannot stamp whole
seconds without making every event inside one second simultaneous, so it stamps ticks instead - and
then `within 2 seconds` silently means "2 ticks", which at 4 Hz is half a second. Nothing could
detect that: the pack looked right, the host looked right, and only the rules were wrong. Declaring
the axis makes it checkable, and `tw_engine_units_per_second` is how a host checks it at startup.

Two constraints follow from the parser scaling durations as it reads them: the directive must come
before the first rule (it says so if it does not), and it may only appear once. It is read at
statement position rather than pre-scanned, so a MARKER called `timebase` still parses - keywords
are not reserved in this grammar.

The temporal operators are SORT-CONSTRAINED: `precedes` takes (event, event), `during` takes
(event, state), `overlapping` takes (state, state), and `occurs while` takes (event-or-state,
state) - the state-left form is the two-state superposition, the event-left form is
"event within a run". A mismatch (e.g. `a high precedes becomes b high`, feeding `precedes` a
state) is a parse error, not a silent miss. `becomes <state>` is the one state -> event lift.
`overlapping` needs the two states to co-hold for at least one tick: `second` must start while
`first` still holds, so a state that starts on the tick the other ends (Allen "meets") does not
overlap it, and the overlap a bound measures is the ticks they share.
The lower-bound keyword differs per operator (`by` for `precedes`, `for` for `overlapping` /
`occurs`); `within` is always the upper bound. A bound on `occurs` belongs to the two-state form
only, where it measures the overlap: an event is an instant with no length, so `<event> occurs
while <state>` takes none, and writing one there is a parse error rather than a bound silently
dropped.

`no <event> during <state>` is the ABSENCE operator, the dual of `during` (same (event, state)
sort): it fires WHILE the state holds and the event fired at NO tick of the state's current run.
The window inspected is the state's RAW level run (from onset), so a `for at least N seconds`
filter on the state gates WHEN absence may fire without shrinking that window. This is absence of
an OCCURRENCE (the derived event never fired across the interval), which a level rule cannot state:
a marker staying low is absence of MAGNITUDE, not of occurrence. It still combines only
already-computed scalars and their history - it never inspects a raw domain event - so the
no-CEP-over-raw-events principle holds. The `no` keyword stays unreserved (a marker named `no`
parses as a predicate): it is read as the operator only when an event follows (`no becomes ...`).

### `becomes` at the window's edge

An edge needs a tick before it. The oldest tick of the window has one only when the window holds
the subject's whole history: there it is the first observation, and a state on at it is an edge
(undefined -> true). A host that caps or trims its window says so through
`EvalCtx::window_is_complete` (default `true`: the whole history), and an oldest tick whose
predecessor was trimmed is then NO edge, since a state on there cannot be told from one that was
already on before the window. The same goes further in for a state that needs history to be judged:
`a high for at least 2 seconds` or `a high over the last 2 seconds` cannot be told on the ticks less
than 2 s from the window's edge, so in a trimmed window an edge fires only where the retained ticks
settle both the state now and the state at the tick before. Every operator takes its edges from this one rule, `for <duration>`
holds included. Without it a plateau older than the window "rose" again at the oldest tick on
every tick: `becomes a high precedes within 1 second becomes b high` fired with a 1 s gap when the
true gap was 10 s, and `no becomes b high during a high` broke the moment b's old plateau slid to
the window's edge. The cost is that a trimmed window must keep all that an edge needs, the tick
before it included; `tw-markers` keeps its span as seen from the previous tick, plus one tick, for
that reason.

A state may also outlast the window. `<event> occurs while <state>` and `no <event> during <state>`
ask whether the event has fired since the state came on, and that tick may be long gone. The hosts
of this repository record the answer on each tick (`CompiledPack::fired_in_run`, kept in
`Snapshot::fired_in_run`), so an event that left the window still counts for the run it fired in. A
host that does not record it reads the window alone, and forgets such an event.

Nesting is bounded: an expression may nest at most 64 levels deep (`tw_lang::parser::
MAX_NESTING`), counting each `(` or `{`, each `no` prefix, each temporal operator of an infix chain
(`a precedes b precedes c` is as deep as it is long) and the leaf itself. Past that, the parser
returns a parse error ("expression nested too deeply"). Rule text is untrusted input - hosts hand
it over at runtime, and the WASM build runs on a small stack - and parsing, resolving, evaluating
and dropping a rule all recurse along its tree, so bounding the tree once, at parse time, bounds
every one of them. No hand-written pack comes near the limit. A `.domain` formula is bounded
likewise: 64 levels of parentheses and 256 operations (`tw_lang::domain_spec::MAX_FORMULA_OPS`),
since a chain `a + b + c` makes a tree as deep as it is long.

## AST (Rust, in `tw_lang::ast`)

Domain-agnostic; markers and groups are names, resolved later against the domain registry. The
real types are generic over a `Names` stage (`Parsed` = text, `Resolved` = a marker is a `usize`
index and a group its `Vec<usize>` members); the parameter is elided below for readability.

```rust
pub struct Program {
    pub groups:   Vec<Group>,
    pub rules:    Vec<Rule>,
    pub channels: Vec<Channel>,
    pub alert:    Option<Alert>,
    pub bonus_cap: f64,                               // the `bonus cap N` directive; INFINITY if absent
    pub timebase: Timebase,                           // the `timebase` directive; Seconds if absent
}
pub enum Timebase { Seconds, Milliseconds, Units }    // unit of the HOST's axis; Units is not time
pub struct Group   { pub name: String, pub members: Vec<String>, pub selector: Option<Selector> }
// `drone(any) state`: parsed stage only (Resolved::Selector is uninhabited), expanded to slots.
pub struct Selector { pub kind: String, pub pick: Pick, pub marker: Option<String>,
                      pub filter: Option<Filter> }
// `where state is flying`: per entity, on its own markers, expanded per entity like the pick.
pub enum Filter { Test { marker: String, test: Test }, Not(Box<Filter>), All(Vec<Filter>),
                  Any(Vec<Filter>) }
pub enum Pick { Any, All, None, Entity(String), Attribute { name: String, value: String } }
pub enum Quantifier { Any, All, None }
pub enum Test { Cmp(Comparator), Is(String) }          // resolved, Is carries the code
pub struct Rule    { pub id: String, pub when: Trigger, pub then: Effect,
                     pub hold: Option<u32>,           // `for <duration>`, timebase units
                     pub because: String }
pub struct Channel { pub id: String, pub weights: Vec<(String, f64)>, pub actionable: Condition }
pub struct Alert   { pub channels: Vec<String>, pub present_separately: bool }

// What a rule's `when` is: a LEVEL condition (fires WHILE it holds - the classic behaviour) or
// a Maloya EVENT (fires on the INSTANT it fires). A pack using no temporal keyword yields only
// Trigger::Level, so existing domains are unchanged.
pub enum Trigger { Level(Condition), Event(EventExpr) }

pub enum Condition {
    All(Vec<Condition>),
    Any(Vec<Condition>),
    Not(Box<Condition>),
    // "... [at least once] over the last N <unit>"
    Windowed { inner: Box<Condition>, span: Span, quantifier: WindowQuantifier },
    Pred(Predicate),
}
pub enum Span { Events(u32), Days(u32), Units(u32) }   // time units lower to Units (timebase units)
pub enum WindowQuantifier { Each, AtLeastOnce }        // Each is the default

pub enum Predicate {
    Marker { marker: String, cmp: Comparator },
    Is { marker: String, value: String },             // "state is engaged"; resolved, value is the code
    AnyHigh(String),
    AllHigh(String),
    NoneHigh(String),
    // "any of g is engaged"; resolved, also a selector over several entities (members = slots)
    Quantified { quant: Quantifier, members: String, test: Test },
    Select { selector: Selector, test: Test },        // parsed stage only
    DriftRising,
    AbovePopQuantile { marker: String, q: f64 },
    ScoreAtLeast(f64),                                // "score >= N" (a channel's banded score)
    ScoreAbovePopQuantile(f64),                       // "score above population quantile Q"
}
pub enum Comparator { High, Strong, Above(f64), Below(f64) } // High=>=0.35, Strong=>=0.70, Below is a strict <
pub enum Effect { Add(f64), Dampen(f64), Flag(String), Set { name: String, value: f64 } }

// ---- temporal layer (Maloya / Allen) ----

// A STATE: a level condition, optionally filtered by how long its current run has lasted.
pub struct StateExpr { pub cond: Condition, pub duration: Option<Duration> }
pub enum Duration { AtLeast(u32), LessThan(u32) }      // timebase units; "for at least t" / "less than t"

// A per-operator temporal bound, in timebase units. `within t` (<= t) is the upper bound; the
// lower bound is `by t` for precedes, `for t` for overlapping/occurs.
pub enum Bound { Within(u32), AtLeast(u32) }

// An EVENT: something that fires at an INSTANT. Sort-distinct from StateExpr (see the grammar).
pub enum EventExpr {
    Becomes(StateExpr),                                                    // rising edge of a state
    // "becomes drone(any) state is destroyed": parsed stage only, resolved to an Or of per-entity
    // edges (any), one Becomes (one entity) or the edge of a Quantified state (all / none)
    BecomesSelected { selector: Selector, test: Test, duration: Option<Duration> },
    Occurs      { event: Box<EventExpr>, state: StateExpr },               // first fire within a run
    OccursState { first: StateExpr, second: StateExpr, bound: Option<Bound> }, // first superposition
    During      { event: Box<EventExpr>, state: StateExpr },               // each fire while state holds
    Absent      { event: Box<EventExpr>, state: StateExpr },               // "no E during S": event absent over the run
    Precedes    { first: Box<EventExpr>, then: Box<EventExpr>, bound: Option<Bound> },
    Overlapping { first: StateExpr, second: StateExpr, bound: Option<Bound> },
    Or(Vec<EventExpr>),                                                    // any sub-event fires
    And(Vec<EventExpr>),                                                   // all have fired, first such tick
}
```

Two generalizations from the gambling-only sketch. First, `Windowed { span }` replaced a
`days`-only node: `span` is what makes the same language fit a per-day domain (gambling) and a
per-transaction domain (fraud) - the domain declares its tick, the DSL only expresses it. Second,
`Trigger` lifts a rule's `when` from a bare `Condition` to "level OR event", which is how the
temporal layer bolts on without disturbing the level packs (they are all `Trigger::Level`).

## Evaluation context

The evaluator reads only already-computed values through this trait; each method names a
mechanism the engine already has. Every method except `marker` has a default, so a domain that
uses no windowed/temporal/channel rules implements only `marker`.

```rust
pub trait EvalCtx {
    fn marker(&self, idx: usize) -> f64;                    // this tick's indicator value
    fn drift_rising(&self) -> bool { false }                // Page-Hinkley state
    fn quantile(&self, idx: usize, q: f64) -> f64 { INF }   // calibrated table (unlabelled data)
    fn window(&self) -> &[Snapshot] { &[] }                 // recent ticks, most recent LAST
    fn now_seconds(&self) -> i64 { 0 }                      // current tick, in timebase units
    fn window_is_complete(&self) -> bool { true }           // window() is the whole history (nothing trimmed)
    fn score(&self) -> f64 { 0.0 }                          // a channel's banded score
    fn score_quantile(&self, q: f64) -> f64 { INF }         // population quantile of the score
}

// One tick's already-computed values, built by the domain from its indicator vector + history.
pub struct Snapshot {
    pub seconds: i64,        // this tick's host timestamp, in TIMEBASE UNITS (Span::Units windows, witness time)
    pub markers: Vec<f64>,   // marker values, indexed exactly as the registry indexes them
    pub drift_rising: bool,  // the drift detector's state at this tick
}
```

`Windowed { inner, span }` re-evaluates `inner` over the snapshots covered by `span` and
requires it to hold across them (consecutive ticks for `Events`/`Days`, within the duration
for `Units`). This reuses the existing sustained mechanism. `DriftRising` reads the
detector. `AbovePopQuantile` reads the loaded table. `ScoreAtLeast` / `ScoreAbovePopQuantile`
read `score` / `score_quantile`.

The TEMPORAL layer (`eval_event`) walks `window()` - the timeline of `Snapshot`s - and reports
whether the event fires at the current (last) tick. A `state` is `inner` re-evaluated per
snapshot; `becomes` compares the previous tick to the current; `precedes` / `overlapping` /
`occurs` / `during` / `absent` locate the relevant instants across the window and apply any
`Bound` (`absent` fires while the state holds and its event fired at no tick of the run). It
touches only the marker values already in each snapshot, never a raw domain event.

Nested operators ask the same question many times: `precedes`, `occurs` and `no .. during` walk
back over the window evaluating their sub-event at each past tick, and `{ .. and .. }` scans every
prefix. One evaluation therefore memoises each sub-event's firing per tick (and each
duration-filtered state's value per tick), so a node is computed once per tick rather than once per
question. The cost stays polynomial in the window (at worst nodes x window^2) instead of growing as
window^depth, and the result is identical, since a sub-expression's value as-of a tick depends only
on the snapshots up to that tick.

## Effect composition (defined order, per tick)

1. Sum all fired `Add` bonuses, capped at the pack `bonus_cap`.
2. `raw = min(100, base * 100 + bonus)` where `base` is the weighted marker sum.
3. Multiply `raw` by the product of all fired `Dampen` factors.
4. EMA-smooth, then band via `level_of`.
5. `Flag` does not touch the score; it routes the subject to a channel/label.
6. `Set` does not touch the score either; it publishes a named number for the host to read.

This order is load-bearing: a `level-only` dampener must apply AFTER the bonus, matching the
current hard-coded corroboration gate.

`CompiledPack::evaluate` returns an `Outcome { bonus, dampen, fired, flags, directives }`: the
capped bonus, the dampen product, the list of fired rules, the flag labels, and the directives. The
caller composes steps 2-4 from `bonus` and `dampen`.

### `for <duration>`: an edge whose effect lasts

An event rule fires on the instant its event fires, so its effect lasts ONE TICK. That makes its
weight depend on the push cadence: `becomes vessel(any) state is lost then add 20 points` leaves
about 10 points on a score smoothed with alpha 0.5 at 1 Hz, and about 3 at 4 Hz with the equivalent
smoothing. `for <duration>` fixes the effect's length in time instead:

```
rule loss_alarm:
  when becomes vessel(any) state is lost
  then add 20 points for 1 second
  because "A vessel lost: the patrol knows it is under attack."
```

- The rule fires on every tick less than the duration after an instant its event fired: at 1 Hz,
  `for 1 second` is exactly the one tick it was before; at 4 Hz it is four ticks. Any effect can be
  held (`flag on reinforce for 2 seconds` keeps the flag raised).
- A held flag is raised on EVERY tick of the hold, so a host that acts on each verdict carrying it
  acts that many times: `flag on reinforce for 2 seconds` at 4 Hz calls reinforcements eight times.
  Hold a flag only where the host reads it as a level ("the patrol is converging"), not as a
  trigger ("send a squad"); the reporting host holds its edge bonus (`add 20 points for 1 second`)
  and leaves its flags unheld.
- Event rules only: a level rule already fires for as long as its condition holds, and `for` after
  its effect is a parse error. The duration is above 0, in the units of the pack's `timebase` (a
  whole number of them, like every temporal bound).
- It is evaluated statelessly, like the rest of the language: each tick, the evaluator looks back
  over the window for the event (`CompiledPack::max_hold` gives the longest hold). An edge at the
  oldest tick of a trimmed window is not one (see "`becomes` at the window's edge"), so a window
  must cover the hold plus a tick. `tw-markers` keeps that tick when its window is a duration, and
  refuses a `window <duration>` shorter than the furthest back any rule of the pack reaches
  (`CompiledPack::max_units_span`): its `over the last <duration>`, run-length filters (`for at
  least t`, `less than t`), lower bounds (`precedes by t`, `occurs for t while`, `overlapping for
  t`) and hold. These ADD UP when one sits behind the other: `(x high over the last 10 seconds)
  over the last 10 seconds` needs 20 s, `becomes x high for at least 2 seconds` held `for 3
  seconds` needs 5. Such a rule could otherwise never
  hold: its history would never reach the cutoff, show a run that long, or tell a short run from
  a trimmed one. An upper bound (`within t`) asks for nothing. A window in ticks is
  checked against what the pack counts in ticks (`CompiledPack::max_ticks`: `over the last 10
  events` needs 10, an edge needs the tick before it); its durations cannot be without the cadence,
  so the host sizes it for them. `Gambling::from_dsl_str` (32 days) and `Fraud::from_dsl_str` (50
  transactions) refuse a pack that outreaches their window too.
- The provenance names the tick the event fired at, not now, and the hold: `loss_alarm[or#1(becomes
  wing-1.state is lost) held 1s @ 42s]` on the ticks after 42 s that the hold covers.

### `set`: a named number, and what it is not

`then set NAME to N` publishes `(NAME, N)` for the tick its rule fired on. The core attaches no
meaning to either half - exactly as with a flag, the pack names the thing and the host decides what
it means. `set wave_delay to 12` says twelve of *whatever the host counts in*.

When several fired rules set the same name, LAST WRITER WINS in pack declaration order
(`Outcome::directive`). Refusing the second write, or summing, would make a pack's meaning depend
on rule order in a way nobody could read off the page; this way the rule furthest down the file
wins, which is the convention a reader already applies to overrides. Every fire stays in
`directives` regardless: the order *is* the provenance.

A directive remains an ADVISORY, not a command, and that is what keeps it inside the engine's
identity: its value is a pure function of the ingested past, published on one tick, with no
schedule and no memory of its own. Anything that would need to fire later belongs in the host's
scheduler - see the CEP boundary above.

## Provenance (why a rule fired)

Each fired rule reports one level below its `because` text: which operand/branch actually matched
and at what instant. This is built ONLY for rules that fired, so the boolean evaluation path is
untouched.

```rust
pub struct Fired       { pub rule: RuleRef }              // Simple(i) | Compiled(i): no allocation per fire
pub struct Explanation { pub id: &str, pub reason: &str, pub witness: Witness }  // CompiledPack::explain(&Fired, ctx)
pub struct Witness     { pub detail: String, pub at_seconds: Option<i64> }
```

`Outcome::fired` holds only the `Fired` references; the id, reason and witness are materialised
on demand by `CompiledPack::explain`, against the context the rule fired against.

`detail` is a compact structural render of the matched (sub-)expression - for an `or`/`and` it
names the branch that fired (e.g. `or#1(becomes rapid-losses >= 0.35)`; when several branches
of an `or` fire on the same tick, all of them: `or#0,2(...; ...)`). Leaves are NAMED: the
resolver records the name each marker bound to (`Program::marker_names`, carried into
`CompiledPack`), so the witness reads as the author wrote the rule rather than exposing the
compiled index. A marker the pack never referenced falls back to `m<idx>`. A categorical test
renders with the value's NAME (`state is engaged`), from the value sets the resolver copies out of
the registry (`Program::marker_values`), never with its code. The tables are built at
COMPILE time and never touched during evaluation, so the on-demand witness stays free for runs
that ask for no explanation. `at_seconds` is the current tick's timestamp, or `None` if the domain
keeps no window. So a temporal rule's explanation is `rule R fired because <branch> at <t>`, not
just `rule R fired`.

## Resolution rules (compile time)

- A domain also refuses, at load, a pack it cannot honour (`CompiledPack::check_domain`): one that
  reaches back over more ticks than it keeps, one written for another `timebase` than the axis it
  stamps, and a rule on a population quantile when it has no calibrated table. None of the domains
  shipped here has one: such a rule needs a host that implements `EvalCtx::quantile`.
- Every marker and group name resolves to an index against the domain's indicator registry.
  An unknown name is a COMPILE ERROR, not a silent miss.
- A channel's weights must sum to 1.0 (validate, error otherwise), and a channel may weight a
  given marker only once (`weights { a 0.5, a 0.5 }` is an error, not a sum of 1.0).
- Rule ids are unique, and so are channel and group names: provenance names a rule by its id and
  an alert names a channel by its id, so a duplicate would make either ambiguous.
- `bonus cap`, `alert` and `timebase` may each be declared at most once (a parse error, pointing at
  the second declaration), rather than the last one silently winning.
- `score >= N` and `score above population quantile Q` are valid only in a channel's `actionable`
  condition. In a rule they are a compile error: a rule has no score to read, and the `EvalCtx`
  default of 0 would make `score >= 0` always fire.
- A test must fit the marker's type. On a categorical marker, a value outside its declared set is
  an error listing the valid ones (`unknown value 'engagd' for marker 'state': expected one of
  searching, engaged, fleeing, destroyed`), and a magnitude test (`high`, `strong`, `above N`,
  `below N`, `above population quantile Q`) is an error. On a numeric marker, `is <value>` is an error.
- A group holds markers of one type. Declaring a group that mixes numeric and categorical
  markers, or categorical markers of different value sets, is an error naming both members. A
  categorical group cannot be tested with `is high` / `are high` (unless `high` is one of its
  values), and a numeric group cannot be tested with `is <value>`. A channel cannot weight a
  categorical marker: a code is not a magnitude to fuse into a score.
- Selectors resolve only against a domain declaration, and every name in one is checked (see
  "Entity selectors"). Against a domain, a group cannot be named like a kind, an entity or a slot.
- An error raised inside a rule, channel or group names it: `in rule 'r': unknown marker 'zz'`.
- `hours`/`minutes`/`seconds`/`milliseconds` lower to `Span::Units` (timebase units); a value that
  is not a whole number of those units, or that overflows them, is an error.

## Domain boundary (NOT in the DSL)

- Level-to-action/message mapping (gambling: graduated prevention, never an all-clear at
  level 0; fraud: approve / step-up / review / decline, all-clear allowed) lives in the
  domain message config.
- Quantile tables are calibrated offline on unlabelled data and loaded at config time.
- Whether to use channels at all: gambling splits drift vs exposure; fraud omits them.

## Compilation target

- A rule whose `when` is `Trigger::Level(Pred(Marker { cmp }))` (any comparator but `below` -
  its numeric threshold is `cmp.threshold()`, tested with `>=`) with an `Add(n)` effect IS an entry in the existing `RulePack<K>`
  (`{id, indicator, threshold, bonus, reason}`). These compile onto the current fast path unchanged.
- Everything else (booleans, `Not`, `Windowed`, group aggregators, `AbovePopQuantile`, score
  predicates, ANY event trigger, `Dampen`, `Flag`) compiles to a `CompiledRule { when, then, because }`
  evaluated by the tree-walker. `CompiledPack` is `{ simple: Vec<SimpleRule>, compiled: Vec<CompiledRule>,
  bonus_cap }`, and `evaluate` runs both. This is an extension of the engine, not a parallel one.

---

## Implementation handoff (for Claude Code)

Build order:

1. `tw_lang::ast` - the types above. No I/O, no deps.
2. `tw_lang::lexer` - a hand tokenizer (multi-word tokens like "above population
   quantile" and "over the last" are simplest handled as keyword phrases in the lexer or as
   small parser combinators; pick one and be consistent).
3. `tw_lang::parser` - recursive descent producing `Program`. A few hundred lines, no
   parser-generator, no external crate.
4. `tw_lang::resolve` - name to index against a `&dyn IndicatorRegistry` the domain
   provides; weight-sum check; unit lowering. Returns a resolved program or a compile error.
5. `tw_lang::eval` - the tree-walker over `EvalCtx`, plus the effect-composition order
   above. Reduce single-threshold rules onto `SimpleRule`, the rest to `CompiledRule`.
6. Wire `RulePack<K>` to hold both and have `fuse<K>` apply them.
7. Parse the two example packs in tests; assert they resolve and that known trajectories
   produce the expected fired rules and bands. Behaviour must match the current hard-coded
   gambling pack (the backtest leads must not move).

Acceptance criteria:
- `examples/rules/gambling.rules` and `examples/rules/fraud.rules` parse and resolve clean.
- The gambling pack, compiled and run, reproduces the current backtest leads (12d / 25d) and
  the level-only dampening behaviour (no regression vs the hard-coded gate).
- An unknown marker name is a compile error with a useful message.
- The whole thing builds for `wasm32-unknown-unknown` (it must, it is in `tw-core`), so the
  viz can parse/evaluate a rule in the browser.
- `cargo test --workspace` green.

Non-goals (do not build now):
- ~~Sequence/absence operators over raw events (the Allen-style layer).~~ DONE (2026-07-16), but
  over the marker-STATE timeline, not raw events - see the temporal layer above. Full CEP over the
  raw DOMAIN event stream stays a non-goal; the "CEP boundary" section states the line and why we
  do not cross it.
- A serialization format decision. The AST is the runtime artifact; if packs are stored as
  TOML/JSON later, that is an envelope, not the evaluated form. Do not evaluate TOML at runtime.

Kickoff prompt:
"Read docs/rules-dsl.md. Implement tw-lang (ast, lexer, parser, resolve, eval) and extend
RulePack to hold simple + compiled rules. Parse examples/rules/gambling.rules and prove the
gambling backtest leads are unchanged before wiring fraud. Show me the AST and parser first."

---

## Implementation status (as built, 2026-06-18)

Implemented in `tw-lang` (ast / lexer / parser / resolve / eval), std-only, no new deps,
and verified to build for `wasm32-unknown-unknown` (it ships with the core in WASM). The AST is
generic over a `Names` stage (`Parsed` = text, `Resolved` = indices); `compile_str(src, &reg)`
runs parse -> resolve -> compile to a `CompiledPack { simple, compiled, bonus_cap }`. Single
`marker <cmp>` + `add` rules become `SimpleRule`s (the existing fast-path shape); everything else
(booleans, `not`, windows, group aggregators, quantiles, `dampen`, `flag`) becomes a
tree-walked `CompiledRule`. `CompiledPack::evaluate(&dyn EvalCtx)` applies the documented
effect-composition order and returns the capped bonus + dampen product + fired/flags.

Grammar extensions beyond the EBNF sketch (the reference `.rules` files need them):
- `bonus cap N` top-level directive (the pack `bonus_cap`; `INFINITY` if omitted).
- `score >= N` and `score above population quantile Q` in a channel's `actionable` condition.
- explicit `(` `)` grouping in conditions.

Equivalence proven by tests (so the hand-written packs are redundant):
- `tw_gambling`/`tw_fraud`: the DSL's SIMPLE rules + `bonus_cap` reproduce `default_pack()` byte
  for byte (`dsl_simple_rules_match_default_pack`); the embedded source is `rules/<domain>.rules`
  via `include_str!`, resolved against `GamblingRegistry`/`FraudRegistry`.
- `tw_gambling::domain`: the DSL `level_only` dampener reproduces the hard-coded corroboration
  gate exactly across representative vectors (`dsl_level_only_matches_corroboration_gate`). The
  rule uses explicit `above 0.40` predicates (not the 0.35 `is high` aggregator) to match
  `CORROBORATION_FLOOR`.
- unknown marker / group is a `CompileError`; channel weights must sum to 1.0.

Conscious scope limits (per the build decision: keep `default_pack()` as the runtime source, DSL
proven-equivalent alongside it):
- The live scoring path (`fuse` + `RulePack<K>` + the corroboration gate in `domain.rs`) is
  UNCHANGED, so the backtest leads (chasing 11d, escalation 25d) and AUC are byte-identical. The
  DSL is a verified-equivalent capability, not yet the runtime pack loader.
- Channels parse + resolve (weights sum to 1.0, `score`/quantile/`sustained` exercised) but are
  NOT claimed equal to the runtime two-channel drift/exposure split: the exposure channel's
  absolute terms (avg stake vs a money reference) are not yet exposed as registry markers, so the
  `exposure` channel in `gambling.rules` is a forward-looking sketch over relative markers.
  `compile` does not evaluate channels or the alert; rather than dropping them in silence it lists
  them in `CompiledPack::warnings` (`CompileWarning::ChannelNotEvaluated(id)`,
  `CompileWarning::AlertNotEvaluated`), so a host that authors a channel can see it has no effect
  yet. A warning, not an error, because the reference packs carry these sketches.
- Population-quantile evaluation reads `EvalCtx::quantile`, which defaults to no table; a real
  calibrated table is still offline/future work.

## Implementation status (temporal layer + provenance, as built 2026-07-16)

The Maloya TEMPORAL layer landed on top of the level layer, in the same `tw-lang` crate,
std-only and WASM-safe. A rule's `when` is now a `Trigger` (`Level(Condition)` | `Event(EventExpr)`);
`StateExpr` / `EventExpr` carry the Allen operators (`Becomes`, `Occurs`, `OccursState`, `During`,
`Absent`, `Precedes`, `Overlapping`, `Or`, `And` - `Absent` being `no E during S`, the one operator
over an event's ABSENCE across an interval) with optional `Duration` run-length filters and
per-operator `Bound`s. The parser sort-checks state vs event at parse time; `resolve` binds names through the
temporal tree unchanged; `eval_event` walks the `Snapshot` window and reports firing at the current
tick. Provenance: `evaluate` returned `Fired { id, reason, witness: Option<Witness> }` at the time
(since reduced to `Fired { rule }`, materialised on demand by `explain`; see "Provenance"), the
witness a structural render of the matched branch plus its instant, built only for rules that fired.

What is NOT touched (so no regression): the level layer, the two reference packs (both still
level-only), the byte-for-byte `default_pack()` equivalence, the corroboration-gate equivalence,
and the live scoring path. The temporal layer is a tested capability with no shipped pack using it
yet (since then, `fraud.rules`' `new_payee_spree` uses it, tested end to end in tw-fraud); its coverage is the parser/eval unit tests: parse-side (`parses_becomes_and_occurs_while`,
`parses_occurs_of_two_states`, `precedes_rejects_a_state_operand`, `parses_the_operator_family`)
and eval-side, one per operator plus the run-length filter and both provenance renders
(`becomes_fires_only_on_the_rising_edge`, `occurs_while_fires_on_the_first_event_of_the_state_run`,
`during_fires_every_time_not_just_first`, `occurs_of_two_states_fires_at_overlap_onset`,
`overlapping_fires_when_first_ends_inside_second`, `precedes_immediate_with_gap_bound`,
`state_duration_filter_gates_a_during`, `or_fires_on_any_and_and_on_completion`,
`absent_fires_when_the_event_never_occurs_in_the_bounded_state_run`,
`absent_without_bound_holds_from_onset_until_the_event_occurs`,
`provenance_names_the_matched_branch_and_time`) plus the `parses_absence` parse test. Bringing a
temporal rule into a real pack is a domain calibration decision, deliberately deferred.
