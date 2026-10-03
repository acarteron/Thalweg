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
not change its meaning. Durations need the axis unit, and today only the pack declares it
(`timebase` in `.rules`). Proposal:

- `.domain` accepts the same `timebase seconds | milliseconds` setting, default seconds.
- Compiling a pack against a domain fails when both declare a timebase and they differ, and a pack
  without one inherits the domain's. The domain is the right owner (it describes what the host
  stamps); the pack keeps the directive so existing packs keep compiling.

The sum keeps its own history per subject (the operand's maintained values and timestamps within
the window), separate from the rules' `window <ticks>`, and bounded by the duration. It is exact,
not an approximation, and deterministic: the same ticks give the same sum.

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
instead, and the header must say so. A minor version bump (0.5.0), since a `.domain` that uses the
new syntax does not load in 0.4.

## Related: smoothing that does not depend on the cadence

tw-scaphe pushes one sample per second and reacts up to a second late. Raising the cadence is the
host's call, but today it changes three things the domain and the pack were tuned against, all
counted in ticks:

- every `smoothed by` alpha, score smoothing included (an EMA step per tick);
- the length of an impulse a host pushes for one tick;
- the weight of an edge rule: `becomes ... then add 20 points` adds its points for ONE tick, so at
  4 Hz with an equivalent score smoothing (alpha 0.5 per second is 0.16 per quarter second) its mark
  on the score falls from about 10 points to about 3.

The first two have a host-side workaround (convert each alpha to `1 - (1 - a)^(1/n)`, hold impulses
for n ticks); the third has none short of retuning the pack. A time-based form, `smoothed over 4
seconds` (a half-life on the time axis, with the alpha derived from the gap since the previous tick),
fixes the first; an edge bonus that lasts a duration, not a tick, would fix the third. Together they
would make the cadence a free host choice. They belong with windowed sums, since all of them put
the domain on the time axis instead of the tick count. Proposed as a separate, later item.

## Non-goals

- Computed markers that read another subject, conditionals (`if`), user-defined functions, or a
  general expression language in `.domain`.
- Aggregation in rules: unchanged, it stays out.
- Reductions across entities (`max of vessel(any) proximity`, `count of vessel(any) state is
  hunting`). Rules already have group aggregators over selectors; a domain-side form is only worth
  adding if a host needs the result as a weighted marker.

## Work items, in order

1. `timebase` in `.domain`, and the pack/domain agreement check.
2. Arithmetic computed markers: grammar, operand resolution (declared above, numeric only),
   evaluation in `tw-markers` before smoothing of the computed marker, non-finite policy.
3. Windowed sum: per-subject history bounded by duration, tests on irregular cadences.
4. Provenance of computed markers in the rendered explanation.
5. C ABI 0.5.0: smoke test with a computed marker; template and `watch.domain` updated (`sweep`
   becomes `sum of ping over 20 seconds`), and tw-scaphe drops its `Sweep`.
6. Later, separately: time-based smoothing.
