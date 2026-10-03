# Computed markers: design note

Status: built, 2026-10-03 (tw-ffi 0.8.0), after the host survey of the same day (tw-scaphe's
remaining Rust, bp-integration's derivation verbs). The as-built reference is
[entities.md](entities.md), "Computed markers"; this note keeps the reasoning and the plan for the
hosts.

A `.domain` can declare a marker the host does **not** push: the domain computes it each tick,
either from markers of the same tick (`threat = proximity * speed`, `ping = pings > 0`) or from one
marker over a duration (`sweep = sum of pings over 20 seconds`). Rules read it like any other
marker, and the rules language does not change. The host then pushes only its raw observations
(states and counters); everything the director sees is written in the reviewed, versioned
`.domain`.

## Why

- **Arithmetic was lost in the move to `.domain`.** A hand-written Rust domain could compute
  `threat = proximity x speed` itself; the generic domain cannot, so the game computes it and
  pushes it. The `tw-markers` crate doc names this as the boundary ("a domain in Rust can compute
  `momentum = fast - slow`; here the host computes that itself").
- **Counts need code.** tw-scaphe counts the pings of the last 20 seconds in Rust (a `Sweep` queue,
  a compiled constant `SWEEP_WINDOW`, its own test) and pushes the count; a C or C++ host does the
  same by hand. bp-integration keeps five derivation verbs (`impulse`, `normalized`, `inverted`,
  `raw`, `rate`) in C++ and describes them as host metadata (`with as rate, window 4`) that the
  core stores without reading.
- **What the host computes is invisible to the explanation.** A verdict can say `sonar_sweep`
  fired on `sweep above 1.5`, but nothing in Thalweg knows what `sweep` is. Declared in the
  `.domain`, the formula is part of the domain, editable without recompiling, and the explanation
  can name it.
- **A host that pushes raw counters duplicates nothing.** tw-scaphe pushes the same "a ping this
  tick" impulse into two slots (`ping` and `exposure`) because the second one is smoothed; with a
  computed marker both derive from one pushed counter.

## Decisions

1. **In the domain, never in the rules.** The DSL spec keeps aggregation out of the rules
   ([rules-dsl.md](rules-dsl.md), CEP boundary): rules combine markers, they do not compute them.
   A computed marker is a domain declaration, like `smoothed by`. A rule cannot tell it from a
   pushed marker. The split is structural: the `.rules` parser never calls the expression parser.
2. **Not pushed.** The slot table is the push contract, and the host pushes every pushed slot,
   every tick. Computed markers come after all of them, in file order: the pushed slots keep their
   indices, the value array a host pushes stays the length of the pushed slots, and a computed
   marker still has an index (beyond them) so the pack, `slot_index` and the debug reads find it by
   name.
3. **One subject, one tick or one window.** A computed marker reads markers of the same subject
   only: no other subject (cross-subject stays out, [analysis.md](analysis.md)), no conditionals,
   no user functions. The set of operations is closed and small, so a domain stays readable and
   every result stays a pure, bit-exact function of the pushed values.
4. **Declared above, read maintained.** An operand must be declared before the marker that reads
   it, so there is no cycle by construction and the evaluation order is the file order. An operand
   is read as maintained this tick (after its own smoothing, if it has one). A computed marker can
   then carry its own smoothing, `weight` and `drift`, like any marker.
5. **Same non-finite policy as a push.** A result that is not finite (a division by zero, an
   overflow) is treated like a non-finite pushed value: no evidence for this tick.
6. **A comparison is a number.** `pings > 0` is `1.0` when it holds and `0.0` otherwise. It is how
   an impulse ("something happened this tick") is derived from a counter, and the only comparison
   needed; it stays an arithmetic result, not a condition.
7. **A marker may be another marker.** `marker regime = rate-raw` declares a second maintenance of
   the same value (bp-integration smooths one copy for its level and watches the other for drift,
   deriving it twice today). The alias costs nothing and names the intent.
8. **Constants are written inline.** bp-integration's `full` normalisers are names resolved against
   a host file (`hits_per_second_full = 1.0`, `damage_per_second_full = 50.0`); in a `.domain` they
   are the numbers (`/ 50`). A `const` declaration can come later if a domain repeats a number.

## Grammar (proposed)

```ebnf
marker      = "marker" name ( clauses | "=" formula [ clauses ] ) ;
formula     = comparison | window ;
comparison  = expr [ ">" expr ] ;                   (* 1.0 when it holds, else 0.0 *)
expr        = term { ( "+" | "-" ) term } ;
term        = factor { ( "*" | "/" ) factor } ;
factor      = number | operand | "(" expr ")" | ( "min" | "max" ) "(" expr "," expr ")" ;
operand     = name | name "." name ;                (* a marker declared above, or an entity slot *)
window      = "sum" "of" operand "over" duration ;  (* duration: as in entities.md, incl. units *)
```

- **Arithmetic** covers `+ - * /`, numeric literals, parentheses, `min`, `max` and one comparison.
  That is enough for products, ratios, differences (`momentum = fast - slow`), clamps
  (`min(1, max(0, x))`), complements (`1 - shield`), impulses (`hits > 0`) and guarded divisions
  (`damage / max(1, pilots)`). The lexer already reads these tokens; the grammar is new.
  Categorical operands are an error (a code is not a magnitude).
- **Windowed sum** is the only windowed form. A count of events is a sum over a counter; a mean
  is a sum divided by the duration. `max`, `mean` or a count of ticks above a threshold can follow
  if a host needs them; they are not proposed now, so the language grows on demand.
- An entity-kind marker (inside a `kind`) may be computed too: `marker threat = proximity * speed`
  inside `kind vessel:` gives each vessel its own `threat`, computed from its own slots.

## The two hosts, rewritten

**tw-scaphe** (the pilot: small, already on `.domain` and on the time axis). The host pushes the
state of each vessel and three counters; the domain derives the rest:

```
kind vessel:
  marker state is one of [patrolling, searching, hunting, lost, absent]
entity lead is vessel with role lead
entity wing-1 is vessel with role wing
...

marker pings                                   # pushed: pings heard this tick
marker losses                                  # pushed: vessels lost this tick
marker hits                                    # pushed: shots that hit the player this tick

marker ping = pings > 0
marker exposure = pings > 0, smoothed with half-life 2.4 seconds weight 0.6
marker strain = losses > 0, smoothed with half-life 1.9 seconds weight 0.4
marker hit = hits > 0
marker sweep = sum of pings over 20 seconds

window 96 seconds
score smoothed by half-life 1 second
```

The rules (`watch.rules`) do not change. What goes away in the game: the `Sweep` queue, the
`SWEEP_WINDOW` constant and its test, the pulse conversion, the duplicated push; the sampler
becomes "each vessel's state and three counters". The 20 s window becomes hot-editable.

**bp-integration** (later, as a step of its own after its current migration). Its verbs map one
to one; the `rate` with its derived fact becomes:

```
marker damage-dealt                            # pushed counters and levels
marker flying-pilots
marker per-pilot = damage-dealt / max(1, flying-pilots)
marker per-pilot-4s = sum of per-pilot over 4 seconds
marker rate-raw = min(1, max(0, per-pilot-4s / 4 / 1.0))
marker kill-rate = rate-raw, smoothed by 0.10 weight 0.75
marker regime = rate-raw, smoothed by 0.15, drift 0.02 1.0 restart
marker assault = max(kills, damage-dealt) > 0, smoothed by 0.5
marker under-fire = min(1, max(0, damage-taken / 50)), smoothed by 0.15
marker losses = min(1, max(0, 1 - alive-fraction))
```

Its facts become the pushed slots and its markers become computed, so its push contract changes:
that is why it is a separate step, not part of the migration under way.

## Windows and the time axis

A windowed sum covers a **duration**, not a number of ticks, so that changing the push cadence does
not change its meaning: the sum of per-tick counters over 4 seconds is the same at 1 Hz and at
4 Hz. Durations are written as everywhere in the `.domain` (`20 seconds`, `500 milliseconds`, or
`3 units` on a `timebase units` axis), stored as an `AxisLength` and converted with the pack's
timebase when `tw-markers` compiles the pair, which refuses a mismatch. This is how the half-life
smoothing and `window <duration>` already work ([entities.md](entities.md), "Durations").

The sum keeps its own history per subject (the operand's maintained values and timestamps within
the window), separate from the rules' window, and bounded by the duration. It is exact, not an
approximation, and deterministic: the same ticks give the same sum.

**Young subjects.** A subject younger than the window sums what it has: the missing time counts as
zero. That is the semantics bp-integration's host-side `rate` uses today (a FIFO of the last 4
ticks, zero-filled, divided by 4 whatever the subject's age), reproduced by `sum ... / 4`.

## Explanation

The witness already names the marker a rule tested (`sonar_sweep[sweep>1.5 @ 42s]`). With a
computed marker, `tw-markers` also renders the formula behind it, from the compiled form, when a
rule that read it fired: `sweep = sum of pings over 20s = 3`. This is built only for fired rules,
like the rest of provenance, so the evaluation path does not pay for it.

## Where each piece lives

| Crate | Part |
|---|---|
| `tw-lang` | the grammar above in the `.domain` parser, resolution of operands (declared above, numeric only, axis of the duration), and the pure evaluation of an expression over one tick's values; the `.rules` side is untouched |
| `tw-core` | a `WindowSum` primitive: a sum over a duration of the axis, bounded, next to `Ema` and `PageHinkley` |
| `tw-markers` | evaluation in file order each tick (pushed values, then each computed marker, then its smoothing), one `WindowSum` per windowed marker per subject, the formula in the explanation |
| `tw-ffi` | `tw_engine_ingest` requires the PUSHED count, not the marker count; `tw_config_slot_index` finds computed markers for `tw_engine_marker` debug reads; header, smoke test; tw-ffi 0.7.0 (a `.domain` using the syntax does not load in 0.6) |

## What stays host-side

In every host, by nature: states observed in the world (a vessel's combat state), events the game
defines (a loss is a vessel turning `lost`, with the game's rule that a lost vessel's slot goes to
the next one), and values identical for every subject (the host pushes them to each).

In bp-integration specifically: the aggregates across pilots (min, max, median, an accuracy with a
10-shot gate), which its migration replaces with pilot entities and `where` filters anyway; the
"patroller" test on a kill, which is game logic before the fact.

## Non-goals

- Computed markers that read another subject, conditionals (`if`), user-defined functions, or a
  general expression language in `.domain`.
- Aggregation in rules: unchanged, it stays out.
- Reductions across entities (`max of vessel(any) proximity`, `count of vessel(any) state is
  hunting`). Rules already have group aggregators over selectors; a domain-side form is only worth
  adding if a host needs the result as a weighted marker.

## Related: a cadence that does not change the tuning

Before tw-ffi 0.6.0, raising the push cadence changed three things the domain and the pack were
tuned against, all counted in ticks: every `smoothed by` alpha, the length of an impulse pushed for
one tick, and the weight of an edge rule (`becomes ... then add 20 points` added its points for one
tick). Where it stands:

- **Smoothing: done** (tw-ffi 0.6.0). `smoothed with half-life 2.4 seconds` and `score smoothed
  with half-life 1 second` decay by the time between ticks; `window 96 seconds` keeps a span of
  time ([entities.md](entities.md), "Durations"). A `smoothed by a` tuned at 1 Hz converts to the
  half-life `ln 0.5 / ln (1 - a)` seconds (0.25 gives 2.41 s, 0.3 gives 1.94 s, 0.5 gives 1 s).
- **Edge bonuses: done** (tw-ffi 0.6.0). `then add 20 points for 1 second` keeps an edge rule's
  effect for a duration ([rules-dsl.md](rules-dsl.md), "`for <duration>`").
- **Impulses: solved by computed markers.** Today an impulse lasts a tick and a host wanting a
  duration must repeat it; derived from a counter summed over a duration (`sum of pings over 1
  second > 0`) it lasts that duration whatever the cadence.
- **Dampeners: nothing to do.** `dampen by F` is a POST-EMA multiplier (`tw_core::Fused::scale`):
  while the rule fires, the shown score is `F` times the smoothed one, and the smoothing state is
  untouched. It does not compound from tick to tick, so its strength does not depend on the
  cadence. A `dampen with half-life` form was merged and reverted the same day (#48, #49): it read
  `dampen` as a decay, which it is not.
- **Still per tick:** the drift detector (Page-Hinkley accumulates per tick). A time-aware drift is
  not planned until a host needs both drift and a variable cadence.

## Work items, in order

1. **Thalweg, one PR (tw-ffi 0.8.0): done.** As planned, with two additions: `tw_config_slot_count`
   and `tw_config_slot_name` (asked by bp-integration's migration, which counted slots itself),
   and a `.domain` may name a marker inside a `kind` (each entity computes its own). The template
   and the `watch.domain` example use the forms; the C smoke test covers the pushed count.
   1. `tw-lang`: grammar, resolution (unknown operand, operand declared below, categorical operand,
      duration not matching the axis, each an error with its line), pure evaluation of an
      expression, tests.
   2. `tw-core`: `WindowSum`, tested on irregular cadences and on the `units` axis.
   3. `tw-markers`: evaluation in file order, per-subject sums, non-finite policy, the formula in
      the explanation; the cadence-independence test extended to a summed counter.
   4. `tw-ffi`: pushed count in `tw_engine_ingest`, header, smoke test with a computed marker.
   5. Docs and examples: [entities.md](entities.md) grammar, the template, and `watch.domain`
      rewritten as above (its scenario test asserts the same flags).
2. **tw-scaphe, the pilot (its own PR).** Push the three counters, drop `Sweep`, the constant, its
   test and the pulse conversion; the director tests must pass unchanged. What this validates: the
   grammar reads well in a real domain, the explanation names the formula, and the cadence can then
   be raised by changing the beat and the timestamp unit alone.
3. **bp-integration (later, its own step).** Facts become pushed slots and markers become computed,
   once its current migration (to 0.6.0 with host metadata) has landed. The metadata verbs stay
   valid until then.
4. ~~`timebase` in `.domain`~~, ~~time-based smoothing~~, ~~edge bonuses over a duration~~: done
   (tw-ffi 0.6.0).
