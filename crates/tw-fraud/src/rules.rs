//! The default fraud rule pack. In production, loaded from a versioned, validated config.
//! Each rule maps an indicator threshold to a named, justifiable trigger and a score bonus.
//! Thresholds are evidence-DIRECTED engineering defaults, not calibrated values: validate
//! against a labelled set (ULB / IEEE-CIS) at a fixed false-positive budget before any real
//! use.

use crate::indicators::Indicator;
use tw_core::dsl::IndicatorRegistry;
use tw_core::{Rule, RulePack};

/// Maps the DSL's kebab-case marker names to the fraud indicator indices (the name->index bridge
/// `rules/fraud.rules` resolves against). Same role as gambling's `GamblingRegistry`, different
/// markers - the DSL grammar and machinery are shared, domain-agnostic core code.
pub struct FraudRegistry;

impl FraudRegistry {
    /// The indicator a marker name denotes, if any.
    pub fn indicator(name: &str) -> Option<Indicator> {
        Some(match name {
            "amount-anomaly" => Indicator::AmountZScore,
            "velocity" => Indicator::Velocity,
            "geo-velocity" => Indicator::GeoVelocity,
            "merchant-novelty" => Indicator::MerchantNovelty,
            "device-novelty" => Indicator::DeviceNovelty,
            "card-testing" => Indicator::CardTesting,
            "odd-hour" => Indicator::OddHour,
            _ => return None,
        })
    }
}

impl IndicatorRegistry for FraudRegistry {
    fn marker_index(&self, name: &str) -> Option<usize> {
        Self::indicator(name).map(Indicator::idx)
    }
    fn marker_count(&self) -> usize {
        Indicator::ALL.len()
    }
}

pub fn default_pack() -> RulePack<Indicator> {
    RulePack {
        bonus_cap: 25.0,
        rules: vec![
            Rule {
                id: "impossible_travel",
                key: Indicator::GeoVelocity,
                threshold: 0.60,
                bonus: 12.0,
                reason: "Geographically impossible sequence of transactions.",
            },
            Rule {
                id: "velocity_burst",
                key: Indicator::Velocity,
                threshold: 0.70,
                bonus: 9.0,
                reason: "Transaction velocity far above the card's norm.",
            },
            Rule {
                id: "amount_anomaly",
                key: Indicator::AmountZScore,
                threshold: 0.70,
                bonus: 8.0,
                reason: "Amount far above the card's usual level.",
            },
            Rule {
                id: "card_testing",
                key: Indicator::CardTesting,
                threshold: 0.60,
                bonus: 6.0,
                reason: "Burst of small-value authorizations (likely card testing).",
            },
        ],
    }
}

/// The declarative pack, embedded at compile time (ships in WASM with no runtime I/O).
pub const DSL_SOURCE: &str = include_str!("../../../examples/rules/fraud.rules");

#[cfg(test)]
mod tests {
    use super::*;
    use tw_core::dsl::compile_str;

    #[test]
    fn dsl_parses_and_resolves() {
        let pack = compile_str(DSL_SOURCE, &FraudRegistry)
            .unwrap_or_else(|e| panic!("fraud.rules must compile: {e}"));
        // 4 simple (= default_pack) + 4 compiled (windowed / compound) rules.
        assert_eq!(pack.simple.len(), 4);
        assert_eq!(pack.compiled.len(), 4);
        assert_eq!(pack.bonus_cap, 25.0);
    }

    /// The DSL's simple rules reproduce default_pack() byte for byte (no level-only gate here).
    #[test]
    fn dsl_simple_rules_match_default_pack() {
        let pack = compile_str(DSL_SOURCE, &FraudRegistry).unwrap();
        let hand = default_pack();
        assert_eq!(pack.simple.len(), hand.rules.len());
        assert_eq!(pack.bonus_cap, hand.bonus_cap);
        for hr in &hand.rules {
            let dr = pack
                .simple
                .iter()
                .find(|r| r.id == hr.id)
                .unwrap_or_else(|| panic!("DSL missing rule '{}'", hr.id));
            assert_eq!(dr.marker, hr.key.idx(), "marker for {}", hr.id);
            assert_eq!(dr.threshold, hr.threshold, "threshold for {}", hr.id);
            assert_eq!(dr.bonus, hr.bonus, "bonus for {}", hr.id);
            assert_eq!(dr.reason, hr.reason, "reason for {}", hr.id);
        }
    }
}
