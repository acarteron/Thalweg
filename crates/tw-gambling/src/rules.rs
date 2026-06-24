//! The default gambling rule pack. In production, loaded from a versioned, validated
//! config. Each rule maps an indicator threshold to a named trigger and a score bonus.
//!
//! [`default_pack`] is the hand-written form. The equivalent declarative form lives in
//! `rules/gambling.rules` and compiles, via [`tw_core::dsl`], to exactly these rules (plus a
//! compound tail the hand-written pack does not carry). [`GamblingRegistry`] is the name->index
//! bridge the DSL resolves against, and the tests below prove the compiled simple rules and the
//! bonus cap match this pack byte for byte - i.e. the hand-written vector is now redundant.

use crate::indicators::Indicator;
use tw_core::dsl::IndicatorRegistry;
use tw_core::{Rule, RulePack};

/// Maps the DSL's kebab-case marker names to the gambling indicator indices. This is the only
/// gambling-specific glue the rules DSL needs; everything else is domain-agnostic in the core.
pub struct GamblingRegistry;

impl GamblingRegistry {
    /// The indicator a marker name denotes, if any.
    pub fn indicator(name: &str) -> Option<Indicator> {
        Some(match name {
            "rapid-losses" => Indicator::Losses,
            "repeated-deposits" => Indicator::Deposits,
            "intensity" => Indicator::Intensity,
            "drift" => Indicator::Drift,
            "frequency" => Indicator::Frequency,
            "stake-variability" => Indicator::Variability,
            "multi-product" => Indicator::MultiProduct,
            "moderation" => Indicator::Moderator,
            "declined-deposits" => Indicator::DeclinedDeposit,
            "deposit-withdrawal" => Indicator::DepositWithdrawalRatio,
            _ => return None,
        })
    }
}

impl IndicatorRegistry for GamblingRegistry {
    fn marker_index(&self, name: &str) -> Option<usize> {
        Self::indicator(name).map(Indicator::idx)
    }
    fn marker_count(&self) -> usize {
        Indicator::ALL.len()
    }
}

pub fn default_pack() -> RulePack<Indicator> {
    RulePack {
        bonus_cap: 22.0,
        rules: vec![
            Rule {
                id: "acute_loss",
                key: Indicator::Losses,
                threshold: 0.70,
                bonus: 9.0,
                reason: "Today's loss far above the account's usual level.",
            },
            Rule {
                id: "repeated_deposits",
                key: Indicator::Deposits,
                threshold: 0.60,
                bonus: 9.0,
                reason: "Repeated deposits within the day (likely chasing).",
            },
            Rule {
                id: "established_drift",
                key: Indicator::Drift,
                threshold: 0.55,
                bonus: 7.0,
                reason: "Loss drift established over several weeks.",
            },
            Rule {
                id: "multi_product",
                key: Indicator::MultiProduct,
                threshold: 0.66,
                bonus: 3.0,
                reason: "Spreading across several gambling products.",
            },
            Rule {
                id: "moderation_use",
                key: Indicator::Moderator,
                threshold: 0.50,
                bonus: 8.0,
                reason: "Recent use of moderation tools or self-exclusion (RG-difficulty signal).",
            },
        ],
    }
}

/// The declarative pack, embedded at compile time (so it ships in WASM with no runtime I/O).
pub const DSL_SOURCE: &str = include_str!("../../../examples/rules/gambling.rules");

#[cfg(test)]
mod tests {
    use super::*;
    use tw_core::dsl::compile_str;

    #[test]
    fn dsl_parses_and_resolves() {
        let pack = compile_str(DSL_SOURCE, &GamblingRegistry)
            .unwrap_or_else(|e| panic!("gambling.rules must compile: {e}"));
        // 5 simple (= default_pack) + 3 compiled (loss_chasing, sustained_escalation, level_only).
        assert_eq!(pack.simple.len(), 5);
        assert_eq!(pack.compiled.len(), 3);
        assert_eq!(pack.bonus_cap, 22.0);
    }

    /// The crux of "rules.rs is redundant": the DSL's SIMPLE rules reproduce default_pack()
    /// byte for byte (id, marker index, threshold, bonus, reason) and the same bonus cap.
    #[test]
    fn dsl_simple_rules_match_default_pack() {
        let pack = compile_str(DSL_SOURCE, &GamblingRegistry).unwrap();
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

    /// The channel WEIGHTS in gambling.rules are aligned with the runtime weight vectors, and this
    /// locks that so they cannot silently drift apart:
    ///   - the `drift` channel IS `GamblingConfig::behavioural()`, indicator for indicator;
    ///   - the `exposure` channel's coefficients mirror `indicators::compute_exposure`
    ///     (0.40 / 0.25 / 0.20 / 0.15). Its MARKERS are registry proxies (compute_exposure's
    ///     absolute volume/CV terms are not registry indicators), so only the coefficient vector
    ///     is asserted.
    #[test]
    fn dsl_channel_weights_match_runtime() {
        use crate::GamblingConfig;
        use tw_core::dsl::{parse, resolve};

        let prog = resolve(&parse(DSL_SOURCE).unwrap(), &GamblingRegistry).unwrap();

        let drift = prog
            .channels
            .iter()
            .find(|c| c.id == "drift")
            .expect("a drift channel");
        let behavioural = GamblingConfig::behavioural().weights;
        assert_eq!(
            drift.weights.len(),
            behavioural.len(),
            "drift channel must weight every indicator"
        );
        for &(idx, w) in &drift.weights {
            assert_eq!(
                w, behavioural[idx],
                "drift channel weight for indicator idx {idx}"
            );
        }

        let exposure = prog
            .channels
            .iter()
            .find(|c| c.id == "exposure")
            .expect("an exposure channel");
        let coeffs: Vec<f64> = exposure.weights.iter().map(|&(_, w)| w).collect();
        assert_eq!(
            coeffs,
            vec![0.40, 0.25, 0.20, 0.15],
            "exposure channel coefficients must mirror compute_exposure"
        );
    }
}
