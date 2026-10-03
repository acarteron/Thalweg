# ANJ detection criteria

Reference for the French regulator's at-risk-player detection algorithm, and how thalweg's
`anj()` profile aligns with it. This is the basis for the regulator-alignment profile
([GamblingConfig::anj()](../crates/tw-gambling/src/domain.rs)); the as-built indicator/rule
detail for both profiles, with the validation figures, lives in the private studies repo, not here
(this repo ships mechanism, not numbers).

Acronyms used here (and across the docs) are defined in the [glossary](glossary.md).

## What the ANJ published

The Autorite Nationale des Jeux (ANJ), the French gambling regulator, presented in 2024-25 a
**detection algorithm for excessive players** and published headline results in May 2026. The
salient, citable facts:

- **23 indicators**, computed over a rolling **six-month window**.
- A **heuristic, explainable scoring** method, explicitly NOT opaque machine learning: the ANJ
  describes it as "un systeme de score base sur des criteres explicables, identifiables et
  contestables" (a score based on explainable, identifiable and contestable criteria). This is
  the same design stance as thalweg (explainability is a first-class output).
- **Financial movements account for about two-thirds of the final score** (frequent deposits,
  rapid losses).
- **Self-exclusion use is called a very strong indicator** that a player has hit difficulty;
  use, circumvention or deactivation of deposit/betting limits is another family.
- **Four risk bands** mapping onto thalweg's four levels:

  | ANJ band                                | thalweg level |
  |-----------------------------------------|-----------------|
  | Recreational (recreatif)                | 0 (no signal)   |
  | Moderately at-risk (a risque modere)    | 1 (watch)       |
  | Excessive (excessif)                    | 2 (moderate)    |
  | Manifestly excessive (manifestement excessif) | 3 (strong) |

- **Validated by a scientific committee** and measured against the **ICJE** (the French-language
  Canadian Problem Gambling Index, a recognised problem-gambling questionnaire).
- **The detection gap thalweg targets, quantified by the ANJ itself:** the algorithm flagged
  **600,000+ excessive players (~8.7% of account holders)**, whereas operators had identified only
  **~90,000**. Excessive players generate ~60% of GGR (about EUR 1.2bn). The regulator's standing
  complaint is that operators detect too few players, too late.

## The four indicator groups (project working model)

The ANJ publishes the 2/3 financial split and the indicator GROUPS, but **not a per-indicator
list with weights**. Secondary reporting even varies on the family count (press summaries cite
three to five families). thalweg therefore works to a four-group model, which is the most
complete reading and the one the `anj()` profile is built against:

1. **Financial movements** (~2/3 of the score): frequent deposits, rapid/large losses.
2. **Gaming moderators**: use, circumvention or deactivation of deposit/betting limits.
3. **Gaming activity and frequency**: how much and how often the account plays.
4. **Player history**: self-exclusion history and prior RG contact (a strong difficulty signal).

CAVEAT (carried from CLAUDE.md and the code comments): because the ANJ does not publish a weight
vector, **every within-group number in the `anj()` profile is an evidence-directed engineering
allocation, not an ANJ-published value.** Do not present the `anj()` weights as "the ANJ
algorithm"; present them as "an ANJ-aligned shape". Validate before any real use.

## Mapping to thalweg indicators

How the eight thalweg indicators ([indicators.rs](../crates/tw-gambling/src/indicators.rs))
cover the four ANJ groups, and the weights the `anj()` profile assigns:

| ANJ group                    | thalweg indicator(s)                | `anj()` weight |
|------------------------------|---------------------------------------|---------------:|
| Financial movements (~2/3)   | Losses 0.30 + Deposits 0.30           | 0.60           |
| Gaming moderators            | Moderator (limit tightening)          | part of 0.15   |
| Player history               | Moderator (self-exclusion)            | part of 0.15   |
| Gaming activity & frequency  | Intensity 0.06 + Frequency 0.06 + Drift 0.07 + Variability 0.03 + MultiProduct 0.03 | 0.25 |

(The `Moderator` indicator, idx 7, deliberately spans both the "gaming moderators" and "player
history" groups: limit changes and self-exclusion are the two ANJ signals it fuses.)

**Coverage gap and the bwin caveat.** The `Moderator` indicator closed the ANJ group coverage
(2026-06-15), but it is **inert on the bwin / Transparency Project data**: the moderation and
self-exclusion events there live in the same RG-information file that defines the ground-truth
label, so feeding them as inputs would leak the label. Likewise the bwin betting table carries
**no deposit data**, so the heaviest-weighted `Deposits` indicator is inert there too. The net
effect is that the ANJ financial-led profile is **hamstrung on bwin** (it leans on absent
signals) and underperforms the behavioural profile; calibration from the ANJ seed pulls financial
weight back toward ~0.40. The `anj()` profile is kept for **regulator alignment** and for data
sources that DO carry deposit movements and a moderation stream. The numbers are in the private
studies repo.

## How thalweg's stance compares

| Dimension            | ANJ algorithm                          | thalweg                                  |
|----------------------|----------------------------------------|--------------------------------------------|
| Method               | Heuristic, explainable score           | Explainable rules + per-individual drift   |
| Window               | Fixed 6-month                          | Rolling per-account baseline (no fixed window) |
| Financial weight     | ~2/3 of the score                      | `anj()` ~0.60; `behavioural()` (default) ~0.40 |
| Risk bands           | 4 (recreational..manifestly excessive) | 4 levels (0..3)                            |
| Validation           | Scientific committee vs ICJE           | Backtested on bwin vs RG-intervention label (not yet clinically validated) |
| Who it is for        | The regulator (population oversight)   | The operator (close its own detection gap) |

The market position is deliberate: thalweg helps the operator close the detection gap the ANJ
exposed, rather than auditing operators (which is the regulator's place).

## Sources

- AFP via TradingView: [Jeux d'argent: l'ANJ devoile un algorithme pour mieux detecter les joueurs excessifs](https://fr.tradingview.com/news/afp:650bf102c5d9e:0/)
- Gambling Insider: [Jeu excessif: l'ANJ pointe 600 000 joueurs a risque](https://www.gamblinginsider.com/fr/actualites/103883/jeu-excessif-anj-600-000-joueurs-a-risque)
- CasinoBeats: [Un algorithme ANJ identifie plus de 600 000 joueurs excessifs en 2026](https://casinobeats.com/fr/2026/05/18/jeux-dargent-600-000-joueurs-excessifs-en-2026/)
- ANJ: [Identification et accompagnement des joueurs excessifs ou pathologiques (guide)](https://anj.fr/sites/default/files/2024-01/Guide%20accompagnement%20jeu%20en%20ligne.pdf)

## Glossary

Acronyms used here (ANJ, ICJE, GGR, AUC, FPR, ...) are defined in the shared
[glossary](glossary.md).
