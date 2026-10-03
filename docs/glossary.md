# Glossary

Terms and acronyms used across the thalweg docs ([analysis.md](analysis.md),
[anj-criteria.md](anj-criteria.md), [domains.md](domains.md), [entities.md](entities.md),
[rules-dsl.md](rules-dsl.md)).

## The core

- **Subject** (or **account**) - the unit the engine keeps a separate series and state for: a
  player, a card, a patrol, an enemy squad. Rules only ever see one subject.
- **Domain** - what is plugged into the core for one subject area: a `Domain` implementation in
  Rust (`tw-gambling`, `tw-fraud`) or a `.domain` text run by the generic marker domain
  (`tw-markers`).
- **Marker** - one maintained value of a subject (raw, smoothed or drift-tracked), the only thing
  a rule tests. A **slot** is a marker's index in the value array a host pushes every tick.
- **Kind**, **entity**, **selector** - a kind is a template of markers (a `pilot`), an entity a
  static member of that kind in the subject (`p1`), a selector the way a rule addresses them
  (`pilot(any where state is flying) hull below 0.35`). See [entities.md](entities.md).
- **Pack** - a `.rules` file compiled against a domain: the thresholds and the decisions.
- **DSL** - Domain-Specific Language, here the `.rules` language and the `.domain` declaration.
- **Timebase** - the unit of the axis a host stamps its ticks with: seconds, milliseconds, or
  `units` for an axis that is not time (cycles, turns).
- **Half-life** - the time for an old value's weight to halve in a smoothing declared on the
  time axis (`smoothed with half-life 2 seconds`), so the push cadence is not part of the tuning.
- **EMA** - Exponential Moving Average. The smoother behind every `smoothed by` marker, every
  half-life, and the fused score (`ema_alpha` per day in the gambling domain).
- **Page-Hinkley** - the drift detector: a cumulative-sum test that signals an upward regime
  break in one scalar series, re-baselining after a signal by default.
- **Allen's interval algebra** - the relations between intervals (`during`, `overlapping`,
  `precedes`, ...) the temporal layer of the rules language is modelled on.
- **CEP** - Complex Event Processing, the family of engines (Esper, Flink CEP, Siddhi) that match
  patterns over event streams; compared in [analysis.md](analysis.md).
- **C ABI** - the C interface of `tw-ffi` (`tw_thalweg.h`) through which a C or C++ host, such
  as an Unreal game, declares a domain and pushes ticks.
- **WASM** - WebAssembly. The compile target for the on-device / player surface (`tw-wasm`).
- **Maloya** - the thesis whose entity and event model the rules language restores.

## Regulatory / domain

- **ANJ** - Autorite Nationale des Jeux. The French national gambling regulator. Its detection
  algorithm is documented in [anj-criteria.md](anj-criteria.md).
- **RG** - Responsible Gambling. The harm-prevention remit; an "RG intervention" is an operator
  action on a flagged player (the bwin ground-truth label).
- **ICJE** - Indice Canadien du Jeu Excessif. The French-language **CPGI** (Canadian Problem
  Gambling Index), the questionnaire the ANJ validated against.
- **CPGI** - Canadian Problem Gambling Index. See ICJE.
- **GGR** / **PBJ** - Gross Gaming Revenue / Produit Brut des Jeux. Operator revenue (stakes
  minus payouts).
- **FDJ** / **PMU** - La Francaise des Jeux / Pari Mutuel Urbain. The two French monopoly
  operators whose data fed the ANJ model.
- **GDPR** - General Data Protection Regulation. Underpins the player-side "right of access"
  export the player surface would read.
- **GLI** - Gaming Laboratories International. The certification body that validated the
  commercial Mindway GameScanner cited in [analysis.md](analysis.md).
- **UEBA** - User and Entity Behaviour Analytics. The framing of the planned insider-threat
  domain (see [domains.md](domains.md)).

## Evaluation / statistics

- **AUC** / **AUROC** - Area Under the (ROC) Curve. Threshold-free ranking quality, 0.5 = chance,
  1.0 = perfect separation. The project's headline gambling figure is AUC ~0.85.
- **ROC** - Receiver Operating Characteristic. The TPR-vs-FPR curve AUC integrates.
- **TP / FP / FN / TN** - True/False Positive, False/True Negative. The confusion-matrix cells.
- **TPR** - True Positive Rate = recall = TP / (TP + FN). The share of real positives caught.
- **FPR** - False Positive Rate = FP / (FP + TN). The share of controls falsely alerted. The
  operating-point budget used here is FPR <= 5%.
- **Precision** - TP / (TP + FP). The share of alerts that are real positives.
- **Recall** - see TPR; also reported as "coverage" in the cleaned-label eval.
- **CV** - Coefficient of Variation = std / mean. The basis of the Variability indicator.
- **RF** / **ANN** - Random Forest / Artificial Neural Network. The supervised baselines the
  literature comparison cites.
