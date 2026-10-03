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
event, to read data the domain already had in hand. It is pure waste, since the evaluator only ever
*reads* the window.

**How much it actually costs, measured rather than estimated.** This entry originally motivated the
fix with an interactive host paying the copy "~64 times a second" at 8 Hz across 8 subjects. The one
interactive host that exists does not pay it at all: the marker domain keeps its window in a
`Vec` precisely to avoid the memcpy (the doc comment on `State::window` in `tw-markers/src/lib.rs`), and the Unreal director ticks
it at **1 Hz across 17 subjects**. The per-tick allocations that do remain (the subject `String`,
`raw.to_vec()`, the snapshot's `values.clone()`, the rendered `why`, the `flags` vector) come to
~17 a second, which is nothing against a 60 Hz frame budget.

So the API wart is real - a `VecDeque`-backed domain still cannot hand its window over without
copying, and that constrains what a domain may be - but nothing in the tree is currently paying for
it. Priority accordingly: fix it when a domain wants the deque, not for performance.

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

## Closed

### G1 - `first_flag_day` can be a padded day no assessment was emitted for

**Observed.** The gambling domain pads the days between two events as zero-activity days
(`close_missing_days`), scores each one through `close_and_assess`, and discards the assessment:
"their assessments are not emitted (none was before)". `close_and_assess` is also where
`first_flag_day` and `first_alert_day` are set. So a padded day can be the first actionable day,
and the state will say so, while the stream of emitted assessments contains no day with that
number. Forty calm days, one day with a loss of 300 on a baseline of 5, then three days of
absence: day 41 closes under 45 (the EMA is still catching up), the padded day 42 crosses it on
the strength of the windowed indicators, `first_flag_day` is 42 and no assessment carries 42.
(Reproduced on the day it was found; the case is now the test named below.)

**Why it is a defect.** `tw_eval` reads the flag from the state (`first_flag_time`, which feeds
`default_confusion` and the leads) and the scores from the emitted assessments (`series`, which
feeds `first_cross`, `operating_point` and the AUC peak). On this subject the two disagree: the
confusion matrix counts a true positive on day 42 that no threshold sweep can find, and the AUC
ranks the subject by a peak that excludes its flag day. Outside the harness, a case file built from
the assessments cannot show the day the state names.

**Why it is not simply fixed.** The obvious fix (do not set the first-flag fields on a padded day)
breaks a stronger invariant the domain tests pin: a sparse feed must score exactly like its
densified twin, first-flag day included (`sparse_feed_scores_like_its_densified_twin`). Under that
fix the dense twin flags day 42 and the sparse feed flags day 44 or never, since the EMA has
decayed by then. The alternatives are to EMIT the padded assessments (the `Domain::ingest` contract
returns at most one per event, so this needs a buffered output or a changed contract), or to make
`tw_eval` carry a point for the flag day (its score is not known to the harness). Either is a design
decision, not a patch; the reproduction is rare (one acute day, then absence) and the numbers in the
studies repo were measured with the current behaviour.

*Found: 2026-10-03, review of the whole tree. Against commit `ad4200d`.*

**FIXED 2026-10-03**, by emitting the padded assessments, without touching the core: the
`Domain::ingest` contract did not need to change after all. The padded days are no
longer dropped: `close_missing_days` returns their assessments and the call reports them in the
new `Assessment::gap_days` of the day they follow (or, after a flush or watermark close, of the
first padded day). The core contract is unchanged, since what an assessment holds was always
the domain's business: the problem of days stays in the domain that invented them. `tw_eval`
gains `Outcome::followed_by`, empty by default (fraud and the marker domain do not implement
it), and records those points, so its series has every day the state can name. The demo and
the WASM build flatten them; a reader that ignores the field sees what it saw before.

- The sparse-feed invariant holds and is now checked day for day, gap days included
  (`a_watermark_close_still_pads_the_days_that_follow` compares both full series).
- Tests: `a_first_flag_on_an_empty_day_is_a_day_the_output_shows` (the day-42 case, one
  assessment per calendar day) and `empty_days_after_a_watermark_close_come_back_with_the_next_event`.
- The figures in the studies repo need re-measuring: the AUC takes each subject's peak, which
  can now land on an empty day. Rare (one acute day, then absence), so expected to move little.

### M1 - `window <duration>` cannot satisfy an `over the last` rule of the same duration

**Observed.** `MarkerDomain` trims its history to `(now - span, now]`: a tick whose timestamp is at
or before `now - span` is dropped (`crates/tw-markers/src/lib.rs:559-564`). The windowed operator
on a duration span, with the default "each tick" quantifier, requires the history to reach the
cutoff: `oldest.seconds <= now - span` (`crates/tw-lang/src/eval.rs`), otherwise the span
is only partly seen and the rule is false.

**Why it is a defect.** A `.domain` that says `window 30 seconds` and a pack that says `x high over
the last 30 seconds` can never agree: the oldest retained tick is always younger than the cutoff,
so the rule is false on every tick, forever, with no error. The header says the window "MUST cover
the widest window any rule asks for", and `window 30 seconds` reads as covering 30 seconds. The
`for` check in `MarkerDomain::new` has the same off-by-one-tick: it refuses `span <= hold` and says
"and one tick more", but does not enforce the extra tick, so a hold whose edge sits exactly at the
horizon is cut one tick early. `at least once over the last` is not affected.

**Fix.** Either trim with `<` (keep `[now - span, now]`) and check `span >= rule span` plus a
margin at `MarkerDomain::new`, or keep the trim and refuse a pack whose longest duration span (rule
window or hold) is not strictly shorter than the domain's window by at least one tick interval. The
check needs the cadence for the margin, which the domain does not know; refusing equality and
documenting "one tick more" as a hard requirement is the cheap version. A test: `window 2 seconds`,
`over the last 2 seconds` at 1 Hz, expect the rule to hold after three ticks.

*Found: 2026-10-03, review of #36 and #38. Against commit `d057ac2`.*

**FIXED 2026-10-03** (tw-ffi 0.7.0). The trim keeps the newest tick at or before the horizon, so
the window covers `(now - span, now]` plus the tick a `becomes` at the horizon needs, and a rule
window or a hold equal to the span sees its whole length. `MarkerDomain::new` refuses a span
shorter than the longest hold or than the longest `over the last <duration>` of the pack
(`CompiledPack::max_units_span`, which walks every level and event condition). Every timestamp
subtraction in the evaluator saturates, and `tw_engine_ingest` refuses a stamp older than the
subject's previous one or outside `[-2^62, 2^62]`, so an out-of-order or extreme stamp can no
longer corrupt the window or wrap a delta. Tests: `a_window_span_reaches_a_rule_window_of_its_length`
and `a_window_span_must_cover_the_longest_hold` (tw-markers),
`the_longest_duration_window_of_a_pack_is_known` (tw-core),
`an_out_of_order_or_extreme_timestamp_is_refused` (tw-ffi).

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

**FIXED 2026-08-25**, by the third option. A pack may open with `timebase seconds` (the default) or
`timebase milliseconds`, and the parser converts every authored duration into that unit as it reads
it - `within 2 seconds` compiles to `2` or to `2000`. Implementation notes:

- The conversion happens at the only two places a duration is read (`parser::secs` for `Duration`
  and `Bound`, `parser::unit` for `Span`), so nothing downstream of the parser knows units exist.
  `Span::Seconds` is now `Span::Units`, which is what it always meant.
- The directive is read at STATEMENT position, not pre-scanned, so a marker called `timebase` still
  parses - keywords are not reserved in this grammar and that had to stay true. It must appear
  before the first rule, and says so, because durations are scaled as they are parsed.
- Seconds being the default makes it the identity: no existing pack changes, and
  `reference_digests.txt` does not move. That was the acceptance criterion.
- `tw_engine_units_per_second` puts the declared axis across the C ABI, which is the point of making
  it self-describing: the host can now CHECK its clock against the pack instead of the two
  disagreeing silently. The coarse-axis complaint above is what a host fixes by declaring
  milliseconds and stamping them.

Closed by the fix above; `timebase units` (#39, 2026-10-03) extends it to an axis that is not time.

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

**FIXED**, in two steps. The generic marker domain, declared marker by marker through the C ABI
(`tw_config_add_marker`, `tw_config_add_smoothed_marker`, `tw_config_track_drift`), then declared
in one `.domain` text (`tw_config_from_domain`, tw-ffi 0.4.0, #28, 2026-10-02) with kinds, entities
and categorical values ([entities.md](entities.md)). Since #35 (2026-10-03) the domain is its own
crate, `tw-markers`, so a Rust host no longer depends on the C layer for it. tw-scaphe runs its
patrol domain on it; the Unreal host's migration is in review.

### D1 - should re-baselining after a change point be the DEFAULT?

Closed: an option since 2026-08-25, and the default since the decision at the end.

**Observed.** `PageHinkley::update` resets `cum`/`min_cum` when it fires but never `mean`/`n`, so
after a genuine regime change the reference stays the pre-break history and the SAME break trips the
detector again roughly every `lambda / (x - mean - delta)` steps. Replaying the game director's own
parameters (`delta 0.02`, `lambda 1.0`, marker EMA `alpha 0.15`, 1 Hz) over a step from 0.15 to 0.50
after ten quiet minutes:

| policy | signals over the following 20 minutes |
|---|---|
| mean kept (the behaviour up to now) | **188**, one every ~6 s, still firing at t=1800 |
| mean re-based on the new regime | **1**, at t=607 |
| mean kept, *fresh detector* started at t=600 on the same smoothed series | **2**, at t=618 and t=642 |
| mean re-based, *fresh detector* started at t=600 on the same smoothed series | **1**, at t=618 |

That third row is the real defect. With no prior history the mean chases the EMA's climb, `x - mean`
collapses once the smoothed marker settles, and the detector goes quiet after two signals; with ten
minutes of history behind it, the identical in-game event fires 188 times. (A fresh detector reads
**0** only if the marker EMA restarts at t=600 too: it then sees a flat 0.50 series with no change
point in it at all.) The verdict is a function of how long the session has been running rather than of
what happened.

**Why gambling never saw it.** The gambling and fraud domains read `last_signal_day` (now `PageHinkley::last_signal_at()`) off a per-day
series a hundred points long, and ask "has this subject escalated". Re-firing is invisible to that
question, and arguably correct for it: the escalation has not gone away because it was reported once.
It only becomes a defect when a host reads `drift_rising` as a per-tick boolean, which is exactly
what the marker domain does - and there the pack says EVENT (`when drift rising then add 15 points`,
"a REGIME BREAK, not a threshold") while the detector delivers a flickering state.

**Fixed 2026-08-25, as an OPTION.** `PageHinkley::with_restart(delta, lambda, restart_on_signal)`,
surfaced through `DriftSpec` and `tw_config_track_drift`. Default `false`, so gambling, fraud,
`tw-demo` and any calibrated pack in the studies repo are bit-for-bit unchanged; the game director
passes `true`. Three tests in `tw-core/tests/core.rs` pin the table above, including the negative one
(a flat series must stay silent under the restart, or the fix would have traded a stuck flag for a
chattering one). The golden digests do not move: the generated corpus leaves `drift_rising` false
(`benches/bench_gen.rs:172-173`), so no drift predicate is in that matrix.

**Re-measured against the private validation corpus, 2026-08-25.** The blocker on deciding the
default was that flipping it might invalidate calibration measured elsewhere. It does not. Running
the private study runners over the labelled RG cohort with `restart_on_signal` forced on, against the
same runners on the same commit with it off (figures live in the studies repo, not here):

- The restart branch fired **35 652 times** across the cohort, so the policy was unambiguously live.
- Every study output is **byte-identical**: clean-label, forward-holdout temporal, per-user, and
  volume-strata. Not "within tolerance" - the same bytes.
- The ONLY difference anywhere in the corpus, public or private, is in the synthetic narrative: the
  reported drift day moves EARLIER (day 62 -> 51, day 81 -> 75). Four lines, out of everything.
  Every lead, score, band, message, weight and metric is unchanged.

The reason is structural rather than lucky: gambling's numbers key off the FIRST actionable day and
the PEAK score, both fixed at or near the first detection, and the restart by construction can only
change what happens AFTER a signal. Nothing in the validated set measures that.

**Which turns the argument around.** That moved line is `last_signal_day` (now `last_signal_at()`), and under the current
default it can land AFTER the first actionable alert (day 62, when the alert was day 52): it reports
the last time the detector re-noticed the same break, not when the regime changed. With the restart
it reads day 51, one day before the alert it explains. So the policy that was kept for fidelity to
the calibration is the one reporting the less truthful date, and the calibration turns out not to
depend on it.

**DECIDED 2026-08-25: `true` is now the default.** `PageHinkley::new` and
`PageHinkley::with_params` re-baseline; `with_restart(delta, lambda, false)` opts back out and stays
supported for a reader who genuinely wants "is this subject still above their historical norm" - a
real question, but a different one from the change-point test this primitive is named after.

Measured on BOTH domains before flipping, not just the one that prompted it:

| Corpus | Runner | Effect of the flip |
|---|---|---|
| labelled RG cohort | clean-label, temporal, per-user, volume-strata | byte-identical |
| payment fraud (2 sources) | transaction-level, and calibration with its held-out split | byte-identical |

The only output that moves anywhere is `tw-demo`'s reported drift day (62 -> 51, 81 -> 75): earlier,
because the detector no longer re-notices a break it already reported. On the chasing profile the
first actionable alert is day 52, so the OLD default reported a drift day ten days after the alert
it explains, and the new one reports the day before it. Four lines, and they got more truthful.

Guarded by three tests in `tw-core/tests/core.rs`: the default reports a change point exactly once,
the opt-out still recurs forever (so the alternative reading cannot rot), and neither invents a
break on a flat series.

Closed by the decision above: re-baselining is the default, the opt-out stays supported.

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

- `crates/tw-lang/src/eval.rs:235` - `detail: format!("m{} >= {:.2}", r.marker, r.threshold)`
- `crates/tw-lang/src/eval.rs:397` - `Predicate::Marker { .. } => format!("m{marker}{}", ...)`
- `crates/tw-lang/src/eval.rs:402` - `AbovePopQuantile { .. } => format!("m{marker}>quantile{q}")`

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

### H2 - a rule can say "this holds" and "how bad", never "how much"

**Observed.** A pack's only non-score output was `flag on NAME`: a boolean. Asking the game host
for a QUANTITY meant one of two workarounds, both bad. Either encode the number in the flag name
(`flag on delay_wave_5` parses fine, identifiers take digits) and add one rule per value, or reuse
the score - the one channel that already crosses the ABI - and map it host-side through a curve,
which works only for the ONE quantity the score can stand for.

**Why it matters.** The Unreal host reads Thalweg to modulate the swarm's conduct, and its natural
vocabulary is quantified: hold the next wave part back by N seconds, bias a spawn bearing, widen a
formation by a factor. Every one of those was expressible as a threshold crossing and inexpressible
as a value, so the numbers stayed in C++ where a designer could not reach them - exactly the
authoring surface H1 set out to open.

**Second half of the same complaint.** A level condition could not ask *has this happened lately*.
`x high over the last 5 events` requires x high on all five ticks, and the temporal operators
reason on impulses, so a state that flickered inside the window was invisible unless it was still
up on the evaluated tick. Pacing rules ("nothing has hit us for a while, ease off") had no way to
say it.

*Found: 2026-09-01, integrating the mission-pacing pack. Against commit `6150fcc`.*

**FIXED 2026-09-01** (`998a00f`). Two additions, deliberately the smallest pair that covers
the complaint:

- `then set NAME to N` publishes a named number, the quantified sibling of `flag on`. The core
  attaches no meaning to name or value; last writer wins in declaration order. It stays an advisory
  - a pure function of the ingested past, published on one tick, no schedule, no state of its own -
  so nothing about the reactive identity moves. Anything needing to fire *later* stays in the
  host's scheduler, where the tactics curves already live.
- `at least once over the last N <unit>` flips a window's quantifier to existential. Zero-length
  spans become false (nothing can occur in them) and partial windows are answered from the ticks
  that exist, which keeps the predicate monotone as a session fills.
- Across the ABI: `tw_engine_directive`, a new FUNCTION rather than a `TwVerdict` field, because
  that struct is the binary contract vendored hosts already linked against.
- Acceptance criterion, same as `timebase`: the identity is preserved. `Fingerprint` serialises
  directives only when a pack uses them, so the 48 committed reference digests are byte-identical;
  the new `RuleKind::Directive` row (which exercises both additions at once) makes the reference
  file grow by 12 lines and change none.
