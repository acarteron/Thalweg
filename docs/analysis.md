# Thalweg: analysis and comparison

As of 2026-10-03, against commit `ad4200d` (the revert of #48) and the fixes of the review that
followed it the same day.
Competitor descriptions come from general knowledge, not from vendor pages checked on this date.
Figures about the hosts (pack sizes, vendored versions, the Unreal migration) come from their
integration reports and cannot be checked from this repository; they are dated where they appear.

## Summary

Thalweg is an explainable, deterministic Rust library that detects escalation in a per-subject event
stream. It is a library a host embeds, not a platform.

It serves two markets from one core:

- **Game direction middleware.** The most exercised use today: three hosts on two engines (Bevy and
  Unreal) steer enemy groups with it.
- **Responsible gambling detection.** Aligned with the ANJ by design and validated offline on public
  data (AUC about 0.85), but not in production.

Its distinctive combination is a declarative temporal rule language, regime-break detection, a
reason for every decision, and bit-exact determinism, runnable from a server to a browser or a game.
Since October 2026 a subject is declared in a `.domain` file: markers, status values, kinds and
static entities that rules select and filter (`pilot(any where state is flying) hull below 0.35`),
which restores the entity model of Maloya; and the tuning (smoothing, window, held effects) can be
written in time rather than in ticks, so the push cadence is one host constant.
Its main gaps are calibration, production plumbing (state persistence, streaming integration), pack
tooling, a licence that is not decided for closed-source adopters, and a language that grew fast in
early October and now needs its hosts to prove the new surface is used.

## Principles

The design rests on eight principles; the game hosts confirm four more in practice.

| Principle | In practice |
| --- | --- |
| One pure core, many domains | `tw-core` knows only a timestamped stream per subject and has no dependency. A domain implements `Domain` (state, `ingest`, `flush`) and composes Page-Hinkley, EMA, `RulePack` and level bands. The languages (`.domain`, `.rules`) live apart, in `tw-lang`, which the core does not depend on. `Engine::domain()` hands the domain back to the host read-only. |
| Hybrid method | Explainable rules catch the acute (rapid losses, repeated deposits, chasing); Page-Hinkley catches slow escalation no daily threshold sees. |
| Justifiable score | The 0..100 score is a weighted base plus a capped rule bonus, EMA-smoothed and banded; every contribution is named. |
| Determinism | Same input, same output, bit for bit, guarded by golden tests on the evaluator and on the whole engine path. The backtest is the same engine replayed. |
| Declarative rules | A `.rules` DSL with a level layer (`high`, `strong`, `above N`, `below N`, `is <value>`, windows, population quantiles) and a temporal layer inspired by Allen's interval algebra (`becomes`, `precedes within`, `during`, `occurs while`, `overlapping`, absence, `{ and }`, `{ or }`). An edge effect can be held `for <duration>`. The axis is declared (`timebase seconds`, `milliseconds` or `units` for a host whose axis is not time). It also runs in WASM. |
| Declared domain | A `.domain` file states what exists in a subject: markers (raw, `smoothed by` alpha or `with half-life`, drift), status values, kinds and static entities, a `window` in ticks or in time, and host metadata (`with` clauses, `host` lines) the core carries without reading. Rules address entities with selectors (`any`, `all`, `none`, by name, by attribute) and a per-entity `where` filter, expanded at compile time, so the engine is unchanged ([entities.md](entities.md)). |
| Graduated messages | Each level carries a prevention message; none says "all clear". |
| Mechanism public, numbers private | Real-data connectors, calibrated packs and validation results live in the studies repo, so they cannot leak by construction. |

What the game hosts add:

- **Domain and pack stay separate.** The domain declares series and holds no threshold; the pack
  holds every threshold and declares no series.
- **Refuse rather than fake.** A pack or domain that fails to compile switches the director off and
  logs why, instead of a silent fallback. The same rule holds inside the core: an unknown status
  value, a filter on a marker the kind lacks, a duration in seconds on a `units` axis, or a window
  shorter than the longest `for` are compile errors that name the rule.
- **Fixed cadence, declared in time.** The host pushes raw values every tick; the core does the
  smoothing, which keeps a replay equal to a live run. Half-lives and duration windows make the
  cadence a host constant rather than part of the tuning.
- **Explanation as a feature.** The reason for the last verdict is meant to be shown to designers
  and players, not just logged, and it names the entity that matched (`p2.hull < 0.35`).

## Current uses

Game direction is the most advanced use: three hosts, two engines, and designer tooling around it.

| Use | Where | Maturity |
| --- | --- | --- |
| Game direction (adaptive difficulty, enemy group tactics) | tw-space and tw-scaphe (Bevy, native Rust); bp-integration (Unreal 5.6 C++, through the C ABI) | Most advanced: a 724-line rule pack in the Unreal host (2026-10-02), hot-edited by designers |
| Responsible gambling | `tw-gambling` and the studies repo | Validated offline on bwin and Mendeley payments; not in production |
| Payment fraud | `tw-fraud` | Proof of genericity; synthetic data here, Sparkov, PaySim and ULB in the studies repo |
| Demo and pitch | `tw-demo`; `web/` | `tw-demo` narrates three synthetic trajectories; `web/` is a placeholder page with a placeholder `validation.json`, and the dashboard it points to is not in the repo |
| Domain template | `examples/domains/` (annotated template, tw-scaphe's watch domain converted) and `cargo run -p tw-markers --example domain_template` | Covered by `cargo test`; tw-scaphe runs its patrol domain on it |

What each game host does:

- **bp-integration:** one subject per enemy squad (up to 16) plus a sector aggregate, one tick per
  second. The director returns a 0..100 threat score mapped to gameplay numbers, decision flags
  (riposte, flee, rally) and the reason for the last verdict. Its migration to a `.domain` file is
  in review (2026-10-03): the host's own domain parser (about 530 lines of C++) goes, pilots become
  entities a rule reads, and drones were declared without a rule reading them (see
  [entities.md](entities.md), "Declare only what a rule reads").
- **tw-space:** a patrol hardens its tactics when the player dominates for good (a Page-Hinkley
  regime break) and eases off when it is winning. Its registry is still written in Rust.
- **tw-scaphe:** a patrol's vigilance and convergence decisions react to sonar pings. Migrated to a
  `.domain` declared on the time axis (half-lives, `window 96 seconds`, an edge bonus held `for 1
  second`); its integration found the silent truncation of a group larger than the entity table and
  the per-tick re-fire of a held flag, both now documented.

On gambling, the headline figures (held-out AUC about 0.85, forward test about 0.81, cleaned labels
0.835) predate the 18 PRs merged on 2026-09-24. Calendar-day windows, cold-start gating and the
label cutoff can move them, so they need re-measuring.

## State of the code

What a reader can check in this repository, as of 2026-10-03.

- **Ten crates.** `tw-core` (the substrate and the primitives, no dependency), `tw-lang` (the
  `.domain` and `.rules` languages, about 10,300 lines with their unit tests, apart from the core
  since #43; the core itself is about 1,000),
  `tw-markers` (the generic domain declared in text), `tw-ffi` (0.10.0, 35 C functions, all
  declared in the hand-written header and exercised by the C smoke test), `tw-gambling`,
  `tw-fraud`, `tw-eval`, `tw-connectors` (synthetic sources only), `tw-wasm` and `tw-demo`. Only
  `tw-ffi` carries a version.
- **Tests.** 384 pass, 0 fail, run on this date, plus the C smoke test; clippy is clean with
  warnings as errors. Golden digests guard the evaluator (60 cases) and the engine path;
  `TW_BLESS=1` rewrites them.
- **CI.** None since 2026-12-07 (the workflows were removed). Format, clippy, tests (the C smoke
  test against `libtw_ffi.a` included) and the wasm32 build are run by hand. No header signature
  check.
- **Hardening.** Non-finite values are refused at the C ABI and neutralised in the core; a
  timestamp older than the subject's previous one, or outside `[-2^62, 2^62]`, is refused at the
  ABI and every timestamp subtraction in the evaluator saturates (0.7.0); every ABI entry point
  catches panics and poisons the engine on one; DSL nesting is bounded at 64; a categorical slot
  refuses a code outside its value set; no TODO left in the crates.
- **One behavioural bug found and fixed by this review** ([improvements.md](improvements.md),
  M1): a `window <duration>` kept `(now - span, now]` while `over the last <same duration>` needs
  a tick at or before the cutoff, so a rule of the same length as the window was false forever,
  silently, and a `for` of the same length was cut one tick short. The window now keeps the tick
  at the horizon, and a pack whose longest rule window or hold exceeds the span is refused when
  the pair compiles. The version moved to 0.7.0 with it, which also covers `for` (#38) and
  `timebase units` (#39), shipped without a bump although #39 changed a C return value.
- **Second review of the same day, over the whole tree** (after the revert of #48). Two
  evaluator bugs fixed: `overlapping` accepted a state that started on the tick after the other
  ended, and a bound on the event form of `occurs ... while` was parsed and dropped. The Rust
  path of `tw-markers` now refuses what the C ABI already refused (out-of-order stamps, a short
  value array, an invalid configuration), so the Bevy hosts get the same guards. The core closes
  the NaN paths a Rust caller could reach (a factor product, a NaN rule bonus, an unvalidated
  window span). Both domains' assessments now carry the steps from the contributions to the score
  (`base`, `bonus`, `smoothed`, `factor`), and a late intervention label is kept rather than
  dropped. A first-flag day could be an empty day no output showed (G1): the empty days the
  gambling domain pads are now reported with the day they follow, with no change to the core.
- **Docs brought in step on this date.** [improvements.md](improvements.md) keeps only E1 open;
  the README states the licence and the game hosts; the glossary defines the core's terms and
  links only to files that exist; `examples/domains/watch.domain` declares the five vessels its
  host now runs (its per-tick constants are kept on purpose, so the conversion reads against its
  source); the AST block of [rules-dsl.md](rules-dsl.md) has `Units` and `Below`; the web stub
  and `tw-wasm` describe their state instead of a TODO and a missing hand-off document.

## Possible uses

The best next domains are those shaped like gambling: one subject drifting slowly, with a
ground-truth event to measure lead time against.

| Domain | Fit | Note |
| --- | --- | --- |
| Insider threat / UEBA (CERT dataset) | Very good | Structural twin of gambling: slow drift of one person's behavior, labelled data exists |
| Match manipulation (sports integrity) | Good | Relevant to an operator, but labels are sparse |
| Predictive maintenance | Good technically | Strongest genericity proof, little in-house relevance |
| On-device player app | Good | The WASM target shows players their own score without sending their data |
| Game direction in more engines | Good | Already proven; the C ABI makes any engine with C interop a host |
| Anti-money laundering, affordability | Medium | Deposit signals exist, but AML needs regulated typologies and reporting |
| Observability / SRE metric drift | Possible | Dedicated tools are far ahead there |

The first three come from [domains.md](domains.md), which fixes a build order of its own (fraud,
then match manipulation, insider threat, maintenance); the table above is ordered by fit.

## Advantages

Thalweg's strongest assets are explanation and determinism that are built in, not added after the
fact.

1. **Real explainability.** The score is the sum of its named contributions, which is what the ANJ
   asks for: criteria that are "explainable, identifiable and contestable". A post-hoc explanation
   of an opaque model (SHAP) gives no such guarantee. Since the entities, an explanation names the
   member and the value (`p2.hull < 0.35`), not only the rule.
2. **Determinism.** An audit, a bug report or a co-op server can replay a decision bit for bit, and
   the backtest runs the production code. Half-life smoothing and held effects are pure functions
   of the timestamp sequence, so they replay too.
3. **Embeddable anywhere.** A Rust service, the browser (WASM), C, C++ and game engines through the
   C ABI. No JVM, no cluster, no SaaS.
4. **Performance.** Tens to about a hundred nanoseconds per evaluation of a small pack; millions of
   events per second for simple rules, tens to hundreds of thousands for temporal rules (laptop,
   measured 2026-07-20 to 2026-09-01, before the memoisation of #23 and the per-tick lookback that
   `for` adds; see [bench-results.md](bench-results.md), which also notes that criterion moved
   since and the baseline must be re-captured before quoting deltas).
5. **Data stays with the operator.** Nothing leaves the host, unlike a SaaS vendor.
6. **Proven genericity.** Two detection domains and three interactive hosts run on the same core
   with no change to `tw-core`; the entity selectors, filters and held effects were all added as
   compile-time expansion or evaluator-side scans, with no new engine state.
7. **Hardening with tests.** Non-finite values neutralised, DSL nesting bounded, C ABI hardened
   (panics caught, inputs refused), 333 tests and golden determinism digests.
8. **Domains declared, not coded.** A `.domain` file, parsed by the core with no added dependency,
   replaces the per-host registries and parsers; `tw_config_from_domain` gives C and C++ hosts the
   same path, and six `tw_config_*_meta` reads give them back their own metadata. Status values are
   type-checked when the pack compiles (`is engagd` lists the valid values).
9. **Tuning in time, not in ticks.** `smoothed with half-life`, `window <duration>`, `for
   <duration>` and `timebase` make the cadence a host constant; a host can push faster to react
   sooner without retuning, and a mismatch of axes is refused at compile time.

Game-side strengths:

- **Cross-engine.** The same core and DSL run natively in Bevy and in Unreal.
- **Mature integration tooling.** Libraries committed through Git LFS with a provenance file, so
  artists build on Windows without Rust; the sync script refuses to vendor mismatched headers;
  `thalweg_probe.c` checks a pack against its domain in about 30 seconds, without the engine.
- **Temporal expressiveness in use.** `no becomes kill high during under-fire high for at least 3
  seconds` (the player is suppressed) cannot be written in a level-only rule system, and `pilot(any
  where crew is human and state is flying) rate below 0.35` correlates two facts on the same member
  where a host used to compute an aggregate in C++ and recompile for every new question.
- **The game hosts harden the core.** Page-Hinkley re-calibration, `forget`, directives,
  provenance, the time axis, the entity model, the `where` filter, held effects and the overflow
  conventions all came from an interactive host's report.

## Limitations

The limits are mostly maturity and plumbing, plus a licence question that gates any external
adoption.

1. **Licence.** Thalweg is GPL-3.0-or-later (Cargo and the LICENSE file; the README says nothing).
   A studio linking `libtw_ffi.a` into a closed game, or an operator embedding it in a proprietary
   service, needs a commercial or dual licence from the copyright holder. This is already current:
   bp-integration, a team project, links the library statically.
2. **Uncalibrated weights.** They follow the literature but are not learned; they need a real proxy
   label from an operator.
3. **Performance ceiling.** A linear heuristic will likely trail a gradient-boosted model trained on
   operator data in raw AUC. The trade-off is deliberate but should be priced.
4. **Exposure false positives.** The chronic-exposure channel sits at a false-positive rate of 0.28
   on bwin (studies repo), too high for a whole player base.
5. **Biased proxy labels.** bwin RG interventions are not addiction; closure reasons bias them, and
   the data is daily aggregates without session duration.
6. **Not a platform.** State lives in memory in one process, with no snapshot, no distribution and
   no Kafka or Flink connector. `tw-core` has no `serde`. The gambling domain caps its history at
   180 days; the marker domain at its declared window (64 ticks by default, at most 65,536).
7. **Narrow drift detection.** Page-Hinkley detects upward shifts only, on one scalar series per
   domain (one `drift` slot per `.domain`): no drops, no multivariate breaks, and it still
   accumulates per tick, not per unit of time.
8. **Young DSL, and one that grew fast.** Channels and alerts are parsed and validated but never
   executed (the compiler warns); no negative numbers outside `set`; no string escapes. Counting is
   absent by design (see below), not missing. Entities are static: a domain declares its maximum
   set, and membership cannot change at runtime. Eight language PRs landed between 2026-10-02 and
   2026-10-03 (`below`, `where`, metadata, half-lives and duration windows, `for`, `timebase
   units`, neutral names); each answers a host's documented case, but the surface to learn and
   maintain has grown, and its value exists only where the packs use it. The Unreal host's own
   assessment of its migration: real structural gain, no gameplay gain by construction.
9. **Bus factor.** Mostly one person, with no third-party audit or certification and no study of the
   messages' effect on players.

Game-side limits:

- **Threshold reachability.** The Unreal host notes a threshold that was unreachable at the game's
  real pace for months; nothing checks this automatically.
- **Hosts still derive by hand.** Aggregation is a deliberate non-goal of the DSL ("all
  aggregation lives in the domain indicators", [rules-dsl.md](rules-dsl.md)); since tw-ffi 0.8.0 a
  `.domain` computes its own markers instead (`ping = pings > 0`, `sweep = sum of pings over 20
  seconds`, [entities.md](entities.md), "Computed markers"), but no host uses them yet: tw-scaphe
  still counts `sweep` in Rust, bp-integration keeps its derivation verbs and `full` constants in
  C++ ([computed-markers.md](computed-markers.md)).
- **An entity earns its slots with a rule.** The Unreal migration declared and fed twenty-four drone
  slots per squad that no rule reads: 72 values per squad per tick, kept for the window and written
  to every recording, for no verdict. The guidance is in [entities.md](entities.md): declare a kind
  when the first rule needs it, size the table as a design question, and never truncate a larger
  group in silence (margin, overflow log, slot reuse).
- **Smoothing per entity is not smoothing the aggregate.** When a host replaces an aggregate it
  computed (the minimum of its pilots' rates, pushed as one smoothed marker) with per-entity slots
  and a selector (`pilot(any where state is flying) rate below 0.35`), the smoothing moves: each
  rate is smoothed in its slot and the rule takes the minimum of the smoothed values, where the old
  marker smoothed the minimum. The two differ whenever the minimum changes hands: the smoothed
  minimum averages the handover away, the minimum of smoothed values jumps to the newly worst pilot
  at that pilot's own level. Which reading is wanted is a design choice (the per-entity one does
  not let two pilots alternating at the bottom average each other out), and the thresholds tuned
  on the aggregate are not the thresholds for the per-entity reading; a migration replays recorded
  sessions on both before trusting the old numbers. Reported 2026-10-03, not yet measured.
- **A held flag re-fires every tick.** `flag on reinforce for 2 seconds` at 4 Hz raises the flag
  eight times; a host that acts on every verdict carrying it acts eight times. Hold a flag only
  where the host reads it as a level ([rules-dsl.md](rules-dsl.md)).
- **A window in ticks is half checked.** A `window <duration>` is checked against all the pack
  reaches back over when the pair compiles. A window counted in ticks, the default and what
  `tw_config_set_window` sets, is checked against what the pack counts in ticks only: the core does
  not know the cadence, so a hold of 30 seconds at 4 Hz in a 64-tick window is cut short with no
  error. Hosts on the time axis should declare their window as a duration.
- **Manual library builds.** Libraries are built on a workstation and committed by hand; with a
  hand-written ABI header, desync is a real risk. `cargo test` links the smoke test against the header, so a
  missing symbol or a changed `TwVerdict` layout fails, but a changed parameter list does not.
  tw-ffi is at 0.10.0 while bp-integration's shipped build still vendors 0.3.0 (Thalweg revision
  1e38768, 2026-09-24); its migration branch needs 0.6.0 or later, 0.7.0 for the window check and
  the timestamp refusals, 0.8.0 for computed markers and the slot-count reads it asked for, and
  0.8.1 for the evaluator fixes of the review (no phantom edge at the window's oldest tick,
  `overlapping` needs a tick of co-holding), which can only make a pack fire less. 0.9.0 lists
  the flags and directives of a tick (`tw_engine_flag_count` / `_item`,
  `tw_engine_directive_count` / `_item`), for a host that folds directives its own way.
  0.10.0 refuses at load the packs whose window is too short for their rules, so every pack must be
  reloaded before it ships.
  The header's version comment lagged the crate once already (0.7.0 after the 0.8.0 bump, fixed
  the same day): the planned header check should cover that string too.
- **Hosts not all migrated.** tw-scaphe runs its patrol domain from a `.domain` file on the
  generic domain (`tw-markers`); bp-integration's migration is in review; tw-space still writes its
  registry by hand. The in-repo conversion of tw-scaphe's domain (`examples/domains/watch.domain`)
  keeps the source's per-tick constants where the host has moved to half-lives, on purpose.
- **Large packs without tests.** At 724 lines, a pack needs scenario tests (scripted input, expected
  flags); the probe is only a first step.
- **Dual use.** The same mechanism protects a gambler and steers engagement in a game; harmless in a
  game, worth governance if director logic ever touches retention in a gambling product.

## Compared with gambling and fraud solutions

Thalweg does not compete head-on with these vendors: they sell products with data, clinical teams and
integrations, while Thalweg is an auditable kernel that keeps data in-house.

**Responsible gambling**

| Solution | Approach | Explainability | Deployment | Main difference from Thalweg |
| --- | --- | --- | --- | --- |
| Mindway AI (GameScanner) | AI plus clinical expertise, a "neuroscience" framing | Medium (scores and factors) | SaaS | More mature and widely deployed, but relatively opaque and data leaves the operator |
| BetBuddy (Playtech, acquired 2018) | Machine learning with an explainability focus | Good, for ML | Within the Playtech ecosystem | Tied to a supplier; Thalweg is independent and deterministic |
| Neccton (mentor) | Detection plus personalised messages to the player | Good | SaaS | Closest in philosophy (detection plus graduated prevention), but proprietary |
| Future Anthem | Behavioral AI for safer gambling and engagement | Medium | SaaS | Mixes protection and marketing; Thalweg has one goal |
| PlayScan (Svenska Spel) | Self-assessment shown to the player (traffic light) | Good | At the operator, player-facing | Comparable to the on-device WASM use Thalweg allows |
| ANJ algorithm | Heuristic, 23 indicators over six months | Strong, by design | Regulator side | Thalweg aligns with it (`GamblingConfig::anj()`, see [anj-criteria.md](anj-criteria.md)); per-indicator weights are not published |

**Payment fraud**

| Solution | Approach | Position of Thalweg |
| --- | --- | --- |
| Featurespace ARIC (Visa) | Adaptive behavioral analytics, online ML | Far ahead on fraud; Thalweg's fraud domain is only a genericity proof |
| FICO Falcon, SEON, Sardine | ML, rules and data enrichment (device, email, network) | Thalweg has no enrichment and no consortium data |

## Compared with game AI and direction tools

Thalweg replaces none of these: it is a director layer above behavior trees or utility AI, deciding
the group's posture and flags while they execute.

| Solution | Pros | Cons | Prefer it over Thalweg when |
| --- | --- | --- | --- |
| **Thalweg** | Declarative, designer-editable rules; typed entities, status values and per-member filters (`pilot(any where state is flying) hull below 0.35`); detects regime breaks over time; tuning declared in time, so cadence is free; a reason for each decision, naming the member; bit-exact determinism; same core in Bevy and Unreal | No action execution, navigation or perception; counts are declared in the domain, never in a rule; packs grow without scenario tests; entity tables are static; GPL-3 | (reference row) |
| Hand-written director (L4D AI Director style) | Fully tailored to the game; no abstraction cost; proven in shipped games | Logic and thresholds buried in engine code; designers need a programmer; usually no explanation; rewritten per game | One specific pacing model, owned by a programmer for good |
| Hidden difficulty score (RE4-style rank, rubber-banding) | Trivial to build; cheap at runtime; invisible to the player | Opaque, hard to tune or debug; reacts to a counter, not a regime change; can feel unfair or be exploited | A simple invisible nudge is enough |
| Utility AI (IAUS) | Rich per-agent decisions with response curves; scales to many agents; well documented | Decides per agent, not per group or phase; curve tuning is an art; little memory of time | Choosing what each enemy does now (complements Thalweg) |
| Behavior trees, UE StateTree, GOAP | Native engine tooling, visual editors, debuggers; the industry standard for execution | Reactive, no notion of trend or regime, no global score | Always, for execution: one level below Thalweg |
| Fact/rule matching (Valve dynamic dialogue, Ruskin GDC 2012) | Data-driven, designer-friendly, thousands of rules, very fast | Matches current state only: no time, drift or score | Dialogue or bark selection, where history matters little |
| AI middleware (e.g. Kythera AI) | Complete package (navigation, perception, behaviors), editor integration, support | Cost and lock-in; does not target pacing or regime detection | Navigation and agent AI matter more than group direction |

The unique combination is temporal reasoning, explanation and determinism declared in data. Its costs
are the licence and the lack of a pack test harness.

## Compared with CEP and stream processing

CEP engines answer "did this pattern of events happen?" at scale; Thalweg answers "how risky is this
subject, why, and is it getting worse?", per subject and anywhere code runs. They compose rather than
compete.

| | Thalweg | Esper | Flink CEP | Siddhi | Drools Fusion | Kafka Streams / ksqlDB |
| --- | --- | --- | --- | --- | --- | --- |
| Runtime | Rust library; WASM and C ABI | Java (NEsper for .NET) | Java/Scala on a Flink cluster | Java library or server | Java (JVM) | Java library / SQL server |
| Deployment | In process, anywhere (server, browser, game) | In process, single JVM | Distributed cluster | Embedded or server, K8s | Embedded in the JVM | Embedded with Kafka |
| Rule language | `.rules` DSL, close to plain English, over a `.domain` declaration (static entities, status values, filters, durations) | EPL (SQL-like), patterns, `match_recognize` | Java pattern API; SQL `MATCH_RECOGNIZE` | SiddhiQL (SQL-like) | DRL rules with temporal operators | Windowed aggregations and joins, no pattern matching |
| Temporal operators | Yes, Allen-inspired (`becomes`, `precedes within`, `during`, `occurs while`, `overlapping`, absence), effects held `for` a duration | Yes (followed-by, `timer:within`, `not`) | Yes (`next`, `followedBy`, `within`, quantifiers) | Yes (patterns, sequences) | Yes, the 13 Allen operators | Windows only |
| Counting, quantifiers | Not in rules, by design: counts are domain indicators; quantifiers only over a subject's entities | Yes | Yes (`times`, `oneOrMore`) | Yes | Yes (`accumulate`) | Yes (aggregations) |
| Built-in score and explanation | **Yes**: 0..100 score, named contributions, rule provenance down to the entity | No | No | No | Partial (which rule fired) | No |
| Drift / regime detection | **Yes** (Page-Hinkley, EMA) | No | No | No | No | No |
| Scale-out | No (one process; partitioning left to the host) | Single node (HA in commercial editions) | **Yes**, keyed parallelism | Partial | No | **Yes**, Kafka partitions |
| Fault tolerance | No (in-memory state, no snapshot) | Commercial editions | **Yes**: checkpoints, exactly-once | Partial | Session persistence | **Yes**: changelog topics, exactly-once |
| Event time, late data | Per-subject order required; the gambling domain drops and counts late events, the marker domain does not check order | Configurable | **Yes**: watermarks, allowed lateness | Partial | Pseudo clock or real time | Yes: grace periods |
| Cross-subject patterns | No, by design: rules see one subject; the host re-keys or feeds aggregate subjects (below) | Yes (joins, named windows) | Yes: key by any attribute, or unkeyed at parallelism 1; joins across streams | Yes (joins, multi-stream patterns) | Yes (rules join any facts) | Joins and re-keyed aggregations, no patterns |
| Determinism | **Guaranteed**, bit-exact, golden-tested | Possible with an external clock | Yes under event time and fixed input | Possible | Yes with the pseudo clock | Mostly, with event time |
| Footprint, latency | Tiny; tens of ns per evaluation | Small; very fast on one node | Cluster overhead; latency typically in ms | Small | Moderate (JVM, rule network) | Depends on Kafka round trips |
| Connectors | None in this repo (real ones in the studies repo) | Adapters | **Many** (Kafka, files, databases) | Many | Few | Kafka |
| Licence | GPL-3.0 | GPL v2 plus commercial | Apache 2.0 | Apache 2.0 | Apache 2.0 | Apache 2.0 (ksqlDB: Confluent Community License) |

**Cross-subject patterns.** The gap is narrower than "No" suggests, but it is real. A rule only ever
sees one subject's markers ([rules-dsl.md](rules-dsl.md), CEP boundary), and the entity design keeps
that line ([entities.md](entities.md), non-goals). What a host can do today:

- **Choose the subject key.** The key is the host's, so a pattern across accounts on one match
  becomes a per-subject pattern keyed by `matchid` ([domains.md](domains.md)), as Flink re-keys a
  stream.
- **Push an aggregate subject.** bp-integration feeds a sector subject next to its squads, with
  values the host computes from them.
- **Group inside a subject.** Static entities ([entities.md](entities.md)) let one subject hold a
  squad's members, so `pilot(any where state is flying) hull below 0.35` needs no second subject
  and no host-side aggregate.

What stays out of reach: correlating two keys in one rule (an account and a device, a card and a
merchant), so fraud rings, multi-accounting and collusion need a join upstream (Flink, Kafka
Streams) whose output reaches Thalweg as markers. Each workaround also moves logic into host code,
where it has no provenance in the explanation.

**Pros and cons against Thalweg**

| Tool | Better than Thalweg at | Worse than Thalweg at |
| --- | --- | --- |
| Esper | Pattern expressiveness (EPL, `match_recognize`), cross-stream joins, named windows, years in production | JVM only; no score, explanation or drift; also GPL; harder for non-programmers to read |
| Flink CEP | Scale, fault tolerance, event time and late data, connectors, huge keyed state (RocksDB) | Heavy to operate; patterns in Java or SQL; no score, explanation or drift; cannot embed in a game or browser |
| Siddhi | Lighter than Flink yet embeddable on the JVM; SQL-like; many connectors | Same gaps on score, explanation and drift; smaller community |
| Drools Fusion | Closest temporal model (Allen's algebra), full rule engine (truth maintenance, conflict resolution), pseudo clock for deterministic tests | JVM; rule-network performance; DRL is hard for designers; no score fusion or drift |
| Kafka Streams / ksqlDB | Transport, partitioning, exactly-once state, joins, interactive queries | No pattern matching or temporal operators; no decision layer |

**How they fit together.** For an operator: Kafka, then Flink keyed by account (state, checkpoints,
watermarks), with the Thalweg kernel scoring each key as a Rust service, a JNI or FFI call, or a
sidecar. In games and browsers, Thalweg runs alone, where no JVM engine can go.

**What Thalweg can borrow:**

- **State snapshots and restore** (Flink checkpoints): for production restarts and for game saves.
- **Watermarks with allowed lateness** (Flink, Kafka Streams): buffer slightly late events instead
  of dropping them.
- **Windowed counts** (Flink `times`, Esper `match_recognize`): as a computed marker in the
  `.domain` (`sum of ping over 20 seconds`), not a rule operator, since the DSL keeps aggregation
  out by design ([computed-markers.md](computed-markers.md)).
- **A test pseudo clock** (Drools Fusion): a replayable scenario harness for packs.

## Positioning and plan

Thalweg is one core with two markets, and the game middleware market is where it is strongest today.

- **Game direction middleware:** proven in use, with a clear differentiator and weak competition,
  since most directors are hand-written per game. The language now lets a rule speak about a
  member; whether that is worth its surface is decided by the next design passes in the hosts, not
  by the core.
- **Responsible gambling detection:** technically aligned with the ANJ and validated offline, but
  facing established vendors and lacking calibration, persistence and evidence of impact.

The two reinforce each other: the game hosts harden the core faster than the gambling domain would
alone. Every core change of October 2026 came from a host's report, and two of them (the overflow
of a fixed entity table, the re-firing held flag) were found by a host within a day of shipping.

### Plan for the updated priorities

The plan runs in three stages, cheapest and most unblocking first. The third stage starts only once a
gambling pilot is decided, and no dates are set yet. Stage 1 opens with the findings of the
2026-10-03 review; the code fix and the docs pass were done the same day, the rest is open.

```mermaid
flowchart LR
  subgraph S1["Stage 1: Now, cheap and unblocking"]
    s1z["Fix M1, bump tw-ffi (done)"]
    s1a["Licence decision"]
    s1b["Re-measure bwin baseline"]
    s1c["Boosted challenger on bwin"]
    s1d["Exposure alert band"]
    s1e["CI-built tw-ffi releases"]
    s1f["Docs and README in step (done)"]
  end
  subgraph S2["Stage 2: Next, the game market"]
    s2a["Pack scenario tests"]
    s2b["Computed markers: sums and arithmetic"]
    s2c["Header signature check"]
    s2d["Reachability report"]
    s2e["Entities, filters, durations (done)"]
    s2f["Hosts migrated to .domain"]
    s2g["Unreal plugin, domain from Blueprints"]
    s2h["Re-bench after memoisation and for"]
  end
  subgraph S3["Stage 3: When a gambling pilot exists"]
    s3a["State snapshot and restore"]
    s3b["Kafka streaming POC"]
    s3c["Calibration on operator data"]
    s3d["Message impact study"]
  end
  GA{{"Gate A: 0.7.0 released; licence decided; bwin baseline and challenger recorded; libraries vendored from a CI release"}}
  GB{{"Gate B: every host pack runs its scenario tests in CI"}}
  GC{{"Gate C: defined when the pilot is decided"}}
  S1 --> GA --> S2 --> GB --> S3 --> GC
```

**Stage 1: Now, cheap and unblocking**

- [x] Fix M1 ([improvements.md](improvements.md)): a duration window covers a rule window or a
  hold of the same length (the tick at the horizon is kept), a longer one is refused when the
  pair compiles, timestamps are range-checked and order-checked at the C ABI, and `tw-ffi` is
  0.7.0, which also covers #38 and #39. Done 2026-10-03; tested in tw-core, tw-markers and
  tw-ffi. The release itself (a vendored build in the hosts) is the CI item below.
- [ ] Decide the licence for external adopters: keep GPL-3, dual licence, or a commercial exception.
  bp-integration already links the library statically, so this matters before that game is
  distributed. Done when the decision is in the README and bp-integration has an explicit grant.
- [ ] Re-measure the bwin baseline after the 18 PRs of 2026-09-24, in the studies repo (runners and
  data are ready). Done when new AUC, recall and FPR sit next to the old ones, with the cause of
  each shift.
- [ ] Train a gradient-boosted challenger on bwin with the same split. Done when the AUC gap
  between it and Thalweg is recorded: the price of explainability.
- [ ] Give the exposure channel its own higher alert band. Done when its FPR on bwin is within the
  5% budget the studies use, with its recall reported.
- [ ] CI builds `tw-ffi` for Linux and Win64 (a native MSVC runner) and publishes them as a release.
  Done when bp-integration's vendored libraries come from a CI release and the provenance file names
  its tag.
- [x] Bring the docs in step: E2, H1 and D1 moved to the closed section of
  [improvements.md](improvements.md) with M1; the README states the licence and the game hosts;
  the glossary has no dead link and defines the core's terms; `examples/domains/watch.domain`
  declares five vessels (its per-tick constants stay, so the conversion reads against its source);
  the AST block in [rules-dsl.md](rules-dsl.md) has `Units` and `Below`; the web stub describes
  its state. Done 2026-10-03.

Gate A: 0.7.0 released, licence decided, bwin baseline and challenger recorded, libraries vendored
from a CI release.

**Stage 2: Next, the game market**

- [ ] A scenario format and test runner for packs: scripted ticks in, expected flags and score
  bands out, generalising `thalweg_probe.c`. Done when each host's pack runs its scenarios in CI
  (bp-integration needs a CI runner first). This is also where the per-entity smoothing gap gets
  its number.
- [x] Move the generic marker-driven domain out of `tw-ffi` into its own crate, `tw-markers`, so a
  Rust host no longer depends on the C layer for it (reported by tw-scaphe). `tw-ffi` re-exports it.
  Done in #35.
- [x] Computed markers in the `.domain`: arithmetic between markers of one tick (`threat =
  proximity * speed`, `ping = pings > 0`) and sums over a duration (`sweep = sum of pings over 20
  seconds`), declared next to smoothing and drift; the grammar in `tw-lang`, the sum primitive in
  `tw-core`, the execution in `tw-markers` ([computed-markers.md](computed-markers.md)). Shipped in
  tw-ffi 0.8.0, with `tw_config_slot_count` and `tw_config_slot_name`.
- [ ] Hosts adopt computed markers. tw-scaphe is the pilot: done when it pushes raw counters only
  and drops its Rust `Sweep`; bp-integration follows as a step of its own, dropping `crew-size`
  and its derived values from its C++.
- [ ] Check the C header's function signatures, not only the symbols and the `TwVerdict` layout
  (e.g. cbindgen in check mode). Done when a changed parameter list fails CI.
- [ ] Threshold reachability report on recorded sessions, reusing the scenario format. Done when an
  unreachable threshold shows up before play-testing.
- [x] Static entities and categorical values, declared in a `.domain` file the Thalweg user writes,
  from a template Thalweg ships ([entities.md](entities.md)). Done when a host's pack can say
  `drone(any) state is engaged` and the explanation names the entity that matched. Done in #25 to
  #29 (tw-ffi 0.4.1), extended by host metadata (#32, 0.5.0), `where` filters (#33), `below` (#34),
  neutral names (#37) and the overflow conventions (d057ac2).
- [x] Tuning on the time axis: half-life smoothing and duration windows (#36, 0.6.0), held edge
  effects `for <duration>` (#38), `timebase units` for a host whose axis is not time (#39),
  `Engine::domain()` for a host that builds its samples from the slot table (d057ac2). Done; the
  version bump is in Stage 1.
- [ ] Migrate the hosts to `.domain` files. tw-scaphe is done; bp-integration's migration is in
  review (2026-10-03) and its merge is the judge of the entity work (lines of C++ removed, the
  bench's gap, and whether the next design pass writes a rule per pilot or per drone); tw-space
  still writes its registry by hand. Done when no host matches marker names or parses a domain
  file itself.
- [ ] Re-bench after the memoisation of #23 and the per-tick lookback of `for`, with the current
  criterion, so [bench-results.md](bench-results.md) describes the shipped evaluator. Done when the
  table has a row dated after 2026-10-03.
- [ ] An Unreal plugin in its own project, extracted from bp-integration's `ThalwegDirector`, whose
  editor module generates the `.domain` from the Blueprints (kinds, enum states, attributes) and
  validates the pack on save ([unreal-plugin.md](unreal-plugin.md)). After the bp-integration
  migration merges. The generator must not emit a kind for every Blueprint it sees: a kind is
  declared when a rule needs it. Done when bp-integration consumes the plugin and no longer writes
  its domain by hand.

Gate B: every host's pack runs its scenario tests in CI.

**Stage 3: When a gambling pilot exists**

- [ ] Snapshot and restore of per-subject state, in a versioned, bit-exact format (no `serde`
  exists in the core today). Done when a run stopped, restored and resumed matches an uninterrupted
  run bit for bit.
- [ ] Streaming proof of concept: Kafka in, a Thalweg service, decisions out. Done when the bwin
  replay through Kafka matches the in-process replay.
- [ ] Calibrate weights on an operator proxy label. Blocked on a data agreement.
- [ ] Study the messages' effect on players, with a usage governance policy. The design can start
  early; running it needs a partner operator and an ethics review.
- [ ] A late-event buffer with allowed lateness, only if a real source sends late events (hosts
  push in order today, and replays are sorted).

Gate C: defined when the pilot is decided.
