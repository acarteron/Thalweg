//! Generic score fusion: the shared mechanism every domain uses to turn a vector of keyed
//! `0..=1` signals into a smoothed, banded score with traceable provenance. Domain-agnostic
//! like the rest of the toolkit: the key `K` is whatever the domain keys its signals by, and
//! what each value means is the domain's business. This is the formula that was duplicated
//! in each domain's assessment step.
//!
//! base = sum(value * weight)  ->  raw = (base * 100 + capped rule bonus) clamped to 0..=100
//!     ->  score = EMA(raw) [* post-EMA factor, clamped to 0..=100]  ->  level = banding(score)
//!
//! [`fuse_parts`] is that formula with the bonus supplied by the caller, so a bonus from any
//! source (a [`RulePack`], a compiled DSL pack) goes through the same arithmetic; [`fuse`] is
//! the [`RulePack`] wrapper. A post-EMA factor (a corroboration gate, a DSL `dampen`) is applied
//! with [`Fused::scale`], which re-clamps and re-bands, so `level` never goes stale.
//!
//! Non-finite inputs are not evidence: a part whose `value * weight` is NaN or infinite
//! contributes 0 (it stays listed in `parts`, with its raw value and weight, for the
//! explanation), and a non-finite bonus counts as 0. Either way [`Fused::clipped`] is set, and
//! the score always stays finite and inside `0..=100`.

use crate::{Ema, RulePack, RuleTrigger, level_of};

/// One key's weighted share of the score (the raw material for a domain's explanation).
#[derive(Clone, Copy, Debug)]
pub struct Part<K> {
    pub key: K,
    pub value: f64,
    pub weight: f64,
    /// `value * weight`, or 0 if that product is not finite.
    pub contribution: f64,
}

/// The outcome of fusing a keyed signal vector. The fields are the formula's intermediate
/// steps, so an explanation adds up: `raw = base * 100 + bonus` and `score = smoothed * factor`,
/// each exactly unless `clipped` says a clamp (or a dropped non-finite input) intervened.
#[derive(Clone, Debug)]
pub struct Fused<K> {
    pub score: f64,
    pub level: u8,
    pub base: f64,
    /// The bonus actually applied: for [`fuse`], the capped total, which can be less than the
    /// sum of the `triggers`' own bonuses.
    pub bonus: f64,
    /// `base * 100 + bonus`, clamped to `0..=100`: what entered the EMA.
    pub raw: f64,
    /// The EMA output, before any post-EMA factor.
    pub smoothed: f64,
    /// Product of the post-EMA factors applied with [`Fused::scale`] (1.0 if none).
    pub factor: f64,
    /// Some step did not add up exactly: the rule bonus was capped or floored, `raw` or `score`
    /// was clamped to `0..=100`, or a non-finite input was dropped.
    pub clipped: bool,
    pub parts: Vec<Part<K>>,
    pub triggers: Vec<RuleTrigger<K>>,
}

impl<K> Fused<K> {
    /// Applies a post-EMA multiplier (a corroboration gate, a DSL `dampen` product) to the
    /// smoothed score, then clamps the result to `0..=100` and re-bands it. The EMA state is
    /// untouched, so the trajectory keeps tracking the raw signal.
    ///
    /// A factor is REFUSED (ignored, and `clipped` is set) when it is not finite, or when the
    /// running product or the score it would give is not finite. Checking the argument alone is
    /// not enough: two finite factors of `1e200` overflow the product to infinity, and `0 * inf`
    /// is a NaN that `clamp` passes through. Refusing rather than saturating keeps `factor` the
    /// exact product of the factors that were applied, so `score = smoothed * factor` still adds
    /// up for the explanation; a saturated stand-in would be a factor nobody asked for.
    pub fn scale(&mut self, factor: f64) {
        let product = self.factor * factor;
        let score = self.smoothed * product;
        if !factor.is_finite() || !product.is_finite() || !score.is_finite() {
            self.clipped = true;
            return;
        }
        self.factor = product;
        self.score = score.clamp(0.0, 100.0);
        self.clipped |= self.score != score;
        self.level = level_of(self.score);
    }
}

/// Fuses keyed values with a bonus computed by the caller. Each value is weighted (via
/// `weight`) and summed into a base scaled to `0..100`; `bonus` is added as is; the raw total is
/// clamped to `0..=100`, smoothed through `ema` with `ema_alpha`, and banded into a level by
/// [`level_of`]. `triggers` is left empty: the caller knows where its bonus came from.
pub fn fuse_parts<K: Copy>(
    values: impl IntoIterator<Item = (K, f64)>,
    weight: impl Fn(K) -> f64,
    bonus: f64,
    ema: &mut Ema,
    ema_alpha: f64,
) -> Fused<K> {
    let mut clipped = false;
    let mut base = 0.0;
    let values = values.into_iter();
    let mut parts = Vec::with_capacity(values.size_hint().0);
    for (key, value) in values {
        let w = weight(key);
        let mut contribution = value * w;
        if !contribution.is_finite() {
            contribution = 0.0;
            clipped = true;
        }
        base += contribution;
        parts.push(Part {
            key,
            value,
            weight: w,
            contribution,
        });
    }

    let bonus = if bonus.is_finite() {
        bonus
    } else {
        clipped = true;
        0.0
    };
    let sum = base * 100.0 + bonus;
    // Finite by construction, short of an overflow of the base: that is no evidence either.
    let raw = if sum.is_nan() {
        0.0
    } else {
        sum.clamp(0.0, 100.0)
    };
    clipped |= raw != sum;
    let smoothed = ema.update(raw, ema_alpha);

    Fused {
        score: smoothed,
        level: level_of(smoothed),
        base,
        bonus,
        raw,
        smoothed,
        factor: 1.0,
        clipped,
        parts,
        triggers: Vec::new(),
    }
}

/// Fuses keyed values into a score, with the bonus from `rules` (see [`RulePack::evaluate`]:
/// capped, floored at 0, and an absent key never fires). Otherwise exactly [`fuse_parts`]. A
/// domain that needs different banding can ignore `level` and re-band `score` itself.
pub fn fuse<K: Copy + Eq>(
    values: &[(K, f64)],
    weight: impl Fn(K) -> f64,
    rules: &RulePack<K>,
    ema: &mut Ema,
    ema_alpha: f64,
) -> Fused<K> {
    let (triggers, bonus) = rules.evaluate(values);
    let mut fused = fuse_parts(values.iter().copied(), weight, bonus, ema, ema_alpha);
    fused.clipped |= triggers.iter().map(|t| t.bonus).sum::<f64>() != bonus;
    fused.triggers = triggers;
    fused
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rule;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum K {
        A,
        B,
    }

    #[test]
    fn weights_and_bonus_combine_then_smooth_and_band() {
        let rules = RulePack {
            bonus_cap: 20.0,
            rules: vec![Rule {
                id: "hot_a",
                key: K::A,
                threshold: 0.5,
                bonus: 10.0,
                reason: "A is high",
            }],
        };
        let mut ema = Ema::new();
        // base = 0.8*0.5 + 0.2*0.5 = 0.5 -> 50; +10 bonus = 60; first EMA seeds at 60.
        let f = fuse(&[(K::A, 0.8), (K::B, 0.2)], |_| 0.5, &rules, &mut ema, 0.5);
        assert!((f.base - 0.5).abs() < 1e-9);
        assert!((f.bonus - 10.0).abs() < 1e-9);
        assert!((f.score - 60.0).abs() < 1e-9);
        assert_eq!(f.level, 2);
        assert_eq!(f.triggers.len(), 1);
        assert_eq!(f.parts.len(), 2);
        assert!(!f.clipped);
    }

    #[test]
    fn raw_score_is_clamped_to_100() {
        let mut ema = Ema::new();
        let f = fuse(
            &[(K::A, 1.0), (K::B, 1.0)],
            |_| 1.0,
            &no_rules(),
            &mut ema,
            1.0,
        );
        assert!((f.score - 100.0).abs() < 1e-9);
        assert!(f.clipped, "200 was clamped to 100");
    }

    fn no_rules() -> RulePack<K> {
        RulePack {
            bonus_cap: 50.0,
            rules: vec![],
        }
    }

    /// A NaN used to reach `NaN.min(100.0)`, which is 100: the strongest possible signal, fed
    /// into the EMA. A non-finite part now contributes nothing and is flagged.
    #[test]
    fn a_non_finite_part_contributes_nothing() {
        for (value, weight) in [
            (f64::NAN, 0.5),
            (f64::INFINITY, 0.5),
            (f64::INFINITY, 0.0),
            (0.5, f64::NAN),
        ] {
            let mut ema = Ema::new();
            let f = fuse(
                &[(K::A, value), (K::B, 0.2)],
                |k| if k == K::A { weight } else { 1.0 },
                &no_rules(),
                &mut ema,
                0.5,
            );
            assert!(
                (f.score - 20.0).abs() < 1e-9,
                "{value}*{weight}: {}",
                f.score
            );
            assert_eq!(f.level, 1);
            assert!(f.clipped);
            assert_eq!(f.parts[0].contribution, 0.0);
            assert_eq!(ema.value(), Some(f.score), "the EMA stays finite");
        }
    }

    #[test]
    fn a_non_finite_bonus_counts_as_zero() {
        let mut ema = Ema::new();
        let f = fuse_parts([(K::A, 0.3)], |_| 1.0, f64::NAN, &mut ema, 0.5);
        assert!((f.score - 30.0).abs() < 1e-9);
        assert_eq!(f.bonus, 0.0);
        assert!(f.clipped);
    }

    /// Negative values, weights or bonus floor at 0: the score is promised to live in 0..=100.
    #[test]
    fn a_negative_raw_score_is_floored_at_zero() {
        let mut ema = Ema::new();
        let f = fuse(&[(K::A, -0.8)], |_| 1.0, &no_rules(), &mut ema, 0.5);
        assert_eq!(f.score, 0.0);
        assert!(f.clipped);
        let f = fuse_parts([(K::A, 0.1)], |_| 1.0, -40.0, &mut Ema::new(), 0.5);
        assert_eq!(f.raw, 0.0);
        assert_eq!(f.score, 0.0);
    }

    #[test]
    fn a_capped_bonus_is_flagged_and_adds_up() {
        let hot = |id, key| Rule {
            id,
            key,
            threshold: 0.5,
            bonus: 10.0,
            reason: "hot",
        };
        let rules = RulePack {
            bonus_cap: 15.0,
            rules: vec![hot("hot_a", K::A), hot("hot_b", K::B)],
        };
        let f = fuse(
            &[(K::A, 0.6), (K::B, 0.6)],
            |_| 0.1,
            &rules,
            &mut Ema::new(),
            0.5,
        );
        assert_eq!(f.bonus, 15.0, "the applied bonus is the capped one");
        assert!((f.raw - (f.base * 100.0 + f.bonus)).abs() < 1e-9);
        assert!(f.clipped, "the triggers sum to 20, 15 was applied");
    }

    /// A post-EMA factor above 1 (a DSL `dampen 3`) used to push the score to 300. It is clamped,
    /// and the level is re-banded from the adjusted score.
    #[test]
    fn scale_clamps_and_rebands() {
        let mut f = fuse_parts([(K::A, 1.0)], |_| 1.0, 0.0, &mut Ema::new(), 0.5);
        f.scale(3.0);
        assert_eq!(f.score, 100.0);
        assert_eq!(f.level, 3);
        assert!(f.clipped);

        let mut f = fuse_parts([(K::A, 0.8)], |_| 1.0, 0.0, &mut Ema::new(), 0.5);
        assert_eq!(f.level, 3);
        f.scale(0.5);
        assert!((f.score - 40.0).abs() < 1e-9);
        assert_eq!(f.level, 1, "the level follows the damped score");
        assert!(!f.clipped);
        f.scale(f64::NAN);
        assert!((f.score - 40.0).abs() < 1e-9, "a NaN factor is ignored");
        f.scale(-1.0);
        assert_eq!(f.score, 0.0);
        assert_eq!(f.level, 0);
    }

    /// Each factor is finite, their product is not: `1e200 * 1e200` overflows, and on a smoothed
    /// score of 0 the result used to be `0 * inf`, a NaN the clamp let through. The second factor
    /// is refused: the first stays applied, the score stays finite and in band.
    #[test]
    fn two_huge_factors_keep_the_score_finite() {
        let mut f = fuse_parts([(K::A, 0.0)], |_| 1.0, 0.0, &mut Ema::new(), 0.5);
        assert_eq!(f.smoothed, 0.0);
        f.scale(1e200);
        assert_eq!(f.factor, 1e200, "a finite product is applied");
        assert_eq!(f.score, 0.0);
        assert!(!f.clipped);
        f.scale(1e200);
        assert!(f.score.is_finite());
        assert_eq!(f.score, 0.0);
        assert_eq!(f.level, 0);
        assert_eq!(
            f.factor, 1e200,
            "the overflowing factor is refused, not saturated"
        );
        assert!(f.clipped, "a refused factor is flagged");
    }

    /// `factor` is documented as the product of the applied factors; nothing pinned it.
    #[test]
    fn factor_is_the_product_of_the_applied_factors() {
        let mut f = fuse_parts([(K::A, 0.5)], |_| 1.0, 0.0, &mut Ema::new(), 0.5);
        assert_eq!(f.factor, 1.0, "no factor applied yet");
        f.scale(0.5);
        f.scale(0.8);
        assert_eq!(f.factor, 0.5 * 0.8);
        assert_eq!(f.score, f.smoothed * f.factor, "the explanation adds up");
        assert!(!f.clipped);
    }
}
