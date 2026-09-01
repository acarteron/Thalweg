# thalweg

A bootable codebase for explainable risky-gambling detection. A single pure,
deterministic, *domain-agnostic* detection core in Rust, with gambling plugged in as one
domain, wrapped in several surfaces (operator service, on-device player app, backtest).
Voicetastic pattern: one core, many clients.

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

![Thalweg detection architecture](docs/assets/architecture_detection_jeu_a_risque.png)

One pure core, many surfaces. Sources adapt raw input to the canonical event model; the
engine routes events per subject to a domain; the domain folds the stream, computes its
indicators, and fuses them into an explainable score. ([SVG version](docs/assets/architecture_detection_jeu_a_risque.svg).)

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
      dsl/           the rules DSL: ast, lexer, parser, resolve, eval (compiles .rules -> RulePack)
      config.rs      default score-to-level thresholds
      fusion.rs      fuse<K>(): weighted base + capped rule bonus, EMA-smoothed, banded
      stats.rs       small numeric helpers domains use (mean, std, slope, ...)
    tw-gambling/     the gambling domain: the reference Domain implementation
      event.rs       canonical betting event model (impl Event; day() derived here)
      money.rs       amounts in minor units (never a float for money)
      features.rs    DailyFeatures: the per-day accumulator (a domain concern)
      indicators.rs  the gambling Indicator set + its math (financial-heavy, cf. ANJ)
      rules.rs       the default (uncalibrated) rule pack + the DSL registry
      assessment.rs  Contribution + Assessment (the explanation object)
      messages.rs    the Message type + graduated prevention messages (content as data)
      domain.rs      Gambling + GamblingState: day bucketing, fold, fusion, scoring
    tw-fraud/        a second domain: payment fraud, scored per transaction (genericity proof)
    tw-connectors/   SYNTHETIC source adapters only (real-data readers live in the private repo)
      synthetic.rs   deterministic trajectories (gambling profiles, fraud cards)
    tw-eval/         the generic measurement harness: Outcome/Labeled traits, evaluate<D>, roc_auc
    tw-demo/         binary: synthetic narrative + domain-parametric metrics (Engine in replay)
    tw-wasm/         wasm-bindgen wrapper (run_trajectory) powering the web dashboard scope
    tw-ffi/          C ABI surface: the core for native hosts (game engines, C++ services)
      domain.rs      the marker-driven domain: a host DECLARES markers/smoothing/drift, no Rust
      lib.rs         the C ABI (marshalling only), include/tw_thalweg.h is the contract
  examples/rules/    default (uncalibrated) DSL packs: gambling.rules, fraud.rules
  web/               the validation/pitch dashboard (synthetic scope + example JSON)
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
flagged ~12 days before the incident, escalation ~25 days before, each with its
explanation and graduated message, followed by the domain-parametric metrics.

### Web dashboard (mechanism showcase)

The dashboard's live risk scope runs the real core compiled to WASM in the browser. Build
the WASM package, then serve `web/` (it must be served over HTTP, not opened as a file):

```
# needs wasm-pack (cargo install wasm-pack) and the wasm32-unknown-unknown target
wasm-pack build crates/tw-wasm --target web --out-dir ../../web/pkg   # -> web/pkg/
python3 -m http.server -d web 8000                                    # open http://localhost:8000
```

### The rules DSL

Rule packs are authored as declarative `.rules` files and compiled to the engine's rule
packs by `tw-core::dsl` (which also ships in the WASM build). The default, uncalibrated
packs are in [examples/rules/](examples/rules/); the grammar and design are in
[docs/rules-dsl.md](docs/rules-dsl.md).

## Canonical event model

The gambling domain (`tw-gambling`) defines `PlayerEvent { account, ts, product, kind }`,
where `ts` is an epoch timestamp to the second and `kind` covers `BetPlaced`, `BetWon`,
`BetLost`, `Deposit`, `Withdrawal`, `DailyActivity` (aggregate sources), `SessionStart/End`,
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

## Plugging in real data

The `csv_daily` connector reads lines
`account,day,stake,loss,bets,deposits,products` and explodes each line into a stream of
timestamped events (deposits, bets placed, winning/losing settlements) spread across the
day: downstream then sees the same grain as a real-time operator stream. The day's totals
(stake, net loss, bet/deposit counts, products) are reconstructed exactly; the details
missing from the aggregate (timing, deposit amounts, the outcome of each bet) are
fabricated deterministically. For a backtest on the Transparency Project trigger dataset
(labelled RG cases), map its columns to this format, feed `Engine`, and compare
`first_flag_day` against `intervention_day`.

## Upcoming surfaces

- `tw-service`: the core behind an API / stream consumer, deployed at the operator (data
  residency), feeding its compliance case management.
- `tw-wasm`: the same core compiled to WASM for the on-device player app, running on the
  player's GDPR export, with raw data never leaving the machine.

## Caveats

Synthetic data by default: it validates the logic, not the clinical relevance. The
weights, thresholds and messages belong to addiction science and public health and must
be validated before any real use. A detector with no human handoff does harm to this
population: every strong signal must open a door to real help.
