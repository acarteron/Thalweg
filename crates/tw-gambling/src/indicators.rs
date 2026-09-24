//! The gambling indicator set and its computation from the daily history. A gambling
//! concept end to end: the core knows nothing of indicators. Inspired by the ANJ
//! indicator-based approach (financial movements weighted heavily) and by markers from
//! the literature (frequency, intensity, variability, trajectory).

use crate::features::DailyFeatures;
use std::collections::VecDeque;
use tw_core::stats::{clamp01, last_k, mean, slope, std_dev};

/// Calendar days of prior history an account needs before the history-relative indicators
/// (Losses, Intensity, Variability, Drift) and the gated level indicators (Frequency,
/// MultiProduct) are allowed to fire. Below this the per-player norm has not formed, so a
/// heavy- or irregular-from-the-start player would otherwise trip them on day one (a level
/// signal masquerading as a drift): with an empty baseline the Losses z-score reads any 6 EUR
/// loss as a saturated spike, and the Drift regression reads two points as a trend. The
/// absolute acute signals (Deposits, DeclinedDeposit, Moderator) stay ungated: a deposit
/// chase, a declined reload or a self-exclusion means the same on day one as on day ninety,
/// and absolute loss MAGNITUDE is the exposure channel's job. Deposits is NOT baseline-relative yet
/// (a standalone count) and stays ungated: it is inert on the deposit-less bwin data, but on a
/// real deposit-carrying source a chronic big depositor would saturate it as a false trajectory
/// marker, so it needs the same baseline-relative treatment as Intensity/Variability before such
/// a source is wired (see CLAUDE.md Decisions).
const MIN_BASELINE: usize = 14;

/// Reference "heavy" average daily stake (in the source's money units, euros on bwin) at which
/// the exposure channel's absolute-VOLUME term saturates. Uncalibrated and currency/dataset
/// dependent - it defines what "heavy" means in absolute money, so it is the prime calibration
/// target for the exposure channel. The default sits near the bwin daily-turnover ~p90.
const HIGH_DAILY_STAKE: f64 = 1000.0;

/// Withdrawal-to-deposit rate below which the DepositWithdrawalRatio signal starts to rise (a
/// player cashing out roughly once per ten deposits or less reads as money flowing in and
/// staying in). The at-risk payment cluster in Ghaharian et al. 2023 sat near one withdrawal per
/// fifty-plus deposits; healthy cycling sits well above this floor. Uncalibrated, currency-free
/// (a count ratio), and the prime calibration target for the deposit-imbalance signal.
const LOW_WITHDRAWAL_RATE: f64 = 0.1;

/// Deposit attempts an account must make within the imbalance window before the
/// DepositWithdrawalRatio signal is allowed to fire: too few and the ratio is noise (one deposit
/// and no withdrawal is not yet a pattern).
const MIN_DEPOSITS_FOR_RATIO: f64 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indicator {
    Losses,
    Deposits,
    Intensity,
    Drift,
    Frequency,
    Variability,
    MultiProduct,
    Moderator,
    DeclinedDeposit,
    DepositWithdrawalRatio,
}

impl Indicator {
    pub const ALL: [Indicator; 10] = [
        Indicator::Losses,
        Indicator::Deposits,
        Indicator::Intensity,
        Indicator::Drift,
        Indicator::Frequency,
        Indicator::Variability,
        Indicator::MultiProduct,
        Indicator::Moderator,
        Indicator::DeclinedDeposit,
        Indicator::DepositWithdrawalRatio,
    ];

    /// Stable index into the weight table.
    pub fn idx(self) -> usize {
        match self {
            Indicator::Losses => 0,
            Indicator::Deposits => 1,
            Indicator::Intensity => 2,
            Indicator::Drift => 3,
            Indicator::Frequency => 4,
            Indicator::Variability => 5,
            Indicator::MultiProduct => 6,
            Indicator::Moderator => 7,
            Indicator::DeclinedDeposit => 8,
            Indicator::DepositWithdrawalRatio => 9,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Indicator::Losses => "Rapid losses",
            Indicator::Deposits => "Repeated deposits",
            Indicator::Intensity => "Play intensity",
            Indicator::Drift => "Drift (trajectory)",
            Indicator::Frequency => "Frequency",
            Indicator::Variability => "Stake variability",
            Indicator::MultiProduct => "Multi-product",
            Indicator::Moderator => "Moderation-tool use",
            Indicator::DeclinedDeposit => "Declined deposits",
            Indicator::DepositWithdrawalRatio => "Deposit/withdrawal imbalance",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Indicator::Losses => "Today's loss above the account's usual level.",
            Indicator::Deposits => "Repeated deposits over a short period.",
            Indicator::Intensity => "High bet volume and stakes.",
            Indicator::Drift => "Continuously rising loss trend (slow drift).",
            Indicator::Frequency => "More frequent play over the last two weeks.",
            Indicator::Variability => "Stakes more irregular than the account's usual pattern.",
            Indicator::MultiProduct => "Spreading across several gambling products.",
            Indicator::Moderator => "Recent use of moderation tools or self-exclusion.",
            Indicator::DeclinedDeposit => "Repeated declined deposit attempts (funds exhausted).",
            Indicator::DepositWithdrawalRatio => {
                "Money deposited repeatedly with little withdrawn (rarely cashing out)."
            }
        }
    }

    /// True for the financial-movement indicators (ANJ majority weighting). The declined-deposit
    /// and deposit-withdrawal-imbalance signals are financial-movement signals too (a failed
    /// money movement, and the balance of money in vs out).
    pub fn financial(self) -> bool {
        matches!(
            self,
            Indicator::Losses
                | Indicator::Deposits
                | Indicator::DeclinedDeposit
                | Indicator::DepositWithdrawalRatio
        )
    }
}

/// A computed indicator vector: each indicator paired with its `0..=1` value.
#[derive(Clone, Debug, Default)]
pub struct IndicatorVector {
    pub values: Vec<(Indicator, f64)>,
}

impl IndicatorVector {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set(&mut self, ind: Indicator, value: f64) {
        self.values.push((ind, value));
    }
    pub fn get(&self, ind: Indicator) -> f64 {
        self.values
            .iter()
            .find(|(i, _)| *i == ind)
            .map(|(_, v)| *v)
            .unwrap_or(0.0)
    }
}

/// Computes the indicator vector for the last day of the history.
pub fn compute(h: &VecDeque<DailyFeatures>) -> IndicatorVector {
    let mut v = IndicatorVector::new();
    let n = h.len();
    if n == 0 {
        for ind in Indicator::ALL {
            v.set(ind, 0.0);
        }
        return v;
    }
    let cur = h.get(n - 1).unwrap();

    // Per-account baseline: up to 28 prior calendar days (days without play count as zero-
    // activity days: the history holds one entry per calendar day), EXCLUDING the current day. The relative
    // indicators read off it; the gated level indicators only fire once it has formed.
    let start = n.saturating_sub(29);
    let baseline: Vec<&DailyFeatures> = (start..n - 1).filter_map(|i| h.get(i)).collect();
    let established = baseline.len() >= MIN_BASELINE;

    // Losses: today's net loss as a z-score against the account's own recent baseline. 0 before
    // the baseline forms, like Intensity: against an empty baseline (mean 0, std floor 2) any
    // first-day loss of 6 EUR or more would saturate it and fire `acute_loss` on a newcomer.
    let losses = if established {
        let loss_base: Vec<f64> = baseline.iter().map(|d| d.loss).collect();
        let m_loss = mean(&loss_base);
        let s_loss = std_dev(&loss_base, m_loss).max(2.0);
        clamp01((cur.loss - m_loss) / (3.0 * s_loss))
    } else {
        0.0
    };
    v.set(Indicator::Losses, losses);

    let dep7: Vec<f64> = last_k(h, 7).iter().map(|d| d.deposits as f64).collect();
    v.set(
        Indicator::Deposits,
        clamp01(0.6 * (cur.deposits as f64 / 3.0) + 0.4 * (mean(&dep7) / 2.0)),
    );

    // DeclinedDeposit: repeated declined deposit attempts. Two complementary terms over the last
    // 7 days: a sustained COUNT (chasing the play by reloading again and again - the count, not
    // the amount, is what problem gamblers report as the felt loss-of-control signal) and a
    // decline RATE among deposit attempts (declines dominating successes = funds exhausted, the
    // red flag that separated the highest-risk payment cluster in Ghaharian et al. 2023). Ungated
    // like Deposits (a decline is meaningful from day one), and inert (0) on sources that do not
    // record decline status, exactly as Deposits is inert on the deposit-less bwin table. The 5.0
    // count scale and the 50/50 blend are uncalibrated engineering defaults pending a real label.
    let w7 = last_k(h, 7);
    let declined: f64 = w7.iter().map(|d| d.declined_deposits as f64).sum();
    let attempts: f64 = w7
        .iter()
        .map(|d| (d.deposits + d.declined_deposits) as f64)
        .sum();
    let decline_rate = if attempts > 0.0 {
        declined / attempts
    } else {
        0.0
    };
    v.set(
        Indicator::DeclinedDeposit,
        clamp01(0.5 * (declined / 5.0) + 0.5 * decline_rate),
    );

    // DepositWithdrawalRatio: money flowing IN and staying in - repeated deposits with little or
    // nothing withdrawn. The single strongest payment cluster marker in Ghaharian et al. 2023
    // (their at-risk group cashed out ~once per fifty-plus deposits). Over the last 28 days, the
    // withdrawal-to-deposit RATE: a healthy player cycles money (withdraws periodically), an at-
    // risk one rarely does. The signal rises as that rate falls below LOW_WITHDRAWAL_RATE, and is
    // 0 until the account has made MIN_DEPOSITS_FOR_RATIO deposits in the window (too few and the
    // ratio is noise). An ABSOLUTE pattern, like the source paper's cluster property, so it is a
    // LEVEL marker (it corroborates rather than fires alone - see is_trajectory in domain.rs); a
    // baseline-relative RISE version is a future refinement, deferred like the others. Inert (0)
    // unless the account's source is known to carry withdrawal data (`withdrawals_known`): on a
    // deposit-carrying aggregate without a withdrawal column the count is 0 by absence, not by
    // behaviour, and would otherwise saturate the ratio after a handful of deposits.
    // Uncalibrated defaults.
    let w28 = last_k(h, 28);
    let dep28: f64 = w28.iter().map(|d| d.deposits as f64).sum();
    let wd28: f64 = w28.iter().map(|d| d.withdrawals as f64).sum();
    let dw_ratio = if cur.withdrawals_known && dep28 >= MIN_DEPOSITS_FOR_RATIO {
        let withdrawal_rate = wd28 / dep28;
        clamp01((LOW_WITHDRAWAL_RATE - withdrawal_rate) / LOW_WITHDRAWAL_RATE)
    } else {
        0.0
    };
    v.set(Indicator::DepositWithdrawalRatio, dw_ratio);

    // Intensity: playing HARDER THAN THE ACCOUNT'S OWN NORM, not absolute volume. A z-score of
    // today's stake and bet count against the baseline, so a consistently heavy player (high
    // norm) reads low and only a rise above their own history lights it. 0 before the baseline
    // forms, which is what stops a big-from-day-one player from tripping it as a false "drift".
    let intensity = if established {
        let stake_base: Vec<f64> = baseline.iter().map(|d| d.stake).collect();
        let bets_base: Vec<f64> = baseline.iter().map(|d| d.bets as f64).collect();
        let (m_stake, m_bets) = (mean(&stake_base), mean(&bets_base));
        let s_stake = std_dev(&stake_base, m_stake).max(5.0);
        let s_bets = std_dev(&bets_base, m_bets).max(1.0);
        clamp01(
            0.5 * ((cur.stake - m_stake) / (3.0 * s_stake))
                + 0.5 * ((cur.bets as f64 - m_bets) / (3.0 * s_bets)),
        )
    } else {
        0.0
    };
    v.set(Indicator::Intensity, intensity);

    // Drift: the loss trend over the last 21 days. Gated like Losses: on a handful of points the
    // regression slope is the day-to-day difference, so a 0 -> 10 -> 20 EUR start reads as a
    // saturated "slow drift" on day three.
    let drift = if established {
        let loss21: Vec<f64> = last_k(h, 21).iter().map(|d| d.loss).collect();
        clamp01(slope(&loss21) / 3.0)
    } else {
        0.0
    };
    v.set(Indicator::Drift, drift);

    // Frequency and MultiProduct are level signals (a regular, broad player saturates them
    // regardless of any change), so they stay 0 until the baseline forms: they may not carry
    // an early alert on their own, only corroborate one once there is enough history.
    let w14 = last_k(h, 14);
    let active = w14.iter().filter(|d| d.stake > 0.0).count() as f64;
    let freq = if established {
        clamp01(((active / 14.0) - 0.3) / 0.6)
    } else {
        0.0
    };
    v.set(Indicator::Frequency, freq);

    // Variability: a RISE in stake irregularity above the account's OWN historical irregularity,
    // not an absolute coefficient of variation. The recent CV (stakes of the active days among the
    // last 14 calendar days) minus the baseline CV (active days before that window, looking back
    // up to ~90 days);
    // only an INCREASE lights it, so a chronically irregular-but-stable player reads ~0. This
    // makes it a genuine baseline-relative trajectory marker (the same treatment as Intensity),
    // which is what justifies both its heavy weight (variance-in-bet is the single most
    // predictive feature, Finkenwirth 2021) AND its place in the trajectory set rather than the
    // level set. Gated to 0 until a baseline of irregularity has formed. The 0.6 delta scale is
    // an uncalibrated engineering default (CV deltas run smaller than absolute CVs).
    let cv_of = |xs: &[f64]| -> f64 {
        let m = mean(xs);
        if m > 0.0 { std_dev(xs, m) / m } else { 0.0 }
    };
    let recent_stakes: Vec<f64> = w14
        .iter()
        .filter(|d| d.stake > 0.0)
        .map(|d| d.stake)
        .collect();
    let var_base_start = n.saturating_sub(14 + 90);
    let base_stakes: Vec<f64> = (var_base_start..n.saturating_sub(14))
        .filter_map(|i| h.get(i))
        .filter(|d| d.stake > 0.0)
        .map(|d| d.stake)
        .collect();
    let variability = if base_stakes.len() >= MIN_BASELINE {
        clamp01((cv_of(&recent_stakes) - cv_of(&base_stakes)) / 0.6)
    } else {
        0.0
    };
    v.set(Indicator::Variability, variability);

    let mp = w14.iter().map(|d| d.products).max().unwrap_or(0) as f64;
    let multi = if established {
        clamp01((mp - 1.0) / 3.0)
    } else {
        0.0
    };
    v.set(Indicator::MultiProduct, multi);

    // Moderator: recent use of moderation tools / self-exclusion (an ANJ "gaming moderators"
    // and "player history" signal). Two or more such actions in the last 28 days saturate it.
    // Inert on sources that do not carry moderation events (e.g. pre-aggregated public data).
    let mod28: f64 = last_k(h, 28).iter().map(|d| d.moderator as f64).sum();
    v.set(Indicator::Moderator, clamp01(mod28 / 2.0));

    v
}

/// The chronic-EXPOSURE read: a single 0..1 score from the ABSOLUTE, fixed-threshold level
/// signals (sustained heavy / broad / irregular play). This is the deliberate complement of the
/// baseline-relative drift indicators: where the drift channel asks "is this account WORSENING
/// against its own norm", exposure asks "is this account playing HEAVILY, in absolute terms,
/// and sustained". A steady heavy player saturates it without any worsening - which is the
/// point. It gives the sustained-exposure population (the ANJ's ~60%-of-PBJ target, see
/// docs/anj-criteria.md) its OWN labeled channel, instead of either leaking absolute level into
/// the drift score (where it used to be a level marker carried at trajectory weight) or being
/// silently damped out of it by the corroboration gate. UNGATED on purpose: a heavy-from-day-one
/// player should surface here at once - it makes no drift claim, only a level statement.
pub fn compute_exposure(h: &VecDeque<DailyFeatures>) -> f64 {
    let w14 = last_k(h, 14);
    if w14.is_empty() {
        return 0.0;
    }
    let stakes: Vec<f64> = w14
        .iter()
        .filter(|d| d.stake > 0.0)
        .map(|d| d.stake)
        .collect();
    // Absolute play VOLUME: the average money staked per active day, against a fixed reference.
    // This is the MAGNITUDE axis chronic exposure needs and the others miss: a steady high-roller
    // (large but stable stakes, one product) reads low on irregularity/breadth, and low on the
    // drift channel too (relative Intensity is a z-score vs his own high norm), so without this
    // term he is invisible to both channels. HIGH_DAILY_STAKE is uncalibrated and necessarily
    // currency/dataset dependent (it sets what "heavy" means in absolute money): the prime
    // calibration target. The ~1000 EUR/day default sits near the bwin daily-turnover p90.
    let volume = clamp01(mean(&stakes) / HIGH_DAILY_STAKE);
    // Absolute play frequency over the window (share of days active).
    let active = w14.iter().filter(|d| d.stake > 0.0).count() as f64;
    let freq = clamp01(((active / 14.0) - 0.3) / 0.6);
    // Absolute stake irregularity: the fixed-threshold CV the drift Variability no longer uses.
    let ms = mean(&stakes);
    let var = if ms > 0.0 {
        clamp01((std_dev(&stakes, ms) / ms - 0.3) / 0.9)
    } else {
        0.0
    };
    // Absolute product breadth.
    let mp = w14.iter().map(|d| d.products).max().unwrap_or(0) as f64;
    let breadth = clamp01((mp - 1.0) / 3.0);
    // Volume (magnitude) leads, then irregularity (the most predictive level feature,
    // Finkenwirth 2021), then frequency, then breadth. Uncalibrated evidence-directed weights,
    // like the drift vector; sum to 1.0. NOTE: a TIME-on-site term belongs here too but the
    // event model carries no session duration yet (deferred, like the Deposits relativization).
    0.40 * volume + 0.25 * var + 0.20 * freq + 0.15 * breadth
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feat(stake: f64, loss: f64, bets: u32, products: u8) -> DailyFeatures {
        DailyFeatures {
            stake,
            loss,
            bets,
            products,
            ..Default::default()
        }
    }

    #[test]
    fn declined_deposit_fires_on_declines_and_is_inert_without_them() {
        // No declines anywhere (the bwin case): the indicator stays 0 regardless of deposits.
        let mut clean: VecDeque<DailyFeatures> = VecDeque::new();
        clean.push_back(DailyFeatures {
            deposits: 3,
            ..Default::default()
        });
        assert_eq!(
            compute(&clean).get(Indicator::DeclinedDeposit),
            0.0,
            "no declines -> inert, exactly like bwin"
        );

        // Repeated declines with successes dwindling (funds-exhausted chasing): it lights up.
        let mut chasing: VecDeque<DailyFeatures> = VecDeque::new();
        chasing.push_back(DailyFeatures {
            deposits: 1,
            declined_deposits: 4,
            ..Default::default()
        });
        let v = compute(&chasing).get(Indicator::DeclinedDeposit);
        assert!(
            v > 0.4,
            "four declines against one success must surface strongly, got {v}"
        );
    }

    #[test]
    fn deposit_withdrawal_imbalance_flags_money_in_never_out() {
        // Healthy cycling: deposits AND regular withdrawals -> low imbalance signal.
        let mut healthy: VecDeque<DailyFeatures> = VecDeque::new();
        healthy.push_back(DailyFeatures {
            deposits: 10,
            withdrawals: 3,
            withdrawals_known: true,
            ..Default::default()
        });
        let cyc = compute(&healthy).get(Indicator::DepositWithdrawalRatio);
        assert!(cyc < 0.2, "regular cashing out reads low, got {cyc}");

        // Money in and staying in: many deposits, no withdrawals -> saturates.
        let mut trapped: VecDeque<DailyFeatures> = VecDeque::new();
        trapped.push_back(DailyFeatures {
            deposits: 12,
            withdrawals: 0,
            withdrawals_known: true,
            ..Default::default()
        });
        let imb = compute(&trapped).get(Indicator::DepositWithdrawalRatio);
        assert!(
            imb > 0.9,
            "depositing without withdrawing must surface, got {imb}"
        );

        // Below the activity floor (one deposit, no withdrawal): noise, stays 0.
        let mut sparse: VecDeque<DailyFeatures> = VecDeque::new();
        sparse.push_back(DailyFeatures {
            deposits: 1,
            withdrawals: 0,
            withdrawals_known: true,
            ..Default::default()
        });
        assert_eq!(
            compute(&sparse).get(Indicator::DepositWithdrawalRatio),
            0.0,
            "too few deposits to judge the ratio"
        );

        // Same deposits, no withdrawals, but a source that does not record withdrawals: the zero
        // is an absence of data, not of cashing out, so the signal stays inert.
        let mut unknown: VecDeque<DailyFeatures> = VecDeque::new();
        unknown.push_back(DailyFeatures {
            deposits: 12,
            ..Default::default()
        });
        assert_eq!(
            compute(&unknown).get(Indicator::DepositWithdrawalRatio),
            0.0,
            "no withdrawal data -> inert"
        );
    }

    #[test]
    fn level_indicators_are_gated_before_baseline() {
        // A heavy player's first few days: high stake / bets / products, but no baseline yet.
        // The level indicators must stay 0 so they cannot carry an early "heavy from day one"
        // alert. (Before this gate, Intensity saturated on absolute volume immediately.)
        let mut h: VecDeque<DailyFeatures> = VecDeque::new();
        for _ in 0..5 {
            h.push_back(feat(200.0, 150.0, 30, 4));
        }
        let v = compute(&h);
        assert_eq!(
            v.get(Indicator::Intensity),
            0.0,
            "intensity gated pre-baseline"
        );
        assert_eq!(
            v.get(Indicator::Frequency),
            0.0,
            "frequency gated pre-baseline"
        );
        assert_eq!(
            v.get(Indicator::MultiProduct),
            0.0,
            "multi-product gated pre-baseline"
        );
    }

    #[test]
    fn intensity_is_relative_to_the_accounts_own_norm() {
        // 21 days of steady heavy play: the baseline has formed, but there is no rise above the
        // account's OWN norm, so intensity stays low despite high absolute volume.
        let mut h: VecDeque<DailyFeatures> = VecDeque::new();
        for _ in 0..21 {
            h.push_back(feat(200.0, 50.0, 30, 1));
        }
        let steady = compute(&h).get(Indicator::Intensity);
        assert!(
            steady < 0.2,
            "steady heavy play must read low intensity, got {steady}"
        );
        // A day well above that norm lights it up.
        h.push_back(feat(800.0, 50.0, 120, 1));
        let spike = compute(&h).get(Indicator::Intensity);
        assert!(
            spike > steady,
            "a spike above the norm must raise intensity ({spike} vs {steady})"
        );
    }

    #[test]
    fn steady_irregular_player_is_exposure_not_drift() {
        // A chronically heavy, broad, irregular but STABLE player (alternating big/small stakes
        // across several products, every day). This is the sustained-exposure profile.
        let mut h: VecDeque<DailyFeatures> = VecDeque::new();
        for i in 0..40 {
            let stake = if i % 2 == 0 { 2000.0 } else { 200.0 };
            h.push_back(feat(stake, 100.0, 40, 4));
        }
        // The drift Variability stays low: irregular, yes, but no RISE in irregularity vs its
        // own (equally irregular) history.
        let drift_var = compute(&h).get(Indicator::Variability);
        assert!(
            drift_var < 0.3,
            "stable irregularity must read low on the drift Variability, got {drift_var}"
        );
        // But the exposure channel surfaces it strongly (absolute volume + irregularity +
        // frequency + breadth are all high), so the sustained-exposure population is not lost.
        let exposure = compute_exposure(&h);
        assert!(
            exposure > 0.6,
            "sustained heavy/irregular/broad play must surface on the exposure channel, got {exposure}"
        );
    }

    #[test]
    fn steady_high_roller_surfaces_on_the_exposure_channel() {
        // The case the magnitude term exists for: large stakes, ONE product, perfectly STABLE
        // (no irregularity). Irregularity ~0 and breadth ~0, so without a volume term exposure
        // would only carry the frequency floor and this whale would be near-invisible to both
        // channels (the drift channel reads him relative to his own high norm).
        let mut h: VecDeque<DailyFeatures> = VecDeque::new();
        for _ in 0..40 {
            h.push_back(feat(3000.0, 200.0, 30, 1));
        }
        let iv = compute(&h);
        assert!(
            iv.get(Indicator::Intensity) < 0.2,
            "stable whale is not a drift"
        );
        assert!(iv.get(Indicator::Variability) < 0.2);
        // The volume term (0.40 weight, saturated here) lifts him well above the frequency-only
        // floor onto the exposure channel.
        let exposure = compute_exposure(&h);
        assert!(
            exposure > 0.5,
            "a steady high-roller must surface on exposure via the volume term, got {exposure}"
        );
    }
}
