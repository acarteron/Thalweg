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
    /// The steps between the contributions and `score`, so the explanation adds up (see
    /// [`tw_core::Fused`]): `base` is the sum of the contributions (in `0..=1`), `bonus` the rule
    /// bonus actually applied (capped), `smoothed` the EMA of `base * 100 + bonus`, and `factor`
    /// the post-smoothing multiplier (the corroboration gate or the pack's `dampen`, 1.0 if none),
    /// so `score = smoothed * factor` within the `0..=100` clamp. Without these a reader holding
    /// the contributions could not get to the score: the smoothing and the gate were invisible.
    pub base: f64,
    pub bonus: f64,
    pub smoothed: f64,
    pub factor: f64,
    /// Some step did not add up exactly: the bonus was capped, a clamp intervened, or a non-finite
    /// input was dropped.
    pub clipped: bool,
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
    /// Whether the exposure band has held at/above actionable for the required run of consecutive
    /// active days (the SUSTAINED exposure alert, the same condition behind `first_exposure_day`).
    pub exposure_sustained: bool,
    /// The account has self-excluded (on this day or earlier). Scores and levels are still
    /// computed and reported; only the player-facing message changes (see `message`), so a host
    /// can suppress prevention messaging while keeping the risk data.
    pub self_excluded: bool,
    /// The player-facing message: the drift level's message, or
    /// [`crate::messages::SELF_EXCLUDED`] once the account has self-excluded.
    pub message: Message,
    /// The exposure channel's message, when the exposure level warrants one (None at level 0:
    /// the drift channel's message already carries the never-an-all-clear baseline; None as
    /// well once the account has self-excluded).
    pub exposure_message: Option<Message>,
    /// Days without any event, closed in the same call AFTER this one, in day order: the gap
    /// between this day and the event that closed it. The domain pads such days as zero-activity
    /// days so every window advances one entry per calendar day; each is scored exactly as an
    /// explicit empty day would be, and is reported here rather than dropped, so that a day the
    /// state names (`first_flag_day` can be one) is a day the output shows. Empty on a day that
    /// is followed directly by activity, and on the padded days themselves. [`Self::days`] and
    /// [`Self::into_days`] read this day and its gap as one series.
    pub gap_days: Vec<Assessment>,
}

impl Assessment {
    /// This day, then the empty days closed after it in the same call ([`Self::gap_days`]), in day
    /// order: one assessment per calendar day.
    pub fn days(&self) -> impl Iterator<Item = &Assessment> {
        std::iter::once(self).chain(self.gap_days.iter())
    }

    /// Owned [`Self::days`]: this day, then its gap, each with an empty `gap_days`.
    pub fn into_days(mut self) -> Vec<Assessment> {
        let gap = std::mem::take(&mut self.gap_days);
        let mut out = Vec::with_capacity(1 + gap.len());
        out.push(self);
        out.extend(gap);
        out
    }

    /// Contributions sorted by their weight in the score, for the explanatory display.
    pub fn top_contributions(&self) -> Vec<Contribution> {
        let mut c = self.contributions.clone();
        c.sort_by(|a, b| b.contribution.partial_cmp(&a.contribution).unwrap());
        c
    }

    /// The stronger of the two channels' INSTANTANEOUS scores, for display. It does not apply the
    /// exposure sustain requirement, so it is not the alert decision: use [`Self::alert_level`].
    pub fn alert_score(&self) -> f64 {
        self.score.max(self.exposure)
    }

    /// The combined ALERT level, the operational "did anything fire" band. It is consistent with
    /// `first_alert_day`: it reaches actionable (>= 2) exactly when the drift level does or the
    /// exposure alert is SUSTAINED. A not-yet-sustained exposure band counts at most as "watch"
    /// (1), since a single heavy day is not chronic exposure. `level` and `exposure_level` stay
    /// the instantaneous per-channel bands.
    pub fn alert_level(&self) -> u8 {
        let exposure = if self.exposure_sustained {
            self.exposure_level
        } else {
            self.exposure_level.min(1)
        };
        self.level.max(exposure)
    }
}
