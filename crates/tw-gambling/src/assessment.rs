//! The explanation object the gambling domain emits: a score, its level, the per-indicator
//! contributions, the fired rule triggers, the drift signal and the message. Explainability
//! is a first-class output. This is a domain artifact; the core only passes it through.

use crate::indicators::Indicator;
use crate::messages::Message;
use tw_core::RuleTrigger;

#[derive(Clone, Copy, Debug)]
pub struct Contribution {
    pub indicator: Indicator,
    pub value: f64,
    pub weight: f64,
    pub contribution: f64,
    pub financial: bool,
    pub reason: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub struct Assessment {
    pub account: String,
    pub day: i64,
    /// The DRIFT channel: the trajectory-led fused score (worsening vs the account's own norm).
    pub score: f64,
    /// Banded drift score (0 none .. 3 strong).
    pub level: u8,
    /// The EXPOSURE channel: a separate, absolute-level read of sustained heavy/broad/irregular
    /// play (see `indicators::compute_exposure`). It does NOT feed `score`; it is surfaced
    /// alongside it as a distinct, labeled signal so the sustained-exposure population is made
    /// explicit rather than damped out of the drift score or smuggled into it.
    pub exposure: f64,
    /// Banded exposure score (0 none .. 3 strong), using the same level thresholds.
    pub exposure_level: u8,
    pub contributions: Vec<Contribution>,
    pub triggers: Vec<RuleTrigger<Indicator>>,
    /// Ids of the DSL rules that fired on this day, in pack order. Empty on the hand-written
    /// path, which reports through `triggers` instead.
    pub dsl_fired: Vec<String>,
    pub drift_day: Option<i64>,
    pub message: Message,
    /// The exposure channel's message, when the exposure level warrants one (None at level 0:
    /// the drift channel's message already carries the never-an-all-clear baseline).
    pub exposure_message: Option<Message>,
}

impl Assessment {
    /// Contributions sorted by their weight in the score, for the explanatory display.
    pub fn top_contributions(&self) -> Vec<Contribution> {
        let mut c = self.contributions.clone();
        c.sort_by(|a, b| b.contribution.partial_cmp(&a.contribution).unwrap());
        c
    }

    /// The combined ALERT score: the stronger of the two channels. The operational "did anything
    /// fire" number, while `score` (drift) and `exposure` stay separately legible.
    pub fn alert_score(&self) -> f64 {
        self.score.max(self.exposure)
    }

    /// The combined alert level: the higher band of the two channels.
    pub fn alert_level(&self) -> u8 {
        self.level.max(self.exposure_level)
    }
}
