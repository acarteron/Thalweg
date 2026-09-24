//! Per-day feature accumulator for the gambling domain. The core stores a bounded
//! history of these and hands them to [`crate::indicators::compute`]. `day_products` is
//! transient: it collects distinct products during the day and is collapsed into the
//! `products` count when the day is finalised.

use crate::event::ProductId;
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default)]
pub struct DailyFeatures {
    pub stake: f64, // units (euros)
    pub loss: f64,
    pub bets: u32,
    pub deposits: u32,
    /// Successful withdrawals that day. Tracked so the deposit-to-withdrawal balance is
    /// observable on payment-carrying sources; 0 on betting-only aggregates (e.g. bwin).
    pub withdrawals: u32,
    /// True once the account's source is known to carry withdrawal data (a `Withdrawal` event,
    /// or a `DailyActivity` declaring `withdrawals`). Sticky per account, stamped on each closed
    /// day, so a zero `withdrawals` count is only read as "did not withdraw" when it is true.
    pub withdrawals_known: bool,
    /// Declined deposit ATTEMPTS that day (see [`crate::event::EventKind::DepositDeclined`]).
    /// Feeds the DeclinedDeposit indicator; 0 on sources without decline status.
    pub declined_deposits: u32,
    pub products: u8,
    /// Count of responsible-gaming moderation actions that day (limit tightening, self-
    /// exclusion): the "gaming moderators" signal. Absent from pre-aggregated public datasets.
    pub moderator: u32,
    pub(crate) day_products: BTreeSet<ProductId>,
}
