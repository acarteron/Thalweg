//! Implements the `tw_eval` harness contracts ([`Outcome`], [`Labeled`]) for the gambling
//! domain's own types. The harness keeps `Assessment`/`State` opaque and reads them only
//! through these traits; the impls live here (not in the harness) so the core/eval layers
//! stay domain-agnostic.

use crate::{Assessment, GamblingState};
use tw_eval::{Labeled, Outcome};

impl Outcome for Assessment {
    fn subject(&self) -> &str {
        &self.account
    }
    fn time(&self) -> i64 {
        self.day
    }
    fn score(&self) -> f64 {
        self.score
    }
    fn exposure(&self) -> f64 {
        self.exposure
    }
    fn followed_by(&self) -> &[Self] {
        &self.gap_days
    }
}

impl Labeled for GamblingState {
    fn label_time(&self) -> Option<i64> {
        self.intervention_day
    }
    fn first_flag_time(&self) -> Option<i64> {
        self.first_flag_day
    }
    fn exposure_flag_time(&self) -> Option<i64> {
        self.first_exposure_day
    }
}
