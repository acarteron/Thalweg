//! tw-fraud: the payment-fraud domain. A per-transaction implementation of
//! [`tw_core::Domain`], and the first domain after the gambling reference.
//!
//! It deliberately differs from gambling to prove the core is not tied to time-bucketed
//! domains: there are no day buckets, state is a bounded rolling window of recent
//! transactions, and an [`Assessment`] is emitted on EVERY transaction (real-time scoring)
//! rather than at a day close. Everything else is the same shape: a `0..=1` indicator
//! vector, weighted into a base score, plus a capped rule bonus, smoothed by an EMA, banded
//! into a level, with the explanation carried alongside.

pub mod assessment;
pub mod domain;
pub mod eval;
pub mod event;
pub mod features;
pub mod indicators;
pub mod messages;
pub mod rules;
pub mod synthetic;

pub use assessment::{Assessment, Contribution};
pub use domain::{Fraud, FraudConfig, FraudState};
pub use event::{Amount, CardId, Transaction, TxKind};
pub use indicators::Indicator;
pub use messages::Message;
