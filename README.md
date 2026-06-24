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
| [docs/use-cases.md](docs/use-cases.md) | As-built reference for the implemented domains (gambling, fraud): every indicator and its formula, the rule packs (incl. the corroboration gate), weights, levels, weighting profiles, calibration and the backtest results. |
| [docs/anj-criteria.md](docs/anj-criteria.md) | The ANJ detection algorithm (23 indicators / 4 groups, risk bands, validation, the operator detection gap) and how the `anj()` profile maps to it. |
| [docs/validation-bwin.md](docs/validation-bwin.md) | Validation findings on the real bwin / Transparency Project backtest: label cleaning, the drift-vs-level and corroboration-gate fixes, lead distribution, caveats and next experiments. |
| [docs/domains.md](docs/domains.md) | The new-domain roadmap: event models, indicators, rules, weights, datasets and build order for fraud, match manipulation, insider threat and predictive maintenance. |
| [docs/datasets-mendeley.md](docs/datasets-mendeley.md) | The Mendeley gambling payments dataset (Ghaharian et al. 2023): what it is, the deposit-channel connector + `DeclinedDeposit` indicator wired from it, and why it is a capability exercise, not a validation source (no harm label). |
| [docs/glossary.md](docs/glossary.md) | Acronyms used across the docs (ANJ, RG, AUC, FPR, ROC, ...). |

## Workspace

```
thalweg/
  crates/
    tw-core/         generic event-stream substrate + detection toolkit, no I/O (the IP)
      domain.rs      the plugin contract: Event (account + timestamp), Domain (State/ingest/flush)
      engine.rs      Engine<D>: routes timestamped events per account to domain state
      drift.rs       Page-Hinkley, slow-drift detector (a plain scalar series)
      ema.rs         Ema: a generic one-scalar exponential smoother
      rules.rs       generic rule engine (Rule<K>/RulePack<K>; a future Maloya DSL target)
      config.rs      default score-to-level thresholds
      stats.rs       small numeric helpers domains use (mean, std, slope, ...)
    tw-gambling/     the gambling domain: the reference Domain implementation
      event.rs       canonical betting event model (impl Event; day() derived here)
      money.rs       amounts in minor units (never a float for money)
      features.rs    DailyFeatures: the per-day accumulator (a domain concern)
      indicators.rs  the gambling Indicator set + its math (financial-heavy, cf. ANJ)
      rules.rs       the default rule pack
      assessment.rs  Contribution + Assessment (the explanation object)
      messages.rs    the Message type + graduated prevention messages (content as data)
      domain.rs      Gambling + GamblingState: day bucketing, fold, fusion, scoring
    tw-connectors/   source adapters -> canonical (gambling) event
      synthetic.rs   three deterministic trajectories (recreational, escalation, chasing)
      csv_daily.rs   reads daily aggregates and EXTRAPOLATES them into a stream of
                     timestamped events (deposits, bets placed, wins, losses), totals preserved
    rg-backtest/     binary: replay + detection lead (Engine<Gambling>)
```

## Run

```
cargo run -p rg-backtest      # demonstration on the three trajectories
cargo test                    # core tests
```

Expected output: recreational with no actionable signal, chasing flagged ~12 days
before the incident, escalation ~29 days before, each with its explanation and message.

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

- `rg-service`: the core behind an API / stream consumer, deployed at the operator (data
  residency), feeding its compliance case management.
- `tw-wasm`: the same core compiled to WASM for the on-device player app, running on the
  player's GDPR export, with raw data never leaving the machine.

## Caveats

Synthetic data by default: it validates the logic, not the clinical relevance. The
weights, thresholds and messages belong to addiction science and public health and must
be validated before any real use. A detector with no human handoff does harm to this
population: every strong signal must open a door to real help.
