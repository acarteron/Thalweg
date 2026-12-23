//! Generic rule engine. A rule fires when a keyed signal crosses a threshold, producing a
//! named, justifiable trigger and a bounded bonus. Domain-agnostic: the key `K` is
//! whatever the domain keys its signals by (its indicator type, a metric id, ...). The
//! `.rules` DSL (`tw-lang`) lowers its simple rules to this shape.

#[derive(Clone, Copy, Debug)]
pub struct Rule<K> {
    pub id: &'static str,
    pub key: K,
    pub threshold: f64,
    pub bonus: f64,
    pub reason: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct RuleTrigger<K> {
    pub id: &'static str,
    pub key: K,
    pub value: f64,
    pub bonus: f64,
    pub reason: &'static str,
}

#[derive(Clone, Debug)]
pub struct RulePack<K> {
    pub rules: Vec<Rule<K>>,
    pub bonus_cap: f64,
}

impl<K: Copy + Eq> RulePack<K> {
    /// Evaluates the pack against keyed values (e.g. a domain's indicator vector).
    /// Returns the fired triggers and the total bonus, capped at `bonus_cap` and floored at 0.
    /// Each trigger reports its rule's own bonus, so their sum can exceed the returned total:
    /// the difference is the cap at work.
    ///
    /// A rule whose key is ABSENT from `values` does not fire: an indicator nobody computed is
    /// not an indicator at 0, and a rule with a threshold at or below 0 would otherwise fire on
    /// it. Keys must be unique (checked in debug builds): the fusion sums every entry, so a
    /// duplicated key would count twice there and once here.
    ///
    /// Non-finite numbers are not evidence, as everywhere in the core. A fired rule whose bonus
    /// is not finite is still reported as a trigger (it did cross its threshold, and the
    /// explanation should say so, bonus as declared) but adds nothing to the total: a NaN bonus
    /// used to turn the total into the full cap through `f64::min`. A `bonus_cap` that is not
    /// finite caps at 0: a cap is a declared bound, a NaN one used to disable capping altogether,
    /// and the safe side of a bound that is not a number is no bonus. Either way the triggers'
    /// own bonuses no longer sum to the total, which [`crate::fuse`] reports as `clipped`. The
    /// fields are public and the packs are struct literals, so there is no constructor to refuse
    /// these at.
    pub fn evaluate(&self, values: &[(K, f64)]) -> (Vec<RuleTrigger<K>>, f64) {
        debug_assert!(
            values
                .iter()
                .enumerate()
                .all(|(i, (k, _))| values[..i].iter().all(|(prev, _)| prev != k)),
            "RulePack::evaluate: duplicate key in the value vector"
        );
        let mut triggers = Vec::new();
        let mut bonus = 0.0;
        for r in &self.rules {
            let Some(value) = values.iter().find(|(k, _)| *k == r.key).map(|(_, v)| *v) else {
                continue;
            };
            if value >= r.threshold {
                triggers.push(RuleTrigger {
                    id: r.id,
                    key: r.key,
                    value,
                    bonus: r.bonus,
                    reason: r.reason,
                });
                if r.bonus.is_finite() {
                    bonus += r.bonus;
                }
            }
        }
        let cap = if self.bonus_cap.is_finite() {
            self.bonus_cap
        } else {
            0.0
        };
        (triggers, bonus.min(cap).max(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(threshold: f64, bonus: f64) -> RulePack<u8> {
        RulePack {
            bonus_cap: 20.0,
            rules: vec![Rule {
                id: "r",
                key: 1,
                threshold,
                bonus,
                reason: "x",
            }],
        }
    }

    #[test]
    fn an_absent_key_does_not_fire() {
        let (triggers, bonus) = pack(0.0, 5.0).evaluate(&[(2, 0.9)]);
        assert!(triggers.is_empty(), "key 1 was never computed");
        assert_eq!(bonus, 0.0);
        let (triggers, _) = pack(0.0, 5.0).evaluate(&[(1, 0.0)]);
        assert_eq!(triggers.len(), 1, "a present 0 still meets a 0 threshold");
    }

    #[test]
    fn the_total_bonus_is_capped_and_floored() {
        let (triggers, bonus) = pack(0.5, 30.0).evaluate(&[(1, 0.9)]);
        assert_eq!(triggers[0].bonus, 30.0, "the trigger keeps its own bonus");
        assert_eq!(bonus, 20.0, "the total is capped");
        let (_, bonus) = pack(0.5, -30.0).evaluate(&[(1, 0.9)]);
        assert_eq!(bonus, 0.0, "the total is floored");
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "duplicate key")]
    fn a_duplicate_key_is_caught_in_debug() {
        pack(0.5, 5.0).evaluate(&[(1, 0.1), (1, 0.9)]);
    }

    /// `NaN.min(cap)` is `cap`: a NaN bonus used to be worth the whole cap. It is still a trigger
    /// (the threshold was crossed) but contributes nothing; the other rule's bonus is the total.
    #[test]
    fn a_non_finite_rule_bonus_does_not_contribute() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut p = pack(0.5, bad);
            p.rules.push(Rule {
                id: "ok",
                key: 2,
                threshold: 0.5,
                bonus: 3.0,
                reason: "y",
            });
            let (triggers, bonus) = p.evaluate(&[(1, 0.9), (2, 0.9)]);
            assert_eq!(triggers.len(), 2, "{bad}: the rule still fires");
            assert_eq!(bonus, 3.0, "{bad}: only the finite bonus counts");
            let (_, alone) = pack(0.5, bad).evaluate(&[(1, 0.9)]);
            assert_eq!(alone, 0.0, "{bad}: a non-finite bonus alone is no bonus");
        }
    }

    /// `bonus.min(NaN)` is `bonus`: a NaN cap used to be no cap at all. It caps at 0 instead.
    #[test]
    fn a_non_finite_cap_caps_at_zero() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut p = pack(0.5, 5.0);
            p.bonus_cap = bad;
            let (triggers, bonus) = p.evaluate(&[(1, 0.9)]);
            assert_eq!(triggers.len(), 1, "{bad}: the trigger is still reported");
            assert_eq!(triggers[0].bonus, 5.0);
            assert_eq!(
                bonus, 0.0,
                "{bad}: a cap that is not a number allows no bonus"
            );
        }
    }
}
