//! The explanation object the fraud domain emits, once per transaction: a score, its
//! level, the per-indicator contributions, the fired rule triggers, the drift signal and
//! the action message. Explainability is a first-class output (a blocked or stepped-up
//! payment must be justifiable for adverse-action and dispute handling).

use crate::indicators::Indicator;
use crate::messages::Message;
use tw_core::RuleTrigger;

#[derive(Clone, Copy, Debug)]
pub struct Contribution {
    pub indicator: Indicator,
    pub value: f64,
    pub weight: f64,
    pub contribution: f64,
    pub reason: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub struct Assessment {
    pub card: String,
    /// Transaction timestamp (epoch seconds) this assessment scored.
    pub ts: i64,
    /// 0-based index of the transaction within the card's stream.
    pub tx_index: u64,
    pub score: f64,
    pub level: u8,
    /// The steps between the contributions and `score`, so the explanation adds up (see
    /// [`tw_core::Fused`]): `base` is the sum of the contributions (in `0..=1`), `bonus` the rule
    /// bonus actually applied (capped), `smoothed` the EMA of `base * 100 + bonus`, and `factor`
    /// the post-smoothing multiplier (the pack's `dampen`, 1.0 if none), so `score = smoothed *
    /// factor` within the `0..=100` clamp. A disputed decision has to be reconstructible from the
    /// record, which the contributions alone did not allow.
    pub base: f64,
    pub bonus: f64,
    pub smoothed: f64,
    pub factor: f64,
    /// Some step did not add up exactly: the bonus was capped, a clamp intervened, or a non-finite
    /// input was dropped.
    pub clipped: bool,
    pub contributions: Vec<Contribution>,
    pub triggers: Vec<RuleTrigger<Indicator>>,
    /// Ids of the DSL rules that fired on this transaction, in pack order. Empty on the
    /// hand-written path, which reports through `triggers` instead.
    pub dsl_fired: Vec<String>,
    /// The tx index at which the drift detector last signalled, if any.
    pub drift_signal: Option<i64>,
    pub message: Message,
}

impl Assessment {
    /// Contributions sorted by their weight in the score, for the explanatory display.
    pub fn top_contributions(&self) -> Vec<Contribution> {
        let mut c = self.contributions.clone();
        c.sort_by(|a, b| b.contribution.partial_cmp(&a.contribution).unwrap());
        c
    }
}
