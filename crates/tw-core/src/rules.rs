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
    /// Returns the fired triggers and the capped total bonus.
    pub fn evaluate(&self, values: &[(K, f64)]) -> (Vec<RuleTrigger<K>>, f64) {
        let mut triggers = Vec::new();
        let mut bonus = 0.0;
        for r in &self.rules {
            let value = values
                .iter()
                .find(|(k, _)| *k == r.key)
                .map(|(_, v)| *v)
                .unwrap_or(0.0);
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
        (triggers, bonus.min(self.bonus_cap))
    }
}
