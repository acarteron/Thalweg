//! Generic score fusion: the shared mechanism every domain uses to turn a vector of keyed
//! `0..=1` signals into a smoothed, banded score with traceable provenance. Domain-agnostic
//! like the rest of the toolkit: the key `K` is whatever the domain keys its signals by, and
//! what each value means is the domain's business. This is the formula that was duplicated
//! in each domain's assessment step.
//!
//! base = sum(value * weight)  ->  raw = (base * 100 + capped rule bonus) clamped to 100
//!     ->  score = EMA(raw)  ->  level = banding(score)

use crate::{Ema, RulePack, RuleTrigger, level_of};

/// One key's weighted share of the score (the raw material for a domain's explanation).
#[derive(Clone, Copy, Debug)]
pub struct Part<K> {
    pub key: K,
    pub value: f64,
    pub weight: f64,
    pub contribution: f64,
}

/// The outcome of fusing a keyed signal vector.
#[derive(Clone, Debug)]
pub struct Fused<K> {
    pub score: f64,
    pub level: u8,
    pub base: f64,
    pub bonus: f64,
    pub parts: Vec<Part<K>>,
    pub triggers: Vec<RuleTrigger<K>>,
}

/// Fuses keyed values into a score. Each value is weighted (via `weight`) and summed into a
/// base scaled to `0..100`; the `rules` add a capped bonus; the raw total is clamped to 100,
/// smoothed through `ema` with `ema_alpha`, and banded into a level by [`level_of`]. A domain
/// that needs different banding can ignore `level` and re-band `score` itself.
pub fn fuse<K: Copy + Eq>(
    values: &[(K, f64)],
    weight: impl Fn(K) -> f64,
    rules: &RulePack<K>,
    ema: &mut Ema,
    ema_alpha: f64,
) -> Fused<K> {
    let (triggers, bonus) = rules.evaluate(values);

    let mut base = 0.0;
    let mut parts = Vec::with_capacity(values.len());
    for &(key, value) in values {
        let w = weight(key);
        let contribution = value * w;
        base += contribution;
        parts.push(Part {
            key,
            value,
            weight: w,
            contribution,
        });
    }

    let raw = (base * 100.0 + bonus).min(100.0);
    let score = ema.update(raw, ema_alpha);
    let level = level_of(score);

    Fused {
        score,
        level,
        base,
        bonus,
        parts,
        triggers,
    }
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
    }

    #[test]
    fn raw_score_is_clamped_to_100() {
        let rules: RulePack<K> = RulePack {
            bonus_cap: 50.0,
            rules: vec![],
        };
        let mut ema = Ema::new();
        let f = fuse(&[(K::A, 1.0)], |_| 1.0, &rules, &mut ema, 1.0);
        assert!((f.score - 100.0).abs() < 1e-9);
    }
}
