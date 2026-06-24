//! Implements the `tw_eval` harness contracts ([`Outcome`], [`Labeled`]) for the fraud
//! domain's own types. Fraud is single-channel, so it leaves the harness's secondary
//! (exposure) channel at its defaults.

use crate::{Assessment, FraudState};
use tw_eval::{Labeled, Outcome};

impl Outcome for Assessment {
    fn subject(&self) -> &str {
        &self.card
    }
    fn time(&self) -> i64 {
        self.ts
    }
    fn score(&self) -> f64 {
        self.score
    }
}

impl Labeled for FraudState {
    fn label_time(&self) -> Option<i64> {
        self.fraud_label_ts
    }
    fn first_flag_time(&self) -> Option<i64> {
        self.first_flag_ts
    }
}
