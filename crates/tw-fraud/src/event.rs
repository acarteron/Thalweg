//! The canonical payment-transaction event model. Unlike the gambling domain (which
//! buckets a stream into days), the fraud domain scores per transaction, so the event IS
//! the unit of detection. `FraudLabel` is the ground-truth marker for backtests, the
//! analog of the gambling domain's `RgIntervention`.

use tw_core::Event;

pub type CardId = String;

/// An amount in minor units (cents). Never a float for money; convert to units only for
/// the indicator math.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Amount(pub i64);

impl Amount {
    pub fn as_units(self) -> f64 {
        self.0 as f64 / 100.0
    }
}

#[derive(Clone, Debug)]
pub struct Transaction {
    pub card: CardId,
    /// Epoch seconds (UTC).
    pub ts: i64,
    pub kind: TxKind,
}

#[derive(Clone, Debug)]
pub enum TxKind {
    Purchase {
        amount: Amount,
        /// Merchant-category id.
        merchant: u16,
        /// Country id (e.g. ISO numeric).
        country: u16,
        /// Device-fingerprint id.
        device: u32,
    },
    /// Ground-truth fraud label for backtests. Carries no features; it only records that
    /// this card was confirmed compromised at this time.
    FraudLabel,
}

impl Event for Transaction {
    fn account(&self) -> &str {
        &self.card
    }
    fn timestamp(&self) -> i64 {
        self.ts
    }
}
