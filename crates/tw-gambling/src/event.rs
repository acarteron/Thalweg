//! Canonical gambling event model. Every connector normalises to this type; the core
//! sees it only through the [`tw_core::Event`] trait (`account` + `timestamp`).
//!
//! Events are timestamped to the second (`ts`). Bucketing into days is this domain's
//! concern: `gaming_day()` derives the day index from the timestamp and the domain's configured
//! day offset; `day()` is the plain UTC form (offset 0).

use crate::money::Money;
use tw_core::Event;

pub type AccountId = String;
pub type ProductId = String;

/// Seconds in a day, used to derive the (domain-specific) day index from a timestamp.
pub const SECONDS_PER_DAY: i64 = 86_400;

#[derive(Clone, Debug)]
pub struct PlayerEvent {
    /// Pseudonymous account id (never any cleartext identity).
    pub account: AccountId,
    /// Event timestamp, in epoch seconds (UTC).
    pub ts: i64,
    pub product: Option<ProductId>,
    pub kind: EventKind,
}

impl PlayerEvent {
    /// UTC day index (epoch-day), derived from the timestamp. A gambling-domain notion: the
    /// core deals only in timestamps. Equivalent to `gaming_day(0)`.
    pub fn day(&self) -> i64 {
        self.gaming_day(0)
    }

    /// Gaming-day index: the timestamp shifted by `offset_secs` before being bucketed into days.
    /// The offset is the operator's local UTC offset minus its gaming-day cutoff, so that a late
    /// session is not split at UTC midnight (Paris summer, cutoff at local midnight: `+7200`; the
    /// same with a 06:00 cutoff: `7200 - 21600`). `div_euclid` keeps pre-epoch days correct.
    pub fn gaming_day(&self, offset_secs: i64) -> i64 {
        gaming_day_of(self.ts, offset_secs)
    }
}

/// [`PlayerEvent::gaming_day`] of a bare timestamp, a watermark included. Saturating: `i64::MAX` is
/// a natural "close everything" watermark.
pub(crate) fn gaming_day_of(ts: i64, offset_secs: i64) -> i64 {
    ts.saturating_add(offset_secs).div_euclid(SECONDS_PER_DAY)
}

impl Event for PlayerEvent {
    fn account(&self) -> &str {
        &self.account
    }
    fn timestamp(&self) -> i64 {
        self.ts
    }
}

#[derive(Clone, Debug)]
pub enum EventKind {
    /// Bet placed: the stake is committed (rich real-time source). Counts as turnover and
    /// activity on the placement day; the bet's gain or loss is only realised at settlement.
    BetPlaced {
        stake: Money,
    },
    /// Winning settlement of a bet: `payout` credited against the settled `stake`. The net
    /// result (`stake - payout`, negative for a winning bet) is booked on the settlement day.
    BetWon {
        stake: Money,
        payout: Money,
    },
    /// Losing settlement of a bet: the settled `stake` is lost, no payout. Booked as a loss
    /// on the settlement day.
    BetLost {
        stake: Money,
    },
    /// Void / cancelled bet: the `stake` is refunded, so it realises no loss. The stake stays
    /// in the placement day's turnover (it was committed then).
    BetVoid {
        stake: Money,
    },
    Deposit {
        amount: Money,
    },
    Withdrawal {
        amount: Money,
    },
    /// A deposit attempt that was DECLINED (insufficient funds at the funding source, a card
    /// block, a limit hit). No money moved, so it is not a `Deposit`; but it is a behavioural
    /// signal in its own right. Problem gamblers describe declines as a marker of losing
    /// control (funds exhausted, still trying to reload to keep playing), and a high declined-
    /// transaction count distinguishes an at-risk payment cluster in the literature (Ghaharian
    /// et al. 2023). Carried separately so the [`crate::indicators::Indicator::DeclinedDeposit`]
    /// signal can read it. Inert on sources that do not record decline status.
    DepositDeclined {
        amount: Money,
    },
    /// Pre-aggregated day (player GDPR export, public datasets such as the Transparency Project).
    DailyActivity {
        stake: Money,
        loss: Money,
        bets: u32,
        deposits: u32,
        /// Withdrawals that day, or `None` when the source does not record withdrawals at all
        /// (e.g. the bwin betting table). `Some(0)` declares a withdrawal-carrying source on
        /// which the player did not withdraw; `None` keeps the deposit/withdrawal imbalance
        /// signal inert rather than reading every deposit as money that never came back out.
        withdrawals: Option<u32>,
        products: u8,
    },
    SessionStart,
    SessionEnd,
    SelfExclusion,
    /// Player use of a moderation tool (a "gaming moderator" in ANJ terms): tightening or
    /// loosening a deposit/loss/time limit. `tightened` = the player made the limit stricter
    /// (or hit/declined a raise), which the literature treats as a difficulty signal.
    LimitChange {
        tightened: bool,
    },
    /// Ground truth for the backtest: responsible-gambling alert / intervention.
    RgIntervention {
        reason: String,
    },
}
