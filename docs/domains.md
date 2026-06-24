# Domain roadmap: one core, many domains

This document is the design record for extending thalweg beyond the gambling reference
domain. It carries the decisions from the design session into IDE work. Gambling
(`tw-gambling`) is the implemented reference; the four domains below are planned, in the
priority order agreed on 2026-06-15.

All five share the same contract (`tw_core::Domain` + `tw_core::Event`) and the same
scoring shape (a `0..=1` indicator vector, weighted into a base score, plus a capped rule
bonus, smoothed by an EMA, banded into a level). **No `tw-core` change is required for any
of them**; demonstrating that is part of the point.

## The shared template

Each domain is a crate `rg-<domain>` mirroring `tw-gambling`'s file layout, plus
connector(s). Per domain you define:

1. Subject key (`Event::account`) - the per-state partition.
2. Bucketing - how the timestamped stream folds (gambling = per day; others vary).
3. Event model - an `EventKind` enum including a ground-truth event (the `RgIntervention`
   analog) for backtest lead-time.
4. Feature accumulator - the per-bucket (or rolling-window) struct.
5. Indicator enum + `compute()` producing `0..=1` values, baseline-relative where possible.
6. Drift series - the one scalar fed to `PageHinkley`.
7. RulePack - acute thresholds to named triggers + bonuses.
8. Weights - evidence-directed, sum 1.0, flagged uncalibrated.
9. Connector + backtest metric.

Reusable core primitives: `PageHinkley`, `Ema`, `RulePack<K>`, `level_of`, `Engine<D>`,
`tw_core::stats`, and `tw_core::fuse<K>` (the shared scoring kernel: weighted base + capped
rule bonus, EMA-smoothed, level-banded). A domain computes its keyed `0..=1` values, calls
`fuse`, then maps each generic `Part<K>` into its own `Contribution`.

### Prep refactor (done with domain #1)

`mean/std_dev/slope/clamp01/last_k` moved from `tw-gambling/stats.rs` into
`tw_core::stats`. It is domain-agnostic numeric math and belongs in the core's detection
toolkit so every domain shares it instead of duplicating it.

## Priority order (agreed 2026-06-15)

| Priority | Domain | Was | Rationale |
|----------|--------|-----|-----------|
| 1 | Payment fraud | #3 | Operator-relevant, well-labelled, stress-tests the core (per-transaction) |
| 2 | Match manipulation | #4 | Operator-relevant (integrity), but sparse labels |
| 3 | Insider threat / UEBA | #2 | Structural twin of gambling, labelled (CERT) |
| 4 | Predictive maintenance | #1 | Strongest genericity proof, but least in-house relevance |

---

## 1. Payment fraud (IEEE-CIS / PaySim / ULB)

Stretches the contract the most, by design: `ingest` returns `Some` on **every
transaction** (real-time scoring), and state holds a **rolling window** instead of day
buckets. This confirms immediately that the core is not day-bound and needs no change.

- Subject: card / account id. Bucket: per transaction, with a rolling-N deque in state.
- Events: `Transaction { amount, merchant, country, channel, device }`, ground truth
  `FraudLabel`.
- Indicators: `AmountZScore` (vs card baseline), `Velocity` (count in last window),
  `GeoVelocity` (impossible travel), `MerchantNovelty`, `DeviceNovelty`, `CardTesting`
  (burst of micro-amounts), `OddHour` (transaction at an hour this card rarely uses - a
  point-in-time signal; on Sparkov fraud concentrates ~25x in a 22h-03h window).
- Drift series: per-card amount / anomaly rate (PH catches account-takeover ramps;
  secondary, since fraud is more often a sharp spike).
- Rules: `velocity_burst`, `impossible_travel`, `amount_anomaly`, `card_testing`.
- Weights (uncalibrated): lead `AmountZScore` + `GeoVelocity` + `Velocity`.
- Data/metric: ULB (~0.17% positives) and IEEE-CIS are labelled; PaySim is synthetic.
  Heavy class imbalance, so report precision/recall at a fixed FPR budget (as gambling
  does at FPR <= 5%).
- Guardrail: blocking a legitimate payment harms the customer; explainability is needed
  for adverse-action / dispute. Output feeds step-up auth or review, not a silent block.

### Status (runs on real data)

- **Sparkov `fraudTrain`** (`parse_sparkov`) is the working dataset: ~1k real repeat
  cardholders x ~1k transactions, 6,006 fraud. The per-card baseline forms, so the
  behavioural indicators fire. **PaySim does not fit**: 99% of its accounts appear once, so
  no baseline forms and it detects ~nothing; its real signal is in balance deltas this event
  model omits. Both connectors exist; evaluate on Sparkov.
- Evaluation is **transaction-level** (one prediction per transaction), not subject-level.
- `--calibrate` does a **card-split** (no-leakage) train/test calibration of EMA alpha +
  weights + decision threshold, maximising recall at FPR <= 5%. On Sparkov it generalises:
  held-out test recall ~0.74 (~train 0.73) at FPR ~0.05. Precision stays ~0.07 there - the
  inherent low-base-rate wall (0.57% fraud), not a defect.
- The `OddHour` per-transaction feature gives a **usable precision-first operating point**
  at the actionable level (score >= 45): precision ~0.52, recall ~0.23, FPR ~0.001 (was
  ~0.00 recall before). Lesson: for fraud the precision-first point is what matters, so
  maximising recall@FPR5% is the wrong calibration objective - a precision-first or
  cost-weighted objective would fit better. Next levers: a real geo-distance feature
  (haversine on lat/long, deferred earlier) and a real labelled dataset.
- **Sparkov is SIMULATED**: calibrated weights fit the simulator, not real fraud. The weights
  remain evidence-directed defaults pending a real proxy label. ULB / IEEE-CIS (real, Kaggle
  auth) are the next targets.

## 2. Match manipulation (public odds)

Subject is an event with a lifecycle, not a person; `flush` at the match result is natural.

- Subject: `matchid` (or `matchid:market`). Bucket: per odds-update tick or time slice
  toward kickoff.
- Events: `OddsQuote { bookmaker, selection, decimal_odds }`, optional exchange `Volume`,
  ground truth `MatchResult { outcome }`.
- Indicators: `OddsDrift` (sustained one-directional steam move), `ConsensusDivergence`
  (one book off the cross-book consensus), `LateMove` (movement in the final pre-kickoff
  window), `OverroundCollapse`, `ImpliedProbVolatility`.
- Drift series: implied probability of the suspect selection (overround-adjusted).
- Rules: `steam_move`, `book_outlier`, `late_plunge`.
- Weights (uncalibrated): lead `ConsensusDivergence` + `LateMove` + `OddsDrift`.
- Data/metric: football-data.co.uk closing odds, Oddsportal movement. Label scarcity is
  the real problem (confirmed fixes are rare and unlabelled), so frame as
  semi-supervised / anomaly detection, not supervised.
- Guardrail: the most legally sensitive. A flag means "anomalous market behaviour
  warranting integrity review", never "fixed"; high false-positive cost; mandatory human
  review.

## 3. Insider threat / UEBA (CMU CERT v6.2)

Closest twin to gambling: per-user, day-bucketed, baseline-relative, and labelled.

- Subject: user id. Bucket: per day.
- Events: `Logon { pc, after_hours }`, `Device { usb, file_count }`, `FileAccess
  { to_removable }`, `Email { external, size }`, `Http { category, upload_bytes }`,
  `RoleChange/Termination`, ground truth `InsiderIncident`.
- Indicators (deviation from the user's own baseline): `DataExfilVolume`,
  `AfterHoursDrift`, `UsbActivity`, `AccessBreadth`, `OffboardingProximity`,
  `LogonAnomaly`.
- Drift series: composite daily egress / anomaly score (PH catches the slow build-up).
- Rules: `mass_exfil`, `after_hours_spike`, combined `pre_departure_exfil`.
- Weights (uncalibrated): lead `DataExfilVolume` + `OffboardingProximity` +
  `AfterHoursDrift`. CERT's labelled scenario users allow real calibration.
- Guardrail: employee surveillance. Per-user baseline (not peer-shaming), human (security
  + HR) review, "only the signal leaves" maps to privacy-by-design.

## 4. Predictive maintenance (NASA IMS bearings / C-MAPSS)

Strongest genericity proof: subject is not a person, bucket is not a day. DSP lives in the
connector so the domain stays light and the core stays I/O-free.

- Subject: a bearing / engine unit. Bucket: one cycle / snapshot.
- Events: `Snapshot { rms, kurtosis, peak_to_peak, crest_factor, skewness }`, ground truth
  `Failure { mode }`.
- Indicators: `RmsDrift`, `Kurtosis` (impulsive spalling, baseline ~3), `CrestFactor`
  (early warning then collapses), `Skewness`, `BaselineDeviation` (RMS vs healthy first-N
  cycles).
- Drift series: RMS / health index (PH change point = incipient-fault onset).
- Rules: `kurtosis_impulsive`, `rms_drift_established`, `crest_early_warning`.
- Weights (uncalibrated): lead `RmsDrift` + `Kurtosis`.
- Data/metric: IMS (3 run-to-failure tests x 4 bearings), C-MAPSS (FD001-004 with RUL).
  Metrics: median lead time to failure, RUL error.
- Guardrail: a false negative is a catastrophic mechanical failure; the "never under-warn"
  stance maps to safety-critical conservatism.

## Later, shared lifts (not yet)

- The shared scoring loop has been lifted into `tw_core::fuse<K>` (done, with gambling +
  fraud). The full `Assessment` / `Contribution` stay domain-local: they diverge
  (gambling's carries `financial`, fraud's carries `tx_index`, the message types differ).
  Revisit only if three or more domains converge on an identical assessment shape.
- `rg-backtest` generalizes to be domain-parametric, or one small backtest binary per
  domain.
- `tw-connectors` is now multi-domain: `EventSource` is generic over its `Event` type, so
  gambling sources yield `PlayerEvent`s and fraud sources yield `Transaction`s. The real
  fraud sources are `PaySimSource` (model-fitting: per-account log with amount + label) and
  `UlbSource` (caveated: ULB has no entity key, so it collapses onto one pseudo-card; use
  PaySim for real evaluation). A domain's deterministic demo source still lives in its own
  crate (see `tw-fraud::synthetic`).
