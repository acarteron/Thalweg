//! Generic rule engine. A rule fires when a keyed signal crosses a threshold, producing a
//! named, justifiable trigger and a bounded bonus. Domain-agnostic: the key `K` is
//! whatever the domain keys its signals by (its indicator type, a metric id, ...). A
//! future DSL (Maloya lineage) would compile to a `RulePack`.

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
                bonus += r.bonus;
            }
        }
        (triggers, bonus.min(self.bonus_cap).max(0.0))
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
}
