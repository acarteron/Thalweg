//! The fraud indicator set and its computation from the rolling transaction window. Each
//! indicator is normalised to `0..=1`. The amount is card-relative (judged against THIS card's
//! own recent amounts, not an absolute cutoff), so a high-spending card is not penalised for
//! being a high-spending card. Velocity is NOT: it is an absolute count of transactions in the
//! last hour, saturating at 8, the same for every card.
//!
//! The window is expected in time order and not later than the transaction being scored (the
//! domain drops late transactions before they get here).

use crate::features::TxRecord;
use std::collections::VecDeque;
use tw_core::stats::{clamp01, mean, std_dev};

/// Window (seconds) for the short-term velocity / geo-velocity checks.
const VELOCITY_WINDOW_S: i64 = 3600;
/// A "small" amount (units) used by the card-testing pattern.
const MICRO_UNITS: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indicator {
    AmountZScore,
    Velocity,
    GeoVelocity,
    MerchantNovelty,
    DeviceNovelty,
    CardTesting,
    OddHour,
}

impl Indicator {
    pub const ALL: [Indicator; 7] = [
        Indicator::AmountZScore,
        Indicator::Velocity,
        Indicator::GeoVelocity,
        Indicator::MerchantNovelty,
        Indicator::DeviceNovelty,
        Indicator::CardTesting,
        Indicator::OddHour,
    ];

    /// Stable index into the weight table.
    pub fn idx(self) -> usize {
        match self {
            Indicator::AmountZScore => 0,
            Indicator::Velocity => 1,
            Indicator::GeoVelocity => 2,
            Indicator::MerchantNovelty => 3,
            Indicator::DeviceNovelty => 4,
            Indicator::CardTesting => 5,
            Indicator::OddHour => 6,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Indicator::AmountZScore => "Amount anomaly",
            Indicator::Velocity => "Transaction velocity",
            Indicator::GeoVelocity => "Geo velocity",
            Indicator::MerchantNovelty => "New merchant",
            Indicator::DeviceNovelty => "New device",
            Indicator::CardTesting => "Card testing",
            Indicator::OddHour => "Odd hour",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Indicator::AmountZScore => "Amount far above this card's usual level.",
            Indicator::Velocity => "Many transactions in a short window.",
            Indicator::GeoVelocity => "Countries too far apart for the time elapsed.",
            Indicator::MerchantNovelty => "First time this card is seen at this merchant type.",
            Indicator::DeviceNovelty => "Transaction from a device not seen before.",
            Indicator::CardTesting => "Burst of small authorizations (probing a stolen card).",
            Indicator::OddHour => "Transaction at an hour this card rarely transacts.",
        }
    }
}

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

/// Computes the indicator vector for `cur` given the card's prior `window` (which does NOT
/// include `cur`). The caller appends `cur` to the window afterwards.
pub fn compute(window: &VecDeque<TxRecord>, cur: &TxRecord) -> IndicatorVector {
    let mut v = IndicatorVector::new();

    // Amount z-score against the card's prior amounts. Undefined with <2 history points.
    let amounts: Vec<f64> = window.iter().map(|r| r.amount).collect();
    let z = if amounts.len() < 2 {
        0.0
    } else {
        let m = mean(&amounts);
        let s = std_dev(&amounts, m).max(1.0);
        (cur.amount - m) / (3.0 * s)
    };
    v.set(Indicator::AmountZScore, clamp01(z));

    // Velocity: transactions (incl. cur) within the last hour, as an absolute count / 8.
    let recent = window
        .iter()
        .filter(|r| cur.ts - r.ts <= VELOCITY_WINDOW_S)
        .count() as f64
        + 1.0;
    v.set(Indicator::Velocity, clamp01(recent / 8.0));

    // Geo velocity: the previous transaction, when it was in another country, close in time.
    let geo = match window.back() {
        Some(prev) if prev.country != cur.country => {
            let dt = (cur.ts - prev.ts).max(0) as f64;
            clamp01((VELOCITY_WINDOW_S as f64 - dt) / VELOCITY_WINDOW_S as f64)
        }
        _ => 0.0,
    };
    v.set(Indicator::GeoVelocity, geo);

    // Novelty: 0 when there is no history to judge against (cannot call a first sighting
    // "novel" on an empty window), else 1 when this value was never seen before.
    let merchant_novel = !window.is_empty() && !window.iter().any(|r| r.merchant == cur.merchant);
    v.set(Indicator::MerchantNovelty, merchant_novel as u8 as f64);

    let device_novel = !window.is_empty() && !window.iter().any(|r| r.device == cur.device);
    v.set(Indicator::DeviceNovelty, device_novel as u8 as f64);

    // Card testing: fraction of the last few transactions (incl. cur) that are micro
    // amounts. Needs a little context before it means anything.
    let mut tail: Vec<f64> = window.iter().rev().take(5).map(|r| r.amount).collect();
    tail.push(cur.amount);
    let testing = if tail.len() < 4 {
        0.0
    } else {
        let micro = tail.iter().filter(|a| **a < MICRO_UNITS).count() as f64;
        clamp01(micro / tail.len() as f64)
    };
    v.set(Indicator::CardTesting, testing);

    // Odd hour: how rare is the current hour-of-day for this card, judged against the hours
    // it has recently transacted in (a point-in-time signal: card-not-present fraud clusters
    // at night). Needs a little history before a card's typical hours mean anything.
    let hour_of = |ts: i64| ts.rem_euclid(86_400) / 3600;
    let cur_h = hour_of(cur.ts);
    let odd = if window.len() < 5 {
        0.0
    } else {
        let near = window
            .iter()
            .filter(|r| {
                let d = (hour_of(r.ts) - cur_h).abs();
                d.min(24 - d) <= 1
            })
            .count() as f64;
        clamp01(1.0 - near / window.len() as f64)
    };
    v.set(Indicator::OddHour, odd);

    v
}
