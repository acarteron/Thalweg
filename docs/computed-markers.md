# Computed markers: design note

Status: proposed, 2026-10-03. Nothing here is implemented yet.

A `.domain` can declare a marker the host does **not** push: the domain computes it each tick,
either from other markers of the same tick (`threat = proximity * speed`) or from one marker over a
time window (`sweep = sum of ping over 20 seconds`). Rules read it like any other marker. The
computation lives in `tw-markers`, next to smoothing and drift; the rules language does not change.

## Why

- **Arithmetic was lost in the move to `.domain`.** tw-scaphe's integration report: a hand-written
  Rust domain could compute `threat = proximity x speed` itself; the generic domain cannot, so the
  game computes it and pushes it. The `tw-markers` crate doc already names this as the boundary
  ("a domain in Rust can compute `momentum = fast - slow`; here the host computes that itself").
- **Counts need code.** tw-scaphe counts the pings of the last 20 seconds in Rust (`Sweep`) and
  pushes the count as `sweep`; a C or C++ host has to do the same by hand. The plan already had a
  "windowed-count marker kind" item ([analysis.md](analysis.md), stage 2). It is the same family:
  a marker the domain derives instead of the host.
- **What the host computes is invisible to the explanation.** A verdict can say `sonar_sweep`
  fired on `sweep above 1.5`, but nothing in Thalweg knows what `sweep` is. A computed marker is
  declared in the `.domain`, so the formula is part of the reviewed, versioned domain, and the
  explanation can name it.

## Decisions

1. **In the domain, never in the rules.** The DSL spec keeps aggregation out of the language
   ([rules-dsl.md](rules-dsl.md), CEP boundary): rules combine markers, they do not compute them.
   A computed marker is a domain declaration, like `smoothed by`. A rule cannot tell it from a
   pushed marker.
2. **Not pushed.** The slot table is the push contract, and the host pushes every pushed slot,
   every tick. Computed markers come after all of them, in file order: the pushed slots keep their
   indices, the value array a host pushes stays the length of the pushed slots, and a computed
   marker still has an index (beyond them) so the pack, `slot_index` and the debug reads find it by
   name.
3. **One subject, one tick or one window.** A computed marker reads markers of the same subject
   only: no other subject (cross-subject stays out, [analysis.md](analysis.md)), and no
   conditionals or user functions. Each form is closed and small.
4. **Declared above, read maintained.** An operand must be declared before the marker that reads
   it, so there is no cycle by construction and the evaluation order is the file order. An operand
   is read as maintained this tick (after its own smoothing, if it has one). A computed marker can
   then carry its own `smoothed by`, `weight` and `drift`, like any marker.
5. **Same non-finite policy as a push.** A result that is not finite (a division by zero, an
   overflow) is treated like a non-finite pushed value: no evidence for this tick.

## Grammar (proposed)

```ebnf
marker      = "marker" name ( clauses | "=" formula [ clauses ] ) ;
formula     = expr | window ;
expr        = term { ( "+" | "-" ) term } ;
term        = factor { ( "*" | "/" ) factor } ;
factor      = number | operand | "(" expr ")" | ( "min" | "max" ) "(" expr "," expr ")" ;
operand     = name | name "." name ;              (* a subject marker or an entity slot, d1.damage *)
window      = "sum" "of" operand "over" number unit ;
unit        = "seconds" | "milliseconds" | "minutes" ;
```

Examples, in tw-scaphe's terms:

```
marker proximity
marker speed
marker threat = proximity * speed, smoothed by 0.3 weight 0.2

# The host pushes the NUMBER of pings heard this tick (0, 1, 2...) instead of 1.0.
marker ping
marker sweep = sum of ping over 20 seconds
```

- **Arithmetic** covers `+ - * /`, numeric literals, parentheses, `min` and `max`. That is enough
  for products, ratios, differences (`momentum = fast - slow`), clamps (`min(1, x)`) and
  complements (`1 - shield`). The `.rules` lexer already reads these tokens; the grammar is new.
  Categorical operands are an error (a code is not a magnitude).
- **Windowed sum** is the only windowed form. A count of events is a sum over an impulse that
  carries the count of its tick; a host that pushes 1.0 per event-carrying tick gets a count of
  ticks. `max`, `mean` or a count of ticks above a threshold can follow if a host needs them; they
  are not proposed now, so the language grows on demand.
- An entity-kind marker (inside a `kind`) may be computed too: `marker threat = proximity * speed`
  inside `kind vessel:` gives each vessel its own `threat`, computed from its own slots.

## Windows and the time axis

A windowed sum covers a **duration**, not a number of ticks, so that changing the push cadence does
not change its meaning. Durations are written in absolute units (`20 seconds`, `500
milliseconds`), stored in seconds, and converted to the axis unit with the pack's `timebase` when
`tw-markers` compiles the pair: the `.domain` needs no `timebase` of its own. This is how the
half-life smoothing and `window <duration>` already work (shipped in tw-ffi 0.6.0, see below).

The sum keeps its own history per subject (the operand's maintained values and timestamps within
the window), separate from the rules' window, and bounded by the duration. It is exact, not an
approximation, and deterministic: the same ticks give the same sum.

**Young subjects.** A subject younger than the window sums what it has: the missing time counts as
zero. That is the semantics bp-integration's host-side `as rate, window 4` uses today (a FIFO of
the last 4 ticks, zero-filled, divided by 4 whatever the subject's age, then `clamp(mean /
max(0.01, full), 0, 1)`), so its rate becomes two declarations:

```
marker kills
marker kills-4s = sum of kills over 4 seconds
marker kill-rate = min(1, max(0, kills-4s / 4 / 1.0)), smoothed by 0.10 weight 0.75
```

## Explanation

The witness already names the marker a rule tested (`sonar_sweep[sweep>1.5 @ 42s]`). With a
computed marker, `tw-markers` can also render the formula behind it, from the compiled form, when a
rule that read it fired: `sweep = sum of ping over 20 s = 3`. This is built only for fired rules,
like the rest of provenance, so the evaluation path does not pay for it.

## C ABI

No new function is needed: `tw_config_from_domain` compiles the computed markers, and
`tw_config_slot_index` finds them by name at their index beyond the pushed slots, so
`tw_engine_marker` reads their value for a debug display. One check changes: `tw_engine_ingest`
today requires a value array as long as the marker count; it must require the pushed count
instead, and the header must say so. A minor version bump, since a `.domain` that uses the new
syntax does not load in an older ABI.

## Related: a cadence that does not change the tuning

tw-scaphe pushes one sample per second and reacts up to a second late. Raising the cadence is the
host's call, but before tw-ffi 0.6.0 it changed three things the domain and the pack were tuned
against, all counted in ticks:

- every `smoothed by` alpha, score smoothing included (an EMA step per tick);
- the length of an impulse a host pushes for one tick;
- the weight of an edge rule: `becomes ... then add 20 points` adds its points for ONE tick, so at
  4 Hz with an equivalent score smoothing (alpha 0.5 per second is 0.16 per quarter second) its mark
  on the score falls from about 10 points to about 3.

Where it stands:

- **Smoothing: done** (tw-ffi 0.6.0). `smoothed with half-life 2.4 seconds` on a marker and `score
  smoothed with half-life 1 second` decay by the time between ticks, not their count;
  `window 96 seconds` keeps a span of time. See [entities.md](entities.md), "Durations". A
  `smoothed by a` tuned at 1 Hz converts to the half-life `ln 0.5 / ln (1 - a)` seconds (0.25 gives
  2.41 s, 0.3 gives 1.94 s, 0.5 gives 1 s).
- **Impulses: a host convention.** An impulse should last a duration, not a tick: push it on every
  tick of the second it stands for. With a half-life smoothing behind it, that keeps its weight
  whatever the cadence.
- **Edge bonuses: next.** `then add 20 points for 1 second` would keep an edge rule's points for a
  duration. It changes the rules parser and evaluator, so it waits for the `below` comparator PR
  in the same files.
- **Still per tick:** the drift detector (Page-Hinkley accumulates per tick). A time-aware drift is
  not planned until a host needs both drift and a variable cadence.

## Non-goals

- Computed markers that read another subject, conditionals (`if`), user-defined functions, or a
  general expression language in `.domain`.
- Aggregation in rules: unchanged, it stays out.
- Reductions across entities (`max of vessel(any) proximity`, `count of vessel(any) state is
  hunting`). Rules already have group aggregators over selectors; a domain-side form is only worth
  adding if a host needs the result as a weighted marker.

## Work items, in order

1. ~~`timebase` in `.domain`~~: not needed, durations are stored in seconds and converted with the
   pack's timebase (done with the half-life smoothing).
2. Arithmetic computed markers: grammar, operand resolution (declared above, numeric only),
   evaluation in `tw-markers` before smoothing of the computed marker, non-finite policy.
3. Windowed sum: per-subject history bounded by duration, tests on irregular cadences.
4. Provenance of computed markers in the rendered explanation.
5. C ABI (next minor): smoke test with a computed marker; template and `watch.domain` updated
   (`sweep` becomes `sum of ping over 20 seconds`), and tw-scaphe drops its `Sweep`.
6. ~~Time-based smoothing~~: done (tw-ffi 0.6.0). Edge bonuses over a duration: next.
