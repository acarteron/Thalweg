# Glossary of acronyms

Terms used across the thalweg docs ([use-cases.md](use-cases.md),
[anj-criteria.md](anj-criteria.md), [validation-bwin.md](validation-bwin.md),
[domains.md](domains.md)).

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
  commercial Mindway GameScanner cited in use-cases.md.
- **WASM** - WebAssembly. The compile target for the on-device / player surface.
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
- **EMA** - Exponential Moving Average. The per-day score smoother (`ema_alpha`).
- **CV** - Coefficient of Variation = std / mean. The basis of the Variability indicator.
- **RF** / **ANN** - Random Forest / Artificial Neural Network. The supervised baselines the
  literature comparison cites.
