//! The fraud [`Domain`] implementation. This is the per-transaction counterpart to the
//! gambling domain: there are no day buckets and no `flush`-time close. State is a bounded
//! rolling window of recent transactions, and `ingest` emits an [`Assessment`] on EVERY
//! purchase. It reuses the same core primitives (the rule engine, EMA smoothing, level
//! banding, Page-Hinkley drift), proving the core is not tied to time-bucketed domains.

use crate::assessment::{Assessment, Contribution};
use crate::event::{Transaction, TxKind};
use crate::features::TxRecord;
use crate::indicators::{self, Indicator};
use crate::{messages, rules};
use std::collections::VecDeque;
use tw_core::{Domain, Ema, PageHinkley, RulePack, fuse};

const WINDOW_CAP: usize = 50;

/// Everything the fraud domain remembers per card. The core stores it opaquely; callers
/// read the public fields (e.g. `first_flag_ts`) via `Engine::state`.
#[derive(Default)]
pub struct FraudState {
    pub window: VecDeque<TxRecord>,
    pub ema: Ema,
    pub drift: PageHinkley,
    /// Ground-truth fraud time (for backtests), set by a `FraudLabel` event.
    pub fraud_label_ts: Option<i64>,
    /// First transaction time at which the card reached an actionable level.
    pub first_flag_ts: Option<i64>,
    /// Purchases dropped because they were older than the last one scored. The window indicators
    /// measure time elapsed since earlier transactions, so a late one would read as a burst (it
    /// passes every "within the last hour" test) or as impossible travel (a negative gap), and it
    /// is counted here instead: a non-zero value means the feed is not ordered per card.
    pub late_events: u64,
    card: String,
    tx_index: u64,
}

/// The fraud domain. Holds the config (weights, rules, smoothing). In production these
/// would be loaded from a versioned, validated config.
/// Tunable engine configuration. Held separately so a calibration pass can vary it without
/// touching the scoring code.
#[derive(Clone, Debug)]
pub struct FraudConfig {
    /// Weights per indicator, indexed by `Indicator::idx()`. Should sum to 1.0.
    pub weights: [f64; 7],
    /// EMA smoothing applied to the per-transaction raw score.
    pub ema_alpha: f64,
}

impl Default for FraudConfig {
    fn default() -> Self {
        // Evidence-DIRECTED defaults, not validated values. Card-relative anomaly markers
        // lead (amount vs the card's own baseline, geo/velocity bursts, an hour the card
        // rarely uses), with the categorical novelty signals kept low because alone they are
        // weak (a new merchant is common and benign). A calibration pass may retune these
        // against labelled data, but on SIMULATED data (e.g. Sparkov) that only fits the
        // simulator: real use needs a real proxy label.
        FraudConfig {
            //        AmtZ  Vel  Geo   MNov  DNov  Test  Odd
            weights: [0.25, 0.15, 0.20, 0.08, 0.05, 0.10, 0.17],
            ema_alpha: 0.6,
        }
    }
}

pub struct Fraud {
    rules: RulePack<Indicator>,
    weights: [f64; 7],
    ema_alpha: f64,
}

impl Fraud {
    pub fn new() -> Self {
        Self::from_config(FraudConfig::default())
    }

    pub fn from_config(cfg: FraudConfig) -> Self {
        Fraud {
            rules: rules::default_pack(),
            weights: cfg.weights,
            ema_alpha: cfg.ema_alpha,
        }
    }

    fn assess(&self, st: &mut FraudState, rec: TxRecord) -> Assessment {
        let iv = indicators::compute(&st.window, &rec);
        st.drift.update(rec.amount, st.tx_index as i64);
        let drift_signal = st.drift.last_signal_at();

        let fused = fuse(
            &iv.values,
            |ind| self.weights[ind.idx()],
            &self.rules,
            &mut st.ema,
            self.ema_alpha,
        );
        let contributions = fused
            .parts
            .iter()
            .map(|p| Contribution {
                indicator: p.key,
                value: p.value,
                weight: p.weight,
                contribution: p.contribution,
                reason: if p.value >= 0.35 {
                    Some(p.key.reason())
                } else {
                    None
                },
            })
            .collect();
        let level = fused.level;

        let ts = rec.ts;
        let tx_index = st.tx_index;
        if level >= 2 && st.first_flag_ts.is_none() {
            st.first_flag_ts = Some(ts);
        }

        st.window.push_back(rec);
        if st.window.len() > WINDOW_CAP {
            st.window.pop_front();
        }
        st.tx_index += 1;

        Assessment {
            card: st.card.clone(),
            ts,
            tx_index,
            score: fused.score,
            level,
            contributions,
            triggers: fused.triggers,
            drift_signal,
            message: messages::message_for(level),
        }
    }
}

impl Default for Fraud {
    fn default() -> Self {
        Self::new()
    }
}

impl Domain for Fraud {
    type Event = Transaction;
    type State = FraudState;
    type Assessment = Assessment;

    fn new_state(&self) -> FraudState {
        FraudState::default()
    }

    /// Events must come in non-decreasing time per card. A purchase older than the last one
    /// scored is dropped and counted in [`FraudState::late_events`]; a label is recorded
    /// whenever it arrives, since it scores nothing.
    fn ingest(&self, st: &mut FraudState, ev: &Transaction) -> Option<Assessment> {
        if st.card.is_empty() {
            st.card = ev.card.clone();
        }
        match &ev.kind {
            TxKind::FraudLabel => {
                st.fraud_label_ts = Some(ev.ts);
                None
            }
            TxKind::Purchase {
                amount,
                merchant,
                country,
                device,
            } => {
                if st.window.back().is_some_and(|prev| ev.ts < prev.ts) {
                    st.late_events += 1;
                    return None;
                }
                let rec = TxRecord {
                    ts: ev.ts,
                    amount: amount.as_units(),
                    merchant: *merchant,
                    country: *country,
                    device: *device,
                };
                Some(self.assess(st, rec))
            }
        }
    }

    /// Fraud scores per transaction, so there is nothing pending to flush at end of stream.
    fn flush(&self, _st: &mut FraudState) -> Option<Assessment> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic::{self, Profile};
    use tw_core::Engine;

    #[test]
    fn legit_card_never_reaches_an_actionable_level() {
        let mut eng = Engine::new(Fraud::new());
        let mut max_level = 0u8;
        for ev in synthetic::generate(Profile::Legit) {
            if let Some(a) = eng.ingest(ev) {
                max_level = max_level.max(a.level);
            }
        }
        assert!(
            max_level <= 1,
            "a steady legitimate card should stay below the actionable level, got {max_level}"
        );
    }

    #[test]
    fn fraud_trajectory_flags_and_before_the_label() {
        let mut eng = Engine::new(Fraud::new());
        let mut flagged_ts: Option<i64> = None;
        for ev in synthetic::generate(Profile::Fraud) {
            if let Some(a) = eng.ingest(ev)
                && a.level >= 2
                && flagged_ts.is_none()
            {
                flagged_ts = Some(a.ts);
            }
        }
        let label = eng
            .state("card_fraud")
            .and_then(|s| s.fraud_label_ts)
            .expect("the fraud trajectory carries a ground-truth label");
        let first = flagged_ts.expect("the fraud trajectory should reach an actionable level");
        assert!(
            first <= label,
            "the flag ({first}) should land no later than the confirmed-fraud label ({label})"
        );
    }

    fn purchase(ts: i64, country: u16) -> Transaction {
        Transaction {
            card: "c".to_string(),
            ts,
            kind: TxKind::Purchase {
                amount: crate::event::Amount(2_500),
                merchant: 1,
                country,
                device: 1,
            },
        }
    }

    #[test]
    fn a_delayed_transaction_is_dropped_and_counted_not_scored() {
        let mut eng = Engine::new(Fraud::new());
        let day = 86_400;
        for i in 0..5 {
            assert!(eng.ingest(purchase(day + i * 7_200, 250)).is_some());
        }
        // A foreign purchase from 8 hours before the last one, delivered late. Scored, it would
        // read as a zero-gap country change (impossible travel) and as part of a burst.
        let late = eng.ingest(purchase(day, 840));
        assert!(late.is_none(), "a late purchase must not be scored");
        let st = eng.state("c").unwrap();
        assert_eq!(st.late_events, 1);
        assert_eq!(st.window.len(), 5, "and must not enter the window");

        // In-order traffic, including a same-second purchase, carries on normally.
        let next = eng.ingest(purchase(day + 4 * 7_200, 250)).unwrap();
        assert_eq!(next.tx_index, 5);
    }
}
