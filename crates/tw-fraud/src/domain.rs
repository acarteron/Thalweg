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
use tw_core::{Domain, Ema, PageHinkley, Part, RulePack, RuleTrigger, fuse, fuse_parts};
use tw_lang::{CompiledPack, EvalCtx, Snapshot, Timebase};

const WINDOW_CAP: usize = 50;

/// What scoring one transaction produces: the decision score, the formula's intermediate steps
/// (so the explanation adds up), the weighted parts, the keyed triggers (hand-written path) and
/// the ids of the fired DSL rules (DSL path).
struct Scored {
    score: f64,
    base: f64,
    bonus: f64,
    smoothed: f64,
    factor: f64,
    clipped: bool,
    parts: Vec<Part<Indicator>>,
    triggers: Vec<RuleTrigger<Indicator>>,
    dsl_fired: Vec<String>,
}

impl Scored {
    fn from_fused(
        fused: tw_core::Fused<Indicator>,
        triggers: Vec<RuleTrigger<Indicator>>,
        dsl_fired: Vec<String>,
    ) -> Self {
        Scored {
            score: fused.score,
            base: fused.base,
            bonus: fused.bonus,
            smoothed: fused.smoothed,
            factor: fused.factor,
            clipped: fused.clipped,
            parts: fused.parts,
            triggers,
            dsl_fired,
        }
    }
}

/// The DSL evaluation context for one transaction: its marker values plus the rolling window of
/// recent per-transaction snapshots (for windowed and temporal rules). Reads only
/// already-computed values - the DSL never recomputes a marker.
struct DslCtx<'a> {
    markers: [f64; 7],
    drift_rising: bool,
    window: &'a [Snapshot],
    seconds: i64,
    /// Whether `window` still holds every transaction: false once `WINDOW_CAP` has trimmed it,
    /// so the evaluator does not read a state holding on the oldest retained transaction as an
    /// edge (see `EvalCtx::window_is_complete`).
    complete: bool,
}

impl EvalCtx for DslCtx<'_> {
    fn window_is_complete(&self) -> bool {
        self.complete
    }
    fn marker(&self, idx: usize) -> f64 {
        self.markers.get(idx).copied().unwrap_or(0.0)
    }
    fn drift_rising(&self) -> bool {
        self.drift_rising
    }
    fn window(&self) -> &[Snapshot] {
        self.window
    }
    fn now_seconds(&self) -> i64 {
        self.seconds
    }
}

/// Everything the fraud domain remembers per card. The core stores it opaquely; callers
/// read the public fields (e.g. `first_flag_ts`) via `Engine::state`.
#[derive(Default)]
pub struct FraudState {
    pub window: VecDeque<TxRecord>,
    pub ema: Ema,
    pub drift: PageHinkley,
    /// Ground-truth fraud time (for backtests): the earliest `FraudLabel` event.
    pub fraud_label_ts: Option<i64>,
    /// First transaction time at which the card reached an actionable level.
    pub first_flag_ts: Option<i64>,
    /// Purchases dropped because they were older than the last one scored. The window indicators
    /// measure time elapsed since earlier transactions, so a late one would read as a burst (it
    /// passes every "within the last hour" test) or as impossible travel (a negative gap), and it
    /// is counted here instead: a non-zero value means the feed is not ordered per card.
    pub late_events: u64,
    /// Recent per-transaction snapshots, for the DSL's windowed / temporal rules. Only populated
    /// when the domain is DSL-driven; the hand-written path does not use it.
    dsl_window: VecDeque<Snapshot>,
    /// Set once `dsl_window` has dropped its oldest transaction: from then on its first entry has
    /// a predecessor the evaluator cannot see, and must not be read as an edge.
    dsl_window_trimmed: bool,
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
    /// Optional DSL-compiled pack. When set, scoring uses it (bonus + dampen via the tree-walker)
    /// instead of the hand-written `rules`. `None` reproduces the original behaviour byte for byte.
    dsl: Option<CompiledPack>,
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
            dsl: None,
            weights: cfg.weights,
            ema_alpha: cfg.ema_alpha,
        }
    }

    /// Builds a domain that scores via a DSL-compiled rule pack (e.g. compiled from
    /// `rules/fraud.rules`) rather than the hand-written `default_pack`. The snapshots it feeds
    /// the pack are stamped with the transaction's epoch seconds, so the pack must use the default
    /// `timebase seconds`.
    pub fn from_dsl(cfg: FraudConfig, pack: CompiledPack) -> Self {
        Fraud {
            dsl: Some(pack),
            ..Self::from_config(cfg)
        }
    }

    /// Compiles DSL source against the fraud indicator registry and builds a DSL-driven domain.
    /// This is the runtime rule-loading entry point: hand it rule text read at runtime. A pack that
    /// counts more transactions back than the 50 kept is refused
    /// ([`tw_lang::CompileDslError::Window`]), and so are another `timebase` than seconds and a rule
    /// on a population quantile, which this domain has no table for. [`Self::from_dsl`] leaves
    /// these checks ([`CompiledPack::check_domain`]) to the caller.
    pub fn from_dsl_str(cfg: FraudConfig, src: &str) -> Result<Self, tw_lang::CompileDslError> {
        let pack = tw_lang::compile_str(src, &rules::FraudRegistry)?;
        // Transactions have no cadence, so only what the pack counts in transactions is checked.
        pack.check_domain(Timebase::Seconds, WINDOW_CAP, None)?;
        Ok(Self::from_dsl(cfg, pack))
    }

    /// Scores one transaction, returning the score, the weighted parts, the keyed triggers and the
    /// ids of the fired DSL rules. Two paths, selected by whether a DSL pack is loaded (the same
    /// split as gambling's `score_day`, minus the corroboration gate fraud does not have):
    ///
    /// - hand-written (`dsl` is `None`): [`fuse`] over [`RulePack`], byte-identical to before.
    /// - DSL-driven: the same weighted base, with the bonus and the dampener from the compiled
    ///   pack's tree-walker over an [`EvalCtx`] whose window holds this transaction's snapshot.
    fn score_tx(
        &self,
        st: &mut FraudState,
        values: &[(Indicator, f64)],
        ts: i64,
        drift_rising: bool,
    ) -> Scored {
        let Some(pack) = &self.dsl else {
            let mut fused = fuse(
                values,
                |ind| self.weights[ind.idx()],
                &self.rules,
                &mut st.ema,
                self.ema_alpha,
            );
            let triggers = std::mem::take(&mut fused.triggers);
            return Scored::from_fused(fused, triggers, Vec::new());
        };
        let mut markers = [0.0_f64; 7];
        for &(ind, value) in values {
            markers[ind.idx()] = value;
        }
        st.dsl_window.push_back(Snapshot {
            seconds: ts,
            markers: markers.to_vec(),
            drift_rising,
            fired_in_run: Vec::new(),
        });
        let fired = pack.fired_in_run(&DslCtx {
            markers,
            drift_rising,
            window: st.dsl_window.make_contiguous(),
            seconds: ts,
            complete: !st.dsl_window_trimmed,
        });
        if let Some(now) = st.dsl_window.back_mut() {
            now.fired_in_run = fired;
        }
        while st.dsl_window.len() > WINDOW_CAP {
            st.dsl_window.pop_front();
            st.dsl_window_trimmed = true;
        }
        let window: Vec<Snapshot> = st.dsl_window.iter().cloned().collect();
        let ctx = DslCtx {
            markers,
            drift_rising,
            window: &window,
            seconds: ts,
            complete: !st.dsl_window_trimmed,
        };
        let out = pack.evaluate(&ctx);
        // Same formula as the hand-written path, with the pack's bonus and dampener.
        let mut fused = fuse_parts(
            values.iter().copied(),
            |ind| self.weights[ind.idx()],
            out.bonus,
            &mut st.ema,
            self.ema_alpha,
        );
        fused.scale(out.dampen);
        let dsl_fired = out
            .fired
            .iter()
            .map(|f| pack.explain(f, &ctx).id.to_string())
            .collect();
        // Keyed triggers stay empty on the DSL path: a compound rule is not keyed by a single
        // indicator. `dsl_fired` names what fired instead.
        Scored::from_fused(fused, Vec::new(), dsl_fired)
    }

    fn assess(&self, st: &mut FraudState, rec: TxRecord) -> Assessment {
        let iv = indicators::compute(&st.window, &rec);
        st.drift.update(rec.amount, st.tx_index as i64);
        let drift_signal = st.drift.last_signal_at();
        let drift_rising = drift_signal == Some(st.tx_index as i64);

        let Scored {
            score,
            base,
            bonus,
            smoothed,
            factor,
            clipped,
            parts,
            triggers,
            dsl_fired,
        } = self.score_tx(st, &iv.values, rec.ts, drift_rising);
        let contributions = parts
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
        let level = tw_core::level_of(score);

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
            score,
            level,
            base,
            bonus,
            smoothed,
            factor,
            clipped,
            contributions,
            triggers,
            dsl_fired,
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
                // First label wins: a repeated confirmation must not move the fraud time
                // later and inflate the lead (`min` also tolerates out-of-order labels).
                st.fraud_label_ts = Some(st.fraud_label_ts.map_or(ev.ts, |x| x.min(ev.ts)));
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

    /// Runs a synthetic profile through the Engine, scoring with the shipped `fraud.rules` pack.
    fn run_dsl(profile: Profile) -> Vec<Assessment> {
        let dom = Fraud::from_dsl_str(FraudConfig::default(), rules::DSL_SOURCE)
            .unwrap_or_else(|e| panic!("fraud.rules must compile: {e}"));
        let mut eng = Engine::new(dom);
        synthetic::generate(profile)
            .into_iter()
            .filter_map(|ev| eng.ingest(ev))
            .collect()
    }

    /// The transaction indices at which rule `id` fired.
    fn fires(run: &[Assessment], id: &str) -> Vec<u64> {
        run.iter()
            .filter(|a| a.dsl_fired.iter().any(|f| f == id))
            .map(|a| a.tx_index)
            .collect()
    }

    #[test]
    fn dsl_legit_card_triggers_no_compound_rule() {
        // The steady card's first visit to its second merchant (tx2) is a lone novel merchant
        // hours after the previous transaction: not a spree. Nor does it ever probe.
        let run = run_dsl(Profile::Legit);
        for id in [
            "new_payee_spree",
            "card_testing_burst",
            "probing_then_spend",
        ] {
            assert_eq!(fires(&run, id), Vec::<u64>::new(), "{id} on the legit card");
        }
        assert!(
            run.iter().all(|a| a.level <= 1),
            "legit card stays below actionable"
        );
    }

    #[test]
    fn dsl_probe_then_spend_fires_at_the_right_transactions() {
        // Fraud card: tx0..17 steady, tx18..21 micro authorizations two minutes apart on a new
        // merchant/device (card-testing reaches 0.50 at tx20, 0.67 at tx21), then tx22.. large
        // foreign charges on another new merchant (tx22: amount-anomaly 1.0, card-testing 0.67).
        let run = run_dsl(Profile::Fraud);
        let ct = |i: usize| run[i].contributions[Indicator::CardTesting.idx()].value;
        assert!(ct(20) >= 0.35 && ct(21) >= 0.35 && ct(19) < 0.35);

        // Card-testing high on two consecutive authorizations: first at the fourth probe.
        assert_eq!(fires(&run, "card_testing_burst").first(), Some(&21));
        // The first large charge after the probes, and not before it.
        assert_eq!(fires(&run, "probing_then_spend").first(), Some(&22));
        // Merchant 99 (tx18) then merchant 77 (tx22), eight minutes apart: the spree fires on the
        // second first-time merchant, exactly once.
        assert_eq!(fires(&run, "new_payee_spree"), vec![22]);
    }

    #[test]
    fn dsl_spree_counts_back_to_back_novel_merchants_within_the_span() {
        // Two first-time merchants on CONSECUTIVE transactions form one run of the novelty signal
        // (a single rise), so the spree must still see the second one - but only when the two are
        // close in time.
        use crate::event::{Amount, Transaction, TxKind};
        let tx = |ts: i64, merchant: u16| Transaction {
            card: "c".to_string(),
            ts,
            kind: TxKind::Purchase {
                amount: Amount(4_000),
                merchant,
                country: 250,
                device: 1,
            },
        };
        let spree_at = |gap: i64| {
            let dom = Fraud::from_dsl_str(FraudConfig::default(), rules::DSL_SOURCE).unwrap();
            let mut eng = Engine::new(dom);
            let mut evs: Vec<Transaction> = (0..6).map(|i| tx(i * 21_600, 5)).collect();
            evs.push(tx(200_000, 40));
            evs.push(tx(200_000 + gap, 41));
            let run: Vec<Assessment> = evs.into_iter().filter_map(|e| eng.ingest(e)).collect();
            fires(&run, "new_payee_spree")
        };
        assert_eq!(
            spree_at(120),
            vec![7],
            "two new merchants two minutes apart"
        );
        assert_eq!(
            spree_at(21_600),
            Vec::<u64>::new(),
            "six hours apart is no spree"
        );
    }

    #[test]
    fn dsl_path_matches_the_hand_written_path_until_a_compound_rule_fires() {
        // The DSL's simple rules are default_pack(); so as long as no DSL-only rule has fired, the
        // DSL-driven domain must score exactly like the hand-written one.
        let simple: Vec<&str> = rules::default_pack().rules.iter().map(|r| r.id).collect();
        for profile in [Profile::Legit, Profile::Fraud] {
            let dsl = run_dsl(profile);
            let mut eng = Engine::new(Fraud::new());
            let hand: Vec<Assessment> = synthetic::generate(profile)
                .into_iter()
                .filter_map(|ev| eng.ingest(ev))
                .collect();
            assert_eq!(dsl.len(), hand.len());
            for (d, h) in dsl.iter().zip(&hand) {
                let hand_ids: Vec<&str> = h.triggers.iter().map(|t| t.id).collect();
                let dsl_simple: Vec<&str> = d
                    .dsl_fired
                    .iter()
                    .map(String::as_str)
                    .filter(|id| simple.contains(id))
                    .collect();
                assert_eq!(dsl_simple, hand_ids, "{profile:?} tx{}", d.tx_index);
                if d.dsl_fired.len() > dsl_simple.len() {
                    break; // a compound rule added its bonus: the EMA diverges from here on
                }
                assert_eq!(d.score, h.score, "{profile:?} tx{}", d.tx_index);
            }
        }
    }

    #[test]
    fn a_repeated_fraud_label_keeps_the_first() {
        let mut eng = Engine::new(Fraud::new());
        for ts in [5_000, 50_000] {
            eng.ingest(Transaction {
                card: "c".to_string(),
                ts,
                kind: TxKind::FraudLabel,
            });
        }
        assert_eq!(eng.state("c").and_then(|s| s.fraud_label_ts), Some(5_000));
    }

    /// A rule that looks further back than the snapshots kept could never fire: refused at load.
    #[test]
    fn a_pack_that_outreaches_the_window_is_refused() {
        let load = |span: &str| {
            let src = format!(
                "rule r:\n when velocity high over the last {span}\n then add 1 points\n because \"x\"\n"
            );
            Fraud::from_dsl_str(FraudConfig::default(), &src)
        };
        assert!(load("50 events").is_ok());
        let err = load("51 events").err().expect("one too many");
        assert!(matches!(
            err,
            tw_lang::CompileDslError::Window {
                needed: 51,
                retained: 50
            }
        ));
    }

    /// The snapshots are stamped in seconds and no population table is calibrated: a pack written
    /// for another axis would mean something else in silence, and a quantile would never fire.
    #[test]
    fn a_pack_this_domain_cannot_honour_is_refused() {
        let load = |head: &str, when: &str| {
            let src = format!("{head}rule r:\n when {when}\n then add 1 points\n because \"x\"\n");
            Fraud::from_dsl_str(FraudConfig::default(), &src).map(|_| ())
        };
        assert!(
            load(
                "timebase seconds\n",
                "velocity high over the last 2 seconds"
            )
            .is_ok()
        );
        for (axis, span) in [("milliseconds", "2 seconds"), ("units", "2 units")] {
            let err = load(
                &format!("timebase {axis}\n"),
                &format!("velocity high over the last {span}"),
            )
            .expect_err(axis);
            assert!(err.to_string().contains("timebase"), "{err}");
        }
        let err = load("", "velocity above population quantile 0.9").expect_err("quantile");
        assert!(err.to_string().contains("'r'"), "{err}");
    }
}
