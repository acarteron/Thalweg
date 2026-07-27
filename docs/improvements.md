# Improvement backlog

Things worth changing in `tw-core`, found by *using* it rather than by reading it. Each entry
records what was observed, why it is a defect rather than a preference, and what the fix costs.

Nothing here is speculative: every claim below was reproduced against the code at the commit it
names. When an entry is implemented, move it to the bottom section with the commit that closed it.

## Evaluation API

### E1 - `EvalCtx::window` forces a ring-buffer domain to copy its whole window every event

**Observed.** A domain that keeps its history in a `VecDeque` (the natural choice: bounded, cheap
at both ends) cannot hand that history to the evaluator, because the trait demands a contiguous
slice:

```rust
fn window(&self) -> &[Snapshot] { &[] }        // eval.rs:47
```

so it must materialise a fresh `Vec` on every single ingest:

```rust
window: st.dsl_window.iter().cloned().collect()
```

**Why it is a defect.** The copy is not one allocation but `window_cap + 1` of them, because
`Snapshot` owns its markers:

```rust
pub struct Snapshot { pub seconds: i64, pub markers: Vec<f64>, pub drift_rising: bool }  // eval.rs:23
```

Every snapshot cloned clones its `Vec<f64>`. With a 64-tick window that is 65 allocations per
event, to read data the domain already had in hand. In a per-day gambling backtest this is
invisible. In an interactive host it is not: the same core sampled at 8 Hz across 8 subjects pays
it ~64 times a second, and it is pure waste - the evaluator only ever *reads* the window.

**Fix**, in increasing order of ambition:

1. `Snapshot.markers: Box<[f64]>` - marker count is fixed per registry and never grows after
   construction. Removes the capacity field and makes the clone cheaper, but does not remove it.
2. Let `window()` return `(&[Snapshot], &[Snapshot])` (exactly `VecDeque::as_slices`) or take a
   closure/iterator. Removes the copy; costs a small change at each windowed-operator call site.
3. Have the core own the ring buffer, since every domain that uses windowed rules reimplements the
   same bounded push. Biggest win, biggest change, and it moves state into a core that is currently
   proud of holding none - worth weighing against that.

Option 2 is the best ratio, and it composes with option 1.

*Found: 2026-07-27, same integration. Against commit `27fb7a4`.*

### E2 - the time axis is whole seconds, which is coarse for interactive hosts

**Observed.** The temporal axis is `i64` seconds throughout: `Snapshot.seconds`,
`EvalCtx::now_seconds`, `Witness.at_seconds`, and the `Span::Seconds` bounds that `precedes within
2 seconds` and `during ... for at least 3 seconds` compile to.

**Why it matters.** For the domains Thalweg was built on this is not merely adequate, it is
correct: gambling buckets by day, and a finer axis would imply a precision the data does not have.
But an interactive host samples faster than 1 Hz, and there every event inside the same second is
simultaneous as far as Allen's algebra can tell. `precedes` degenerates on the sub-second orderings
that are precisely the interesting ones (was the player hit *then* riposte, or the reverse?), and
`within 1 second` cannot be expressed at all.

**Not necessarily a bug.** The honest framing is that the unit is currently *implicit* and
hard-coded. Options: keep seconds and document the floor; make the axis milliseconds (one type
change, all existing packs shift by 1000 and every `.rules` file needs migrating); or make the unit
a property of the pack, declared in its header, so a domain picks the granularity that matches its
data. The third preserves the current gambling semantics exactly while unblocking fast hosts, and
it makes the axis self-describing, which the current design leaves to convention.

*Found: 2026-07-27, same integration. Against commit `27fb7a4`.*

## Host surface

### H1 - a non-Rust host cannot define a domain

**Observed.** Plugging a C++ host (Unreal) into tw-core required writing a *Rust* crate per domain
and exposing that concrete domain through a C ABI. There is no way for the host to bring its own
domain, because `Domain` is a Rust trait: the host would have to implement `ingest`/`flush` and hand
back a `State` the core stores opaquely.

**Why it matters.** The reusability claim is "one core, many domains", and it holds - for Rust
callers. Every non-Rust host is limited to domains someone compiled for it in advance, so the
authoring surface that makes Thalweg attractive (edit a `.rules` file, no recompile) stops at the
rule pack and does not extend to the domain itself.

**Fix.** A *generic marker-driven domain*: the host declares a set of named markers and, per marker,
which primitive maintains it (raw, `Ema` with an alpha, `PageHinkley` with its parameters), then
pushes `(marker, value, timestamp)` samples. The core keeps the state, evaluates the pack, and
returns the outcome with its provenance. That is a genuinely new capability rather than plumbing:
it would let any host - C++, Python, a service - define a detection domain declaratively, and it
would subsume the hand-written adapters that currently exist per domain. The gambling and fraud
domains stay as they are; this is an addition for hosts that cannot write Rust.

Worth designing carefully: it re-opens the question of what belongs in the core, which the `Domain`
trait deliberately settled. The distinction to hold onto is that the primitives (`Ema`,
`PageHinkley`, banding) are already core-owned - only their *wiring* would become data.

*Found: 2026-07-27, same integration. Against commit `27fb7a4`.*

## Closed

### P1 - a witness names markers by index, so the explanation is unreadable

**Observed.** Feeding the gambling-shaped absence rule from a host and printing
`ThreatAssessment::why`:

```
suppressed[no becomes m2>=0.35 during m4>=0.35 for>=3s @ 4s]
```

The rule that fired is named, and the instant is right, but the two markers it fired *on* are
`m2` and `m4`. The source rule reads `no becomes kill high during under-fire high for at least 3
seconds`, so the reader has to hold the registry's index order in their head to decode their own
rule.

**Why it is a defect.** Explainability is the property that distinguishes Thalweg from an opaque
score, and the witness is where that property is cashed out - it is the string a human actually
reads, in a log, a HUD, or a compliance case file. Rendering compiled indices there leaks an
internal representation into the one output whose entire purpose is to be understood. It also
degrades exactly as the pack grows: with six markers you can decode `m4`; with twenty-three (the
`anj()` profile) you cannot.

**Cause.** `resolve` replaces marker names with registry indices at compile time, and nothing
carries the names forward, so the renderer has only the number left:

- `crates/tw-core/src/dsl/eval.rs:235` - `detail: format!("m{} >= {:.2}", r.marker, r.threshold)`
- `crates/tw-core/src/dsl/eval.rs:397` - `Predicate::Marker { .. } => format!("m{marker}{}", ...)`
- `crates/tw-core/src/dsl/eval.rs:402` - `AbovePopQuantile { .. } => format!("m{marker}>quantile{q}")`

**Fix.** Carry the name table into `CompiledPack` at resolve time (a `Box<[String]>` indexed the
same way the registry indexes markers) and have the renderers look names up, falling back to
`m{idx}` when a name is missing. This is additive: no grammar change, no evaluation change, and
`IndicatorRegistry` already knows every name at compile time. The witness is built lazily (O1), so
the cost lands only on rules that actually fire.

*Found: 2026-07-27, integrating tw-core into Unreal Engine 5.6. Against commit `27fb7a4`.*

**FIXED 2026-07-28.** The resolver now records the name each marker binds to and carries the table
into the compiled pack, so the renderers name their leaves. Implementation notes:

- The table is built by wrapping the caller's registry in a recording proxy during `resolve`, so
  EVERY domain gets named provenance with no change to its `IndicatorRegistry` impl, and the names
  are the ones the pack author actually typed.
- It is compile-time data. Nothing on the evaluation path reads it, so the O1 lazy-witness property
  is intact.
- Group predicates name their members too (`any[rapid-losses, intensity]>=0.35`), and a marker the
  pack never referenced still falls back to `m<idx>`.

Proof that only TEXT changed: the golden digest covers the witness string, so it moved - but a
digest over the DECISIONS alone (bonus bits, dampen bits, flags, and the identity of every fired
rule) is `0x06e9f929cd6a5aea` both before and after, across all 48 corpus x dataset configurations.
The reference digest was regenerated on that basis. Three tests now guard the property, including a
negative one asserting no compiled index leaks into a witness.

Seen from the C ABI, `sustained[m0 >= 0.35 @ 21s]` became `sustained[pressure >= 0.35 @ 21s]`.
