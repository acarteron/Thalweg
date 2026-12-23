# thalweg

An explainable, deterministic detection core in Rust for escalation in a per-subject event
stream. One pure, *domain-agnostic* core, with domains plugged in: responsible gambling (the
reference domain, validated offline), payment fraud (a genericity proof), and game direction,
where three game hosts on two engines (Bevy in native Rust, Unreal through the C ABI) steer
enemy groups with it and are its most exercised use today. Surfaces: a Rust library, a C ABI
for native hosts, a WASM build, a backtest harness. One core, many clients.

Licence: GPL-3.0-or-later (see [LICENSE](LICENSE)). A closed-source host that links the
library needs a commercial or dual licence from the copyright holder; that decision is open
([docs/analysis.md](docs/analysis.md), plan, stage 1).

The core knows nothing about bets, days, or indicators. It owns only what is universal to
a per-subject, timestamped event stream: routing events to per-account state, and a small
toolkit of reusable detection primitives (Page-Hinkley drift, EMA smoothing, data-driven
rule thresholding, score-to-level banding). A subject area is plugged in by implementing
the thin `Domain` trait (a `State`, an `ingest`, a `flush`): the domain decides how to
fold the stream (e.g. into per-day features), computes its own indicators, and assembles
its own assessment, composing the core's primitives. Gambling is the reference
implementation; any other escalation-detection domain can implement `Domain` and reuse
the substrate and toolkit.

## Architecture

![Thalweg architecture](docs/assets/architecture_thalweg.png)

One pure core, many surfaces. Sources adapt raw input to the canonical event model; the
engine routes events per subject to a plugged-in domain; the domain folds the stream,
computes its own indicators, composes the core's primitives, and emits an explainable
verdict; four surfaces expose the same deterministic engine. ([SVG version](docs/assets/architecture_thalweg.svg).)

## Principle

Hybrid methodology: explainable rules catch the acute (rapid losses, repeated
deposits, intensity, chasing), and a drift detector (Page-Hinkley) catches the slow
escalation that no daily threshold fires on. Fusion produces a 0..100 score where
every point is justifiable. A graduated message layer accompanies each level, never
issuing an all-clear.

Key property: the engine is deterministic for a given state. The backtest is this
engine in replay mode, so demo, quantified proof and production run the same logic.

## Documentation

| Doc | What it covers |
|-----|----------------|
| [docs/rules-dsl.md](docs/rules-dsl.md) | The rules DSL: grammar, the AST, how a `.rules` pack compiles to a `RulePack`, and the design rationale. |
| [docs/domains.md](docs/domains.md) | The new-domain roadmap: event models, indicators, rules, weights, datasets and build order for fraud, match manipulation, insider threat and predictive maintenance. |
| [docs/anj-criteria.md](docs/anj-criteria.md) | The ANJ detection algorithm (23 indicators / 4 groups, risk bands, validation, the operator detection gap) and how the `anj()` profile maps to it. |
| [docs/glossary.md](docs/glossary.md) | Acronyms used across the docs (ANJ, RG, AUC, FPR, ROC, ...). |
| [docs/improvements.md](docs/improvements.md) | Improvement backlog: defects found by *using* the core from a host, each with evidence, cause and the cost of fixing it. |
| [docs/analysis.md](docs/analysis.md) | Analysis and positioning: principles, current and possible uses, advantages and limits, comparison with gambling, fraud, game AI and CEP tools, and the phased plan. |
| [docs/entities.md](docs/entities.md) | Design note (implemented): static entities and categorical values in a subject, the `.domain` declaration and its grammar, the template Thalweg ships, and what the game hosts' integrations taught. |
| [docs/computed-markers.md](docs/computed-markers.md) | Design note (implemented): arithmetic and windowed sums declared in the `.domain`, so counts leave host code without entering the rules. |
| [docs/bench-results.md](docs/bench-results.md) | Evaluator benchmarks: the baseline, each optimisation step and its measured effect. |
| [docs/unreal-plugin.md](docs/unreal-plugin.md) | Design note (proposed): an Unreal plugin, in its own project, that generates the `.domain` from the artists' Blueprints and validates the pack in the editor. |

The as-built indicator/rule reference, the real-data validation findings and the calibrated
packs live in the private studies repo, not here (this repo ships mechanism, not numbers).

## Workspace

```
thalweg/
  crates/
    tw-core/         generic event-stream substrate + detection toolkit, no I/O (the IP)
      domain.rs      the plugin contract: Event (account + timestamp), Domain (State/ingest/flush)
      source.rs      the EventSource trait: a raw source -> canonical events (real impls stay private)
      engine.rs      Engine<D>: routes timestamped events per account to domain state
      drift.rs       Page-Hinkley, slow-drift detector (a plain scalar series)
      ema.rs         Ema: a generic one-scalar exponential smoother
      rules.rs       generic rule engine (Rule<K>/RulePack<K>), the DSL compile target
      config.rs      default score-to-level thresholds
      fusion.rs      fuse<K>(): weighted base + capped rule bonus, EMA-smoothed, banded
      stats.rs       small numeric helpers domains use (mean, std, slope, ...)
    tw-lang/         the languages, apart from the core: .domain (what exists) and .rules (what to
                     decide); lexer, parsers, resolve, eval; no dependency
    tw-gambling/     the gambling domain: the reference Domain implementation
      event.rs       canonical betting event model (impl Event; day() derived here)
      money.rs       amounts in minor units (never a float for money)
      features.rs    DailyFeatures: the per-day accumulator (a domain concern)
      indicators.rs  the gambling Indicator set + its math (financial-heavy, cf. ANJ)
      rules.rs       the default (uncalibrated) rule pack + the DSL registry
      assessment.rs  Contribution + Assessment (the explanation object)
      messages.rs    the Message type + graduated prevention messages (content as data)
      domain.rs      Gambling + GamblingState: day bucketing, fold, fusion, scoring
      eval.rs        the tw-eval Outcome/Labeled impls for the gambling types
    tw-fraud/        a second domain: payment fraud, scored per transaction (genericity proof)
      synthetic.rs   deterministic fraud cards (legit, card-testing then takeover), kept in-crate
    tw-connectors/   SYNTHETIC source adapters only (real-data readers live in the private repo)
      synthetic.rs   deterministic gambling trajectories (the three demo profiles)
    tw-eval/         the generic measurement harness: Outcome/Labeled traits, evaluate<D>, roc_auc
    tw-demo/         binary: synthetic narrative + domain-parametric metrics (Engine in replay)
    tw-wasm/         wasm-bindgen wrapper: run_trajectory (the dashboard's gambling scope) and
                     Director (a declared .domain + .rules driven tick by tick, tw-ffi's browser twin)
    tw-markers/      the marker-driven domain: a host DECLARES markers/smoothing/drift, no Rust
    tw-ffi/          C ABI surface over tw-markers, for native hosts (game engines, C++ services)
      lib.rs         the C ABI (marshalling only), include/tw_thalweg.h is the contract
  tools/
    ffi-release.sh   builds the isolated static archives of tw-ffi
    isoler/          makes the Rust std inside such an archive private
  examples/rules/    default (uncalibrated) DSL packs: gambling.rules, fraud.rules
  examples/domains/  .domain + .rules pairs: the annotated template, and the watch conversion
  web/               dashboard stub (build/run notes + example validation JSON, no live scope yet)
```

Real-data connectors, study runners and validated (calibrated) rule packs live in a
separate PRIVATE repo that depends on these public crates; nothing real ships here.

## Build and run

Needs a current stable Rust toolchain (edition 2024).

```
cargo build --workspace        # compile everything
cargo test --workspace         # run the test suite (core + domains + DSL + harness)
cargo clippy --workspace       # lints
cargo fmt --all                # formatting (edition 2024)
cargo run -p tw-demo           # the synthetic demonstration (narrative + metrics)
```

`cargo run -p tw-demo` replays the three synthetic gambling trajectories and a synthetic
fraud population through the real engine: recreational with no actionable signal, chasing
flagged 11 days before the incident (day 52, incident day 63), escalation 25 days before
(day 58, incident day 83), each with its
explanation and graduated message, followed by the domain-parametric metrics.

### Web dashboard (mechanism showcase)

`web/index.html` is currently a STUB: it loads the example `validation.json` (placeholder
values) and documents the WASM entry point, but it does not import `web/pkg`, so no live
risk scope runs in the browser today (the page says so). `tw-wasm` itself builds and
exposes `run_trajectory`; to build the package the scope will use, then serve `web/` (it must
be served over HTTP, not opened as a file):

```
# needs wasm-pack (cargo install wasm-pack) and the wasm32-unknown-unknown target
wasm-pack build crates/tw-wasm --target web --out-dir ../../web/pkg   # -> web/pkg/
python3 -m http.server -d web 8000                                    # open http://localhost:8000
```

### Browser hosts (`Director`)

`tw-wasm` also exposes `Director`, the browser twin of `tw-ffi` for a host that plays what a
native host plays: `new Director(domainText, rulesText)` parses the `.domain` and compiles the
pack (it throws the reason, with its line), then `ingest(subject, ts, Float64Array)` pushes one
tick and returns the verdict (`score`, `level`, `drift`, `fired`, `flags`, `directive(name)`,
`why`). The slot table, categorical codes and host metadata read back as in the C ABI
(`slotCount`, `slotIndex`, `valueCode`, `slotMeta`, `hostMeta` and their `Items` forms). The
refusals are the C ABI's, thrown with their reason instead of returned as false; `selftest(12)`
and `version()` are the proof of life. For a page opened from `file://`, build the classic-script
glue and hand it the bytes, no fetch:

```
wasm-pack build crates/tw-wasm --release --target no-modules --out-dir <dir>
# page: <script> with tw_wasm.js, then wasm_bindgen.initSync({ module: <Uint8Array of tw_wasm_bg.wasm> })
```

### Native hosts (`tw-ffi` 0.9.0)

The C ABI declares marker-driven domains from `.domain` text or from C calls, compiles a `.rules`
pack, and exposes an explainable verdict on every tick. It also lists the decision effects raised
by the last tick: `tw_engine_flag_count` / `tw_engine_flag_item` for flags and
`tw_engine_directive_count` / `tw_engine_directive_item` for named numeric directives. The full
contract is [tw_thalweg.h](crates/tw-ffi/include/tw_thalweg.h).

`tools/ffi-release.sh` builds isolated static archives that keep Rust standard-library symbols
private and expose only the `tw_*` ABI. It produces Linux, macOS, Windows and WASM archives under
`target/ffi-release`, plus the public header, licence and `VERSIONS` manifest.

```
tools/ffi-release.sh
```

Set `TARGETS` to build a subset, or `OUT` to choose another output directory (a new or empty one, or
a previous release, which is replaced once the build succeeds). A C smoke test links
and runs the Linux archive like this:

```
cc crates/tw-ffi/tests/smoke.c -Icrates/tw-ffi/include \
   target/ffi-release/x86_64-unknown-linux-gnu/libtw_ffi.a -lm -ldl -lpthread -o tw-ffi-smoke
./tw-ffi-smoke
```

### The rules DSL

Rule packs are authored as declarative `.rules` files and compiled to the engine's rule
packs by `tw-lang` (which also ships in the WASM build). The default, uncalibrated
packs are in [examples/rules/](examples/rules/); the grammar and design are in
[docs/rules-dsl.md](docs/rules-dsl.md).

## Canonical event model

The gambling domain (`tw-gambling`) defines `PlayerEvent { account, ts, product, kind }`,
where `ts` is an epoch timestamp to the second and `kind` covers `BetPlaced`, `BetWon`,
`BetLost`, `BetVoid` (settlements carry the stake, so a bet's net is realised on the
settlement day), `Deposit`, `Withdrawal`, `DailyActivity` (aggregate sources), `SessionStart/End`,
`SelfExclusion`, and `RgIntervention` (backtest ground truth). The core only sees it
through the `Event` trait (`account()` + `timestamp()`), blind to its shape. Bucketing the
stream into days, and degrading gracefully with the richness of the source, are the
domain's concern: the core deals only in timestamps.

## Adding a domain

The core is generic over a thin `Domain`: a `State` type, an `ingest(state, event)` that
processes one timestamped event and optionally emits an assessment, and a `flush(state)`.
To detect escalation in another subject area, a new crate implements it: choose an `Event`
type (give it `account()` + `timestamp()`), decide what state to keep and how to fold the
stream into it (per day, per session, ... whatever fits), and assemble an assessment. The
reusable primitives (`PageHinkley` drift, `Ema` smoothing, `RulePack` thresholding,
`level_of` banding, `stats`) are there to compose. `tw-gambling` is the worked example;
`Engine::new(MyDomain::new())` is all the wiring, and `engine.state(account)` reads back
any domain-defined fields.

A domain that is only markers, entities and rules needs no Rust at all: declare it in a
`.domain` file (kinds, entities with attributes, categorical and numeric markers, smoothing,
weights, drift, window) and write its `.rules` pack against it. Start from
[examples/domains/template.domain](examples/domains/template.domain) and its
[template.rules](examples/domains/template.rules); `cargo run -p tw-markers --example domain_template`
runs the pair from Rust ([domain_template.rs](crates/tw-markers/examples/domain_template.rs)), and C
or C++ hosts load the same text with `tw_config_from_domain` (see
[tw_thalweg.h](crates/tw-ffi/include/tw_thalweg.h)). [watch.domain](examples/domains/watch.domain)
converts an existing hand-written game domain; [docs/entities.md](docs/entities.md) has the
grammar.

## Plugging in real data

This repo ships no real-data connector: the readers for real datasets live in the private
repo. The public contract is the `EventSource` trait (`tw_core::EventSource`, re-exported by
`tw-connectors`): a source declares its `Event` type and turns its raw input into a
`Vec` of canonical, timestamped events via `into_events`. `tw-connectors::SyntheticSource`
is the worked example. To backtest on a labelled dataset (e.g. the Transparency Project
trigger dataset of RG cases), implement `EventSource` over it (emitting `RgIntervention`
events for the ground truth), feed `Engine`, and compare `first_flag_day` against
`intervention_day`.

## Upcoming surfaces

- `tw-service`: the core behind an API / stream consumer, deployed at the operator (data
  residency), feeding its compliance case management.
- The on-device player app: the same core, through the existing `tw-wasm` build, running on
  the player's GDPR export, with raw data never leaving the machine.

## Caveats

Synthetic data by default: it validates the logic, not the clinical relevance. The
weights, thresholds and messages belong to addiction science and public health and must
be validated before any real use. A detector with no human handoff does harm to this
population: every strong signal must open a door to real help.
