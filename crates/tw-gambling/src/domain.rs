//! The gambling [`Domain`] implementation. This is where everything the core deliberately
//! does not know lives: bucketing the timestamped stream into days, accumulating per-day
//! features, and on each day close computing indicators, drift, the weighted score and the
//! message. It composes the core's domain-agnostic primitives (Page-Hinkley, EMA, the rule
//! engine, level banding) but owns the meaning and the flow.

use crate::assessment::{Assessment, Contribution};
use crate::event::{EventKind, PlayerEvent, SECONDS_PER_DAY, gaming_day_of};
use crate::features::DailyFeatures;
use crate::indicators::{self, Indicator, IndicatorVector};
use crate::{messages, rules};
use std::collections::VecDeque;
use std::num::NonZeroU32;
use tw_core::{Domain, Ema, PageHinkley, Part, RulePack, RuleTrigger, fuse, fuse_parts};
use tw_lang::{CompiledPack, EvalCtx, Snapshot, Timebase};

/// Calendar days of per-day features kept. The history holds ONE entry per calendar day (days
/// without any event are padded in as zero-activity days, see `Domain::ingest`), so every window
/// the indicators read by position is a window of calendar days.
const HISTORY_CAP: usize = 180;

/// Recent per-day indicator snapshots kept for the DSL's windowed rules (`... sustained over N
/// days`). A few weeks is ample for the gambling rule pack; capped so state stays bounded.
const DSL_WINDOW_CAP: usize = 32;

/// What scoring one day produces: the decision score, the formula's intermediate steps (so the
/// explanation adds up), the weighted parts, the keyed triggers (hand-written path) and the ids
/// of the fired DSL rules (DSL path).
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

/// An indicator value at or above this counts as "elevated" for the corroboration gate.
const CORROBORATION_FLOOR: f64 = 0.40;

/// Consecutive active days the exposure band must stay at/above actionable before the chronic-
/// exposure channel raises a SUSTAINED alert. Chronic exposure is by definition not a one-day
/// event, so a single crossing does not flag it. Matches the default sustain length used by the
/// per-user report; uncalibrated.
const EXPOSURE_SUSTAIN: u32 = 3;

/// Score multiplier applied when the elevated indicators are ALL static "level" markers (how
/// much / how broadly the account plays) with no trajectory/escalation marker among them. A
/// heavy-but-stable recreational player saturates the level markers (frequent, broad,
/// irregular stakes) indefinitely without any worsening; that is a profile, not a problem.
/// The project thesis is "rules for the acute, per-individual DRIFT for the slow" - so an
/// actionable signal should be carried by a change/escalation marker, not by level alone. The
/// literature agrees no single marker is predictive of problem gambling on its own - only
/// combinations are (Braverman & Shaffer 2012, bwin).
///
/// This is the ONLY corroboration case that is unambiguously recall-protective: a level-only
/// elevation cannot be an acute event (an acute loss / deposit chase, or a rising drift, all
/// light a TRAJECTORY marker), so damping it never delays a genuine acute or escalating
/// detection. (We deliberately do NOT damp a lone TRAJECTORY spike: a chaser's first big-loss
/// day is exactly a lone `Losses` spike we want to catch fast.) Kept just under the 45/20 band
/// ratio so a level-only signal lands in "watch" rather than "actionable".
const LEVEL_ONLY_FACTOR: f64 = 0.7;

/// True for the trajectory / escalation / direct-RG markers, whose elevation indicates a
/// CHANGE in (or an explicit signal about) the account rather than a steady playing style.
/// The complement - Frequency, MultiProduct, DepositWithdrawalRatio - are static "level" markers
/// that a stable player saturates without any worsening (a high deposit-to-withdrawal imbalance
/// is a standing money-management pattern, not a change, so it corroborates rather than fires
/// alone). Variability now sits in the trajectory set: it is computed
/// baseline-relative (a RISE in irregularity above the account's own norm), so a chronically
/// irregular-but-stable player no longer saturates it - the same reasoning that put Intensity
/// on this side. DeclinedDeposit is a trajectory marker as well: a decline is an acute event
/// (funds exhausted while trying to keep playing), not a steady style, so it must be able to
/// carry an alert on its own rather than be damped by the level-only gate.
fn is_trajectory(ind: Indicator) -> bool {
    matches!(
        ind,
        Indicator::Losses
            | Indicator::Deposits
            | Indicator::Intensity
            | Indicator::Drift
            | Indicator::Variability
            | Indicator::Moderator
            | Indicator::DeclinedDeposit
    )
}

/// Corroboration gate (see [`LEVEL_ONLY_FACTOR`]). Returns a score multiplier from the shape of
/// the elevated (>= [`CORROBORATION_FLOOR`]) indicator set: if at least one indicator is elevated
/// but they are ALL static level markers (no trajectory marker among them), the score is damped;
/// otherwise it is untouched. A support of 0 with an actionable score means many sub-floor signals
/// (itself a breadth of corroboration), so it is left alone - only the level-only case is damped.
fn corroboration_factor(values: &[(Indicator, f64)]) -> f64 {
    let mut any_elevated = false;
    let mut any_trajectory = false;
    for &(k, v) in values {
        if v >= CORROBORATION_FLOOR {
            any_elevated = true;
            any_trajectory |= is_trajectory(k);
        }
    }
    if any_elevated && !any_trajectory {
        LEVEL_ONLY_FACTOR
    } else {
        1.0
    }
}

/// The DSL evaluation context for one closed day: today's marker values plus the rolling window
/// of recent days (for `sustained over N days` rules) and the drift-detector state. Reads only
/// already-computed values - the DSL never recomputes a marker.
struct DslCtx<'a> {
    markers: [f64; 10],
    drift_rising: bool,
    window: &'a [Snapshot],
    seconds: i64,
    /// Whether `window` still holds every closed day: false once `DSL_WINDOW_CAP` has trimmed
    /// it, so the evaluator does not read a state holding on the oldest retained day as an edge
    /// (see `EvalCtx::window_is_complete`).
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

/// Everything the gambling domain remembers per account. The core stores it opaquely;
/// callers read the public fields (e.g. `first_flag_day`) via `Engine::state`.
#[derive(Default)]
pub struct GamblingState {
    pub history: VecDeque<DailyFeatures>,
    pub drift: PageHinkley,
    pub ema: Ema,
    /// Set by a `SelfExclusion` event and never cleared (the canonical model has no "exclusion
    /// lifted" event). Surfaced on every later [`Assessment`] (`self_excluded`), which also
    /// switches the player-facing message to the self-excluded one: scoring is unchanged.
    pub self_excluded: bool,
    /// Ground-truth intervention day (for backtests): the earliest `RgIntervention` event.
    pub intervention_day: Option<i64>,
    /// First day the account reached an actionable DRIFT level (unchanged meaning: the drift
    /// channel only). The exposure channel and the combined alert are tracked separately below.
    ///
    /// It can be a day without any event, closed as a zero-activity day when the next event
    /// arrived (see `close_missing_days`), scored exactly like an explicit empty day so a sparse
    /// feed and its densified twin agree. Such a day is reported in the `gap_days` of the
    /// assessment emitted in the same call, so the day named here is always a day the output
    /// shows (pinned by `a_first_flag_on_an_empty_day_is_a_day_the_output_shows`).
    pub first_flag_day: Option<i64>,
    /// First day the chronic-exposure channel raised a SUSTAINED actionable alert (the exposure
    /// band held for `EXPOSURE_SUSTAIN` (3) consecutive active days - see `close_and_assess`).
    pub first_exposure_day: Option<i64>,
    /// First day EITHER channel reached actionable (the combined alert: drift OR exposure).
    pub first_alert_day: Option<i64>,
    /// Consecutive active days the exposure band has been at/above actionable (for the sustained
    /// alert). Reset to 0 on any day below the band and on any day without play (an explicit
    /// zero day or a missing one alike: a gap breaks consecutiveness).
    exposure_run: u32,
    /// Set once this account's source has shown it carries withdrawal data (see
    /// [`DailyFeatures::withdrawals_known`]). Never reset: a source does not stop recording them.
    withdrawals_known: bool,
    /// Recent per-day indicator snapshots, for the DSL's windowed rules. Only populated when the
    /// domain is DSL-driven; the hand-written path does not use it.
    dsl_window: VecDeque<Snapshot>,
    /// Set once `dsl_window` has dropped its oldest day: from then on its first entry has a
    /// predecessor the evaluator cannot see, and must not be read as an edge.
    dsl_window_trimmed: bool,
    /// Events dropped because their day was already closed or older than the open one. The day
    /// a late event belongs to has either been assessed (its drift and smoothing updates cannot
    /// be undone) or was skipped, and folding it into the open day would misattribute it, so it
    /// is counted here instead: a non-zero value means the feed is not ordered per account.
    pub late_events: u64,
    account: String,
    cur_day: Option<i64>,
    /// The last day closed (by a later day, `flush` or `advance_to`). A closed day is final:
    /// events for it or anything earlier are late.
    closed_through: Option<i64>,
    acc: DailyFeatures,
}

impl GamblingState {
    /// Records an intervention label. The label is the FIRST intervention: a later one must not
    /// push it back and inflate the lead, so the earliest day wins, whatever order the labels
    /// arrive in (a late one reaches here too, see `Domain::ingest`).
    fn record_intervention(&mut self, day: i64) {
        self.intervention_day = Some(self.intervention_day.map_or(day, |x| x.min(day)));
    }
}

/// Tunable engine configuration: the indicator weight vector and the EMA smoothing. Held
/// separately (like the fraud domain's `FraudConfig`) so a calibration pass can vary it
/// without touching the scoring code, and so a caller can pick a named weighting profile.
#[derive(Clone, Debug)]
pub struct GamblingConfig {
    /// Weights per indicator, indexed by `Indicator::idx()`. Should sum to 1.0.
    pub weights: [f64; 10],
    /// EMA smoothing applied to the per-day raw score.
    pub ema_alpha: f64,
    /// The source is known to record withdrawals for every account (e.g. a full payments feed).
    /// When set, every account reads as withdrawal-carrying from its first day, so an account
    /// that deposits and has never withdrawn is the imbalance it looks like. When unset (the
    /// default), an account only becomes withdrawal-carrying on its first `Withdrawal` event or a
    /// `DailyActivity` that declares `withdrawals`, which is the safe reading for aggregates
    /// without a withdrawal column but stays blind to a never-withdrawn account.
    pub withdrawals_recorded: bool,
    /// Seconds added to each event timestamp before it is bucketed into a gaming day (see
    /// [`PlayerEvent::gaming_day`]): the operator's local UTC offset minus its gaming-day cutoff.
    /// 0 (the default) buckets in plain UTC days, which splits a late-night European session at
    /// UTC midnight and halves its per-day loss/deposit signal.
    pub day_offset_secs: i64,
}

impl GamblingConfig {
    /// Behavioural-led profile (the logged 2026-06 revision, the project default). Evidence-
    /// DIRECTED, not validated: every number still needs calibration against a real proxy
    /// label. The literature is consistent that behavioral pattern markers outweigh raw
    /// monetary magnitude:
    ///   - Hopfgartner/Auer/Griffiths/Helic 2022 (n=25,720, 6 countries): amounts
    ///     bet/lost/deposited lose statistical significance once behavioral features are
    ///     present; deposits-per-session and game-type breadth carry the signal.
    ///   - Finkenwirth et al. 2021 (PlayNow.com RF): variance in money bet per session was
    ///     the single most important feature -> Variability at 0.20.
    ///   - Braverman & Shaffer 2012 (bwin, 30-day window): frequency, intensity, variability
    ///     and trajectory (= Drift) are the core markers; none predictive alone.
    ///
    /// Financial (Losses + the deposit channel) sums to ~0.37; Losses stays moderate and ONLY
    /// because it is baseline-relative (the form regulators recommend), not an absolute amount.
    /// Moderator (moderation-tool use / self-exclusion history) gets a modest 0.08. The original
    /// deposit budget (0.22) is now DECOMPOSED into three orthogonal deposit-channel markers that
    /// still sum to 0.22: the deposit COUNT (Deposits 0.11), declined attempts (DeclinedDeposit
    /// 0.06) and the deposit-to-withdrawal imbalance (DepositWithdrawalRatio 0.05), the latter two
    /// from Ghaharian et al. 2023. Decomposing rather than adding keeps the vector summing to 1.0,
    /// and since ALL THREE are inert on the deposit-less bwin table (value 0), it is byte-identical
    /// there - bwin scores are unaffected (only the six bwin-live weights matter, and they are
    /// unchanged).
    pub fn behavioural() -> Self {
        //                Losses Depos Inten Drift Freq  Var   Multi Moder Declined DWRatio
        GamblingConfig {
            weights: [0.15, 0.11, 0.10, 0.13, 0.09, 0.18, 0.05, 0.08, 0.06, 0.05],
            ema_alpha: 0.45,
            withdrawals_recorded: false,
            day_offset_secs: 0,
        }
    }

    /// ANJ-aligned profile. The French regulator's 2024-25 detection algorithm (validated
    /// against the ICJE / Canadian Problem Gambling Index) weights FINANCIAL MOVEMENTS
    /// (frequent deposits + rapid losses) at about TWO-THIRDS of the score, with the
    /// remaining third on gaming activity, frequency and trajectory. Its four risk bands
    /// (recreational / moderately at-risk / excessive / manifestly excessive) map onto
    /// levels 0..3. CAVEAT: the ANJ publishes the 2/3 split and the indicator GROUPS but NOT
    /// a per-indicator weight vector, so the split WITHIN each group below is an evidence-
    /// directed engineering allocation, not an ANJ-published number. Financial (Losses + the
    /// deposit channel) = 0.66; the deposit budget (0.30) is decomposed into count (Deposits
    /// 0.19), declined attempts (DeclinedDeposit 0.06) and deposit-withdrawal imbalance
    /// (DepositWithdrawalRatio 0.05), all financial movements (byte-identical on bwin, where all
    /// three are inert).
    pub fn anj() -> Self {
        //                Losses Depos Inten Drift Freq  Var   Multi Moder Declined DWRatio
        GamblingConfig {
            weights: [0.30, 0.19, 0.06, 0.07, 0.06, 0.03, 0.03, 0.15, 0.06, 0.05],
            ema_alpha: 0.45,
            withdrawals_recorded: false,
            day_offset_secs: 0,
        }
    }
}

impl Default for GamblingConfig {
    fn default() -> Self {
        Self::behavioural()
    }
}

/// The gambling domain. Holds the config (weights, rules, smoothing) and plugs into
/// [`tw_core::Engine`]. In production these would be loaded from a versioned config.
pub struct Gambling {
    rules: RulePack<Indicator>,
    /// Optional DSL-compiled pack. When set, scoring uses it (bonus + dampen via the tree-walker)
    /// instead of the hand-written `rules` + the hard-coded corroboration gate. `None` reproduces
    /// the original behaviour byte for byte; this is the runtime rule-loading path.
    dsl: Option<CompiledPack>,
    weights: [f64; 10],
    ema_alpha: f64,
    withdrawals_recorded: bool,
    day_offset_secs: i64,
}

impl Gambling {
    pub fn new() -> Self {
        Self::from_config(GamblingConfig::default())
    }

    pub fn from_config(cfg: GamblingConfig) -> Self {
        Gambling {
            rules: rules::default_pack(),
            dsl: None,
            weights: cfg.weights,
            ema_alpha: cfg.ema_alpha,
            withdrawals_recorded: cfg.withdrawals_recorded,
            day_offset_secs: cfg.day_offset_secs,
        }
    }

    /// Builds a domain that scores via a DSL-compiled rule pack (e.g. compiled from
    /// `rules/gambling.rules`) rather than the hand-written `default_pack` + corroboration gate.
    pub fn from_dsl(cfg: GamblingConfig, pack: CompiledPack) -> Self {
        Gambling {
            dsl: Some(pack),
            ..Self::from_config(cfg)
        }
    }

    /// Compiles DSL source against the gambling indicator registry and builds a DSL-driven domain.
    /// This is the runtime rule-loading entry point: hand it rule text read at runtime. A pack that
    /// reaches further back than the 32 days of snapshots kept is refused
    /// ([`tw_lang::CompileDslError::Window`]), and so are another `timebase` than seconds and a rule
    /// on a population quantile, which this domain has no table for. [`Self::from_dsl`] leaves
    /// these checks ([`CompiledPack::check_domain`]) to the caller.
    pub fn from_dsl_str(cfg: GamblingConfig, src: &str) -> Result<Self, tw_lang::CompileDslError> {
        let pack = tw_lang::compile_str(src, &rules::GamblingRegistry)?;
        // One snapshot per calendar day, so a duration counts in days here.
        let day = NonZeroU32::new(SECONDS_PER_DAY as u32);
        pack.check_domain(Timebase::Seconds, DSL_WINDOW_CAP, day)?;
        Ok(Self::from_dsl(cfg, pack))
    }

    /// Every window the indicators read (7/14/21/28-day, the baselines, the DSL's `over the last N
    /// days`) is taken by position over one entry per closed day, so the days strictly between
    /// `last` (the last closed day) and `day` that had NO event are closed here as zero-activity
    /// days: the history, EMA, drift detector and DSL snapshots then advance exactly as if the feed
    /// had emitted an explicit empty day. Their assessments are returned, in day order, for the
    /// caller to report ([`Assessment::gap_days`]): they used to be dropped, and then a first-flag
    /// day could be a day no output showed.
    /// Bounded by HISTORY_CAP: an absence that long has already zeroed every window, so padding
    /// further would only burn time on untrusted timestamps.
    fn close_missing_days(&self, st: &mut GamblingState, last: i64, day: i64) -> Vec<Assessment> {
        let gap = (day - last - 1).min(HISTORY_CAP as i64);
        (last + 1..=last + gap)
            .map(|missing| {
                self.start_day(st, missing);
                self.close_and_assess(st)
            })
            .collect()
    }

    fn start_day(&self, st: &mut GamblingState, day: i64) {
        st.cur_day = Some(day);
        st.acc = DailyFeatures::default();
    }

    fn fold(&self, st: &mut GamblingState, ev: &PlayerEvent) {
        if let Some(p) = &ev.product {
            st.acc.day_products.insert(p.clone());
        }
        match &ev.kind {
            EventKind::BetPlaced { stake } => {
                // Turnover and activity belong to the placement day; no loss yet. Booking the
                // stake as a loss here would split one bet's P&L across two days whenever it
                // settles on a later day (and the placement day may already be closed by then).
                st.acc.stake += stake.as_units();
                st.acc.bets += 1;
            }
            EventKind::BetWon { stake, payout } => {
                // Net result realised at settlement (negative for a winning bet).
                st.acc.loss += stake.as_units() - payout.as_units();
            }
            EventKind::BetLost { stake } => st.acc.loss += stake.as_units(),
            EventKind::BetVoid { .. } => {} // stake refunded: no realised loss
            EventKind::Deposit { .. } => st.acc.deposits += 1,
            EventKind::Withdrawal { .. } => {
                st.acc.withdrawals += 1;
                st.withdrawals_known = true;
            }
            EventKind::DepositDeclined { .. } => st.acc.declined_deposits += 1,
            // A `DailyActivity` is a PARTIAL aggregate that adds to the day, like any other event:
            // its counts and amounts sum with whatever was already folded (streamed events or
            // another aggregate), and its product count is a lower bound (max). This makes the
            // day independent of event order. A source must therefore not send both an aggregate
            // and the individual events it summarises for the same day (that would double count).
            EventKind::DailyActivity {
                stake,
                loss,
                bets,
                deposits,
                withdrawals,
                products,
            } => {
                st.acc.stake += stake.as_units();
                st.acc.loss += loss.as_units();
                st.acc.bets += *bets;
                st.acc.deposits += *deposits;
                if let Some(w) = withdrawals {
                    st.acc.withdrawals += *w;
                    st.withdrawals_known = true;
                }
                st.acc.products = st.acc.products.max(*products);
            }
            EventKind::SelfExclusion => {
                st.self_excluded = true;
                st.acc.moderator += 1; // self-exclusion is also a moderation signal
            }
            EventKind::LimitChange { tightened } => {
                if *tightened {
                    st.acc.moderator += 1;
                }
            }
            EventKind::RgIntervention { .. } => {
                st.record_intervention(ev.gaming_day(self.day_offset_secs));
            }
            EventKind::SessionStart | EventKind::SessionEnd => {}
        }
    }

    /// Scores the current day, returning the decision score, the weighted parts (for the
    /// explanation), the fired triggers and the ids of the fired DSL rules. Two paths, selected by
    /// whether a DSL pack is loaded:
    ///
    /// - hand-written (`dsl` is `None`): the original behaviour - [`fuse`] over [`RulePack`],
    ///   then the hard-coded corroboration gate ([`corroboration_factor`]). Byte-identical to
    ///   before this method existed.
    /// - DSL-driven (`dsl` is `Some`): the same weighted base, but the bonus AND the dampener
    ///   come from the compiled pack's tree-walker over an [`EvalCtx`] (the `level_only` rule IS
    ///   the corroboration gate). Both go through the same formula ([`fuse_parts`], then
    ///   [`tw_core::Fused::scale`] by the gate or the dampener) - so the only difference is the
    ///   extra DSL-only rules.
    fn score_day(
        &self,
        st: &mut GamblingState,
        iv: &IndicatorVector,
        day: i64,
        drift_day: Option<i64>,
    ) -> Scored {
        match &self.dsl {
            None => {
                let mut fused = fuse(
                    &iv.values,
                    |ind| self.weights[ind.idx()],
                    &self.rules,
                    &mut st.ema,
                    self.ema_alpha,
                );
                // Corroboration gate: a lone elevated level signal is damped so it cannot alone
                // reach the actionable level. Applied to the smoothed score, NOT the EMA state, so
                // the trajectory keeps tracking the raw signal.
                fused.scale(corroboration_factor(&iv.values));
                let triggers = std::mem::take(&mut fused.triggers);
                Scored::from_fused(fused, triggers, Vec::new())
            }
            Some(pack) => {
                let mut markers = [0.0_f64; 10];
                for &(ind, value) in &iv.values {
                    markers[ind.idx()] = value;
                }
                // Push today's snapshot (so a `sustained over N days` window includes today), then
                // evaluate the pack: bonus feeds the score, dampen replaces the gate.
                let drift_rising = drift_day == Some(day);
                let seconds = day * SECONDS_PER_DAY;
                st.dsl_window.push_back(Snapshot {
                    seconds,
                    markers: markers.to_vec(),
                    drift_rising,
                    fired_in_run: Vec::new(),
                });
                let fired = pack.fired_in_run(&DslCtx {
                    markers,
                    drift_rising,
                    window: st.dsl_window.make_contiguous(),
                    seconds,
                    complete: !st.dsl_window_trimmed,
                });
                if let Some(today) = st.dsl_window.back_mut() {
                    today.fired_in_run = fired;
                }
                while st.dsl_window.len() > DSL_WINDOW_CAP {
                    st.dsl_window.pop_front();
                    st.dsl_window_trimmed = true;
                }
                let window: Vec<Snapshot> = st.dsl_window.iter().cloned().collect();
                let ctx = DslCtx {
                    markers,
                    drift_rising,
                    window: &window,
                    seconds,
                    complete: !st.dsl_window_trimmed,
                };
                let out = pack.evaluate(&ctx);
                // Same formula as the hand-written path, with the pack's bonus and dampener.
                let mut fused = fuse_parts(
                    iv.values.iter().copied(),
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
                // Triggers (keyed explanation) stay empty on the DSL path: a compound rule is not
                // keyed by a single indicator; `dsl_fired` names what fired instead. The score and
                // the weighted parts are unaffected.
                Scored::from_fused(fused, Vec::new(), dsl_fired)
            }
        }
    }

    /// Closes the open day, pushes it into the history, and runs detection on it.
    fn close_and_assess(&self, st: &mut GamblingState) -> Assessment {
        let day = st.cur_day.take().unwrap();
        st.closed_through = Some(day);
        let mut feat = std::mem::take(&mut st.acc);
        let set_products = u8::try_from(feat.day_products.len()).unwrap_or(u8::MAX);
        feat.products = feat.products.max(set_products);
        feat.day_products.clear();
        feat.withdrawals_known = st.withdrawals_known || self.withdrawals_recorded;
        st.history.push_back(feat.clone());
        if st.history.len() > HISTORY_CAP {
            st.history.pop_front();
        }

        let iv = indicators::compute(&st.history);
        st.drift.update(feat.loss, day);
        let drift_day = st.drift.last_signal_at();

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
        } = self.score_day(st, &iv, day, drift_day);
        let contributions = parts
            .iter()
            .map(|p| Contribution {
                indicator: p.key,
                value: p.value,
                weight: p.weight,
                contribution: p.contribution,
                financial: p.key.financial(),
                reason: if p.value >= 0.35 {
                    Some(p.key.reason())
                } else {
                    None
                },
            })
            .collect();
        let level = tw_core::level_of(score);
        if level >= 2 && st.first_flag_day.is_none() {
            st.first_flag_day = Some(day);
        }

        // Exposure channel: the absolute-level read, scored and banded independently of the
        // drift score. It does not pass through the corroboration gate (that gate guards the
        // drift channel; surfacing chronic exposure is exactly what it must NOT damp here).
        let exposure = indicators::compute_exposure(&st.history) * 100.0;
        let exposure_level = tw_core::level_of(exposure);
        // The exposure ALERT is SUSTAINED: chronic exposure is by definition not a one-day event,
        // so a single crossing should not flag it (that would be noise, and would re-introduce
        // the false alarms on heavy controls). The band must hold for EXPOSURE_SUSTAIN consecutive
        // active days. The per-day `exposure_level` (for display / message) stays instantaneous.
        if exposure_level >= 2 && feat.stake > 0.0 {
            st.exposure_run += 1;
        } else {
            st.exposure_run = 0;
        }
        let exposure_sustained = st.exposure_run >= EXPOSURE_SUSTAIN;
        if exposure_sustained && st.first_exposure_day.is_none() {
            st.first_exposure_day = Some(day);
        }
        if (level >= 2 || exposure_sustained) && st.first_alert_day.is_none() {
            st.first_alert_day = Some(day);
        }

        Assessment {
            account: st.account.clone(),
            day,
            score,
            level,
            base,
            bonus,
            smoothed,
            factor,
            clipped,
            exposure,
            exposure_level,
            contributions,
            triggers,
            dsl_fired,
            drift_day,
            exposure_sustained,
            self_excluded: st.self_excluded,
            // A self-excluded player gets the dedicated message instead of the level ones (which
            // point to limits and self-exclusion, moot now) and no exposure nudge. Score, levels
            // and contributions above are untouched: the risk read stays visible to the operator.
            message: if st.self_excluded {
                messages::SELF_EXCLUDED
            } else {
                messages::message_for(level)
            },
            exposure_message: if st.self_excluded {
                None
            } else {
                messages::exposure_message_for(exposure_level)
            },

            gap_days: Vec::new(),
        }
    }
}

impl Default for Gambling {
    fn default() -> Self {
        Self::new()
    }
}

impl Domain for Gambling {
    type Event = PlayerEvent;
    type State = GamblingState;
    type Assessment = Assessment;

    fn new_state(&self) -> GamblingState {
        GamblingState::default()
    }

    /// Events must come in non-decreasing time per account. One whose day is older than the open
    /// day, or not later than the last closed day, is dropped and counted in
    /// [`GamblingState::late_events`]. The one exception is a late `RgIntervention`: it is a
    /// LABEL, not activity, so it has no day to be folded into and nothing to misattribute; its
    /// day is still recorded (the earliest wins, see [`GamblingState::intervention_day`]) and it
    /// is not counted as late. A ground truth joined from another system typically arrives after
    /// the activity it labels, and dropping it would turn a positive into a negative in a
    /// backtest that feeds the engine directly rather than through `tw_eval::evaluate` (which
    /// sorts first).
    fn ingest(&self, st: &mut GamblingState, ev: &PlayerEvent) -> Option<Assessment> {
        if st.account.is_empty() {
            st.account = ev.account.clone();
        }
        let day = ev.gaming_day(self.day_offset_secs);
        let before_open = st.cur_day.is_some_and(|d| day < d);
        let already_closed = st.closed_through.is_some_and(|c| day <= c);
        if before_open || already_closed {
            if matches!(ev.kind, EventKind::RgIntervention { .. }) {
                st.record_intervention(day);
            } else {
                st.late_events += 1;
            }
            return None;
        }
        let mut out = None;
        match st.cur_day {
            Some(d) if day > d => {
                let mut closed = self.close_and_assess(st);
                closed.gap_days = self.close_missing_days(st, d, day);
                out = Some(closed);
                self.start_day(st, day);
            }
            None => {
                // After a flush or a watermark close the open day is gone, but the days between the
                // last closed one and this event are just as missing. No day with activity closes
                // in this call, so the first padded day carries the others.
                if let Some(c) = st.closed_through {
                    let mut gap = self.close_missing_days(st, c, day).into_iter();
                    out = gap.next().map(|mut first| {
                        first.gap_days = gap.collect();
                        first
                    });
                }
                self.start_day(st, day);
            }
            _ => {}
        }
        self.fold(st, ev);
        out
    }

    /// Closes the open day, if any. The day is then final: a second flush returns `None`, and a
    /// later event for the same day is late (see [`Self::ingest`]) rather than reopening it, since
    /// reopening would feed the drift detector and the EMA the same day twice.
    fn flush(&self, st: &mut GamblingState) -> Option<Assessment> {
        if st.cur_day.is_some() {
            Some(self.close_and_assess(st))
        } else {
            None
        }
    }

    /// Closes the open day once the watermark `ts` falls on a later gaming day (the same
    /// `day_offset_secs` bucketing as [`Self::ingest`]). An account that stops playing otherwise
    /// never has its last day assessed until end of stream.
    ///
    /// It closes the open day only: the empty days between that day and the watermark are NOT
    /// padded here, so a nightly watermark on an account that has gone quiet returns `None` after
    /// the first close and the account's score stays at its last value. The gap is padded, and
    /// every window advanced, when the next event arrives (see [`Self::ingest`]), so the outcome
    /// is the same; only the moment the decay becomes visible differs.
    fn advance_to(&self, st: &mut GamblingState, ts: i64) -> Option<Assessment> {
        let watermark_day = gaming_day_of(ts, self.day_offset_secs);
        match st.cur_day {
            Some(d) if watermark_day > d => Some(self.close_and_assess(st)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bet(ts: i64, kind: EventKind) -> PlayerEvent {
        PlayerEvent {
            account: "u".into(),
            ts,
            product: None,
            kind,
        }
    }

    fn eur(v: f64) -> crate::money::Money {
        crate::money::Money::from_units(v)
    }

    #[test]
    fn bet_settled_next_day_realises_its_net_on_the_settlement_day() {
        use tw_core::Domain;

        let dom = Gambling::new();
        let mut st = GamblingState::default();
        // Two weeks of small same-day losing bets: a flat loss baseline of 10 a day.
        for d in 1..=14 {
            let t = d * SECONDS_PER_DAY + 12 * 3600;
            dom.ingest(&mut st, &bet(t, EventKind::BetPlaced { stake: eur(10.0) }));
            dom.ingest(
                &mut st,
                &bet(t + 60, EventKind::BetLost { stake: eur(10.0) }),
            );
        }
        // Day 15, 23:00: an accumulator of 500 is placed; it wins 1500 on day 16 at 10:00.
        let n = 15 * SECONDS_PER_DAY;
        dom.ingest(
            &mut st,
            &bet(n + 23 * 3600, EventKind::BetPlaced { stake: eur(500.0) }),
        );
        let day_n = dom
            .ingest(
                &mut st,
                &bet(
                    n + SECONDS_PER_DAY + 10 * 3600,
                    EventKind::BetWon {
                        stake: eur(500.0),
                        payout: eur(1500.0),
                    },
                ),
            )
            .expect("the day-16 event closes day 15");
        dom.flush(&mut st);

        let h = &st.history;
        let (placed, settled) = (&h[h.len() - 2], &h[h.len() - 1]);
        // Placement day: turnover and activity, but no loss.
        assert_eq!(placed.stake, 500.0);
        assert_eq!(placed.bets, 1);
        assert_eq!(placed.loss, 0.0);
        // Settlement day: exactly the bet's true net (500 staked, 1500 paid out).
        assert_eq!(settled.loss, -1000.0);
        // And no spurious acute-loss spike on the placement day.
        let losses = day_n
            .contributions
            .iter()
            .find(|c| c.indicator == Indicator::Losses)
            .unwrap();
        assert_eq!(losses.value, 0.0, "no loss spike on the placement day");
    }

    #[test]
    fn voided_bet_realises_no_loss() {
        use tw_core::Domain;

        let dom = Gambling::new();
        let mut st = GamblingState::default();
        let t = SECONDS_PER_DAY;
        dom.ingest(&mut st, &bet(t, EventKind::BetPlaced { stake: eur(50.0) }));
        dom.ingest(
            &mut st,
            &bet(t + 60, EventKind::BetVoid { stake: eur(50.0) }),
        );
        dom.flush(&mut st);
        assert_eq!(st.history[0].loss, 0.0);
        assert_eq!(st.history[0].stake, 50.0);
        assert_eq!(st.history[0].bets, 1);
    }

    #[test]
    fn same_day_place_and_settle_nets_as_before() {
        use tw_core::Domain;

        let dom = Gambling::new();
        let mut st = GamblingState::default();
        let t = SECONDS_PER_DAY;
        dom.ingest(&mut st, &bet(t, EventKind::BetPlaced { stake: eur(20.0) }));
        dom.ingest(
            &mut st,
            &bet(t + 1, EventKind::BetPlaced { stake: eur(30.0) }),
        );
        dom.ingest(
            &mut st,
            &bet(
                t + 2,
                EventKind::BetWon {
                    stake: eur(20.0),
                    payout: eur(35.0),
                },
            ),
        );
        dom.ingest(
            &mut st,
            &bet(t + 3, EventKind::BetLost { stake: eur(30.0) }),
        );
        dom.flush(&mut st);
        // stake - payout over the day: 50 - 35.
        assert_eq!(st.history[0].stake, 50.0);
        assert_eq!(st.history[0].loss, 15.0);
        assert_eq!(st.history[0].bets, 2);
    }

    #[test]
    fn corroboration_damps_level_only_but_spares_trajectory() {
        // Nothing elevated: untouched (the score is already low).
        assert_eq!(corroboration_factor(&[(Indicator::Frequency, 0.2)]), 1.0);

        // Elevated set is ALL static level markers (a heavy-but-stable player: broad, frequent,
        // no worsening) -> damped, so it cannot alone reach the actionable level. Variability is
        // no longer a level marker (it is baseline-relative now), so the level-only case is
        // carried by Frequency + MultiProduct.
        let level_only = [
            (Indicator::Frequency, 0.8),
            (Indicator::MultiProduct, 0.7),
            (Indicator::Drift, 0.1),
            (Indicator::Losses, 0.2),
        ];
        assert_eq!(corroboration_factor(&level_only), LEVEL_ONLY_FACTOR);

        // A single TRAJECTORY marker elevated (e.g. a chaser's first big-loss day) is NOT damped:
        // the acute pathway must stay fast.
        assert_eq!(corroboration_factor(&[(Indicator::Losses, 0.8)]), 1.0);

        // A lone elevated Variability is now a trajectory marker (rising irregularity), so it is
        // NOT damped either.
        assert_eq!(corroboration_factor(&[(Indicator::Variability, 0.8)]), 1.0);

        // Level markers PLUS a trajectory marker (a genuine escalation) -> untouched.
        let escalating = [
            (Indicator::Frequency, 0.8),
            (Indicator::MultiProduct, 0.7),
            (Indicator::Drift, 0.6),
        ];
        assert_eq!(corroboration_factor(&escalating), 1.0);
    }

    #[test]
    fn dsl_level_only_matches_corroboration_gate() {
        // The DSL's `level_only` rule (a Dampen effect) must reproduce the hard-coded
        // corroboration gate exactly: the same multiplier on the same indicator vectors. This is
        // the "gate re-expressed in the DSL, verified equal" proof.
        use crate::rules::{DSL_SOURCE, GamblingRegistry};
        use tw_lang::{EvalCtx, compile_str};

        struct VecCtx([f64; 10]);
        impl EvalCtx for VecCtx {
            fn marker(&self, idx: usize) -> f64 {
                self.0[idx]
            }
        }

        let pack = compile_str(DSL_SOURCE, &GamblingRegistry).unwrap();

        // Representative vectors spanning the gate's cases: nothing elevated, level-only,
        // lone-trajectory, trajectory+level, and a value sitting on the 0.40 floor.
        let cases: &[&[(Indicator, f64)]] = &[
            &[(Indicator::Frequency, 0.2)],
            &[
                (Indicator::Frequency, 0.8),
                (Indicator::MultiProduct, 0.7),
                (Indicator::Drift, 0.1),
            ],
            &[(Indicator::Losses, 0.8)],
            &[(Indicator::Variability, 0.8)],
            &[
                (Indicator::Frequency, 0.8),
                (Indicator::MultiProduct, 0.7),
                (Indicator::Drift, 0.6),
            ],
            &[(Indicator::DepositWithdrawalRatio, 0.40)], // exactly on the floor (level marker)
            &[(Indicator::Drift, 0.40)],                  // exactly on the floor (trajectory)
        ];

        for case in cases {
            let mut markers = [0.0; 10];
            for &(ind, v) in *case {
                markers[ind.idx()] = v;
            }
            let dsl_factor = pack.evaluate(&VecCtx(markers)).dampen;
            let gate_factor = corroboration_factor(case);
            assert_eq!(
                dsl_factor, gate_factor,
                "DSL level_only must match the gate for {case:?}"
            );
        }
    }

    #[test]
    fn exposure_alert_is_sustained() {
        use crate::event::{EventKind, PlayerEvent, SECONDS_PER_DAY};
        use crate::money::Money;
        use tw_core::Domain;

        let dom = Gambling::new();
        let mut st = GamblingState::default();
        // A heavy, broad player: exposure is actionable from the very first closed day (large
        // volume + product breadth), so this isolates the SUSTAINED-run requirement.
        let mk = |d: i64| PlayerEvent {
            account: "u".into(),
            ts: d * SECONDS_PER_DAY,
            product: None,
            kind: EventKind::DailyActivity {
                stake: Money::from_units(2000.0),
                loss: Money::from_units(200.0),
                bets: 40,
                deposits: 0,
                withdrawals: None,
                products: 4,
            },
        };
        // Each new day closes (and scores) the prior one. After day 1 and day 2 are closed the
        // exposure band has held only 2 consecutive days: below EXPOSURE_SUSTAIN (3), no alert.
        dom.ingest(&mut st, &mk(1));
        dom.ingest(&mut st, &mk(2)); // closes day 1 (run -> 1)
        dom.ingest(&mut st, &mk(3)); // closes day 2 (run -> 2)
        assert_eq!(
            st.first_exposure_day, None,
            "two consecutive days is not yet a sustained chronic-exposure alert"
        );
        dom.ingest(&mut st, &mk(4)); // closes day 3 (run -> 3 = sustained)
        assert!(
            st.first_exposure_day.is_some(),
            "three consecutive actionable-exposure days must raise the sustained alert"
        );
    }

    fn day_activity(d: i64, stake: f64, loss: f64, bets: u32, deposits: u32) -> PlayerEvent {
        use crate::money::Money;
        PlayerEvent {
            account: "u".into(),
            ts: d * SECONDS_PER_DAY,
            product: None,
            kind: EventKind::DailyActivity {
                stake: Money::from_units(stake),
                loss: Money::from_units(loss),
                bets,
                deposits,
                withdrawals: None,
                products: if stake > 0.0 { 2 } else { 0 },
            },
        }
    }

    /// Feeds `events` through a fresh state, returning every emitted assessment and the state.
    fn run(dom: &Gambling, events: &[PlayerEvent]) -> (Vec<Assessment>, GamblingState) {
        let mut st = GamblingState::default();
        // One assessment per calendar day: each emitted day followed by its gap.
        let mut out: Vec<Assessment> = events
            .iter()
            .filter_map(|e| dom.ingest(&mut st, e))
            .flat_map(Assessment::into_days)
            .collect();
        out.extend(
            dom.flush(&mut st)
                .into_iter()
                .flat_map(Assessment::into_days),
        );
        (out, st)
    }

    #[test]
    fn sparse_weekly_player_is_not_a_frequent_player() {
        // One bet day a week for 30 weeks, and nothing in between (a real feed carries no event
        // on a day without play). Two active days in any two-week window: Frequency must read
        // that, not "14 of the last 14 history entries were active".
        let events: Vec<PlayerEvent> = (0..30)
            .map(|w| day_activity(1 + 7 * w, 20.0, 10.0, 3, 0))
            .collect();
        let (out, _) = run(&Gambling::new(), &events);
        let last = out.last().unwrap();
        let freq = last
            .contributions
            .iter()
            .find(|c| c.indicator == Indicator::Frequency)
            .unwrap()
            .value;
        assert_eq!(
            freq, 0.0,
            "a once-a-week player is not frequent, got {freq}"
        );
    }

    #[test]
    fn sparse_feed_scores_like_its_densified_twin() {
        // An escalating player with irregular gaps between play days. The sparse feed emits only
        // the play days; its twin emits an explicit all-zero DailyActivity on every other day, as
        // the synthetic generator does. The day-close pipeline must not tell them apart: every
        // play day scores identically on both paths (hand-written and DSL-driven).
        let mut sparse = Vec::new();
        let mut dense = Vec::new();
        let mut day = 1;
        for i in 0..40_i64 {
            let t = i as f64 / 39.0;
            let (stake, loss) = (10.0 + 90.0 * t * t, (8.0 + 80.0 * t) * (1.0 + 0.3 * t));
            let ev = day_activity(day, stake, loss, 2 + i as u32 / 4, (i % 3 == 0) as u32);
            sparse.push(ev.clone());
            dense.push(ev);
            let gap = [1, 3, 2, 6, 1, 4][i as usize % 6];
            for z in 1..gap {
                dense.push(day_activity(day + z, 0.0, 0.0, 0, 0));
            }
            day += gap;
        }
        let dsl =
            Gambling::from_dsl_str(GamblingConfig::default(), crate::rules::DSL_SOURCE).unwrap();
        for dom in [Gambling::new(), dsl] {
            let (a, sa) = run(&dom, &sparse);
            let (b, sb) = run(&dom, &dense);
            let b: Vec<&Assessment> = b
                .iter()
                .filter(|x| a.iter().any(|y| y.day == x.day))
                .collect();
            assert_eq!(a.len(), b.len());
            for (x, y) in a.iter().zip(b) {
                assert_eq!(x.day, y.day);
                assert_eq!(x.score, y.score, "score on day {}", x.day);
                assert_eq!(x.exposure, y.exposure, "exposure on day {}", x.day);
                assert_eq!(x.drift_day, y.drift_day, "drift on day {}", x.day);
                let vx: Vec<f64> = x.contributions.iter().map(|c| c.value).collect();
                let vy: Vec<f64> = y.contributions.iter().map(|c| c.value).collect();
                assert_eq!(vx, vy, "indicator values on day {}", x.day);
            }
            assert!(
                a.iter().any(|x| x.score > 20.0),
                "the feed must exercise the scoring"
            );
            assert_eq!(sa.first_flag_day, sb.first_flag_day);
            assert_eq!(sa.first_exposure_day, sb.first_exposure_day);
            assert_eq!(sa.first_alert_day, sb.first_alert_day);
        }
    }

    #[test]
    fn a_watermark_close_still_pads_the_days_that_follow() {
        // The same sparse feed, once closed only by its next event and once closed every night by
        // a watermark (`advance_to` at the next midnight). After a watermark close the open day is
        // gone, so the gap to the next play day must be padded from the last CLOSED day: both runs
        // must keep one history entry per calendar day and score every play day identically.
        let events: Vec<PlayerEvent> = (0..20)
            .map(|w| day_activity(1 + 3 * w, 20.0 + w as f64, 10.0 + w as f64, 3, 1))
            .collect();
        let dom = Gambling::new();
        let (by_event, st_a) = run(&dom, &events);

        let mut st_b = GamblingState::default();
        let mut by_watermark = Vec::new();
        // Both runs read one assessment per calendar day, gap days included: the watermark run
        // emits its gaps from the first padded day, the event run from the day the gap follows,
        // and the two series must still match day for day.
        for e in &events {
            by_watermark.extend(
                dom.ingest(&mut st_b, e)
                    .into_iter()
                    .flat_map(Assessment::into_days),
            );
            let next_midnight = (e.day() + 1) * SECONDS_PER_DAY;
            by_watermark.extend(dom.advance_to(&mut st_b, next_midnight));
        }
        by_watermark.extend(dom.flush(&mut st_b));

        assert_eq!(
            st_b.history.len(),
            st_a.history.len(),
            "one entry per calendar day"
        );
        assert_eq!(by_watermark.len(), by_event.len());
        for (x, y) in by_event.iter().zip(&by_watermark) {
            assert_eq!(x.day, y.day);
            assert_eq!(x.score, y.score, "score on day {}", x.day);
        }
    }

    #[test]
    fn exposure_run_breaks_on_a_missing_day() {
        // The heavy player of `exposure_alert_is_sustained`, but with day 3 missing from the feed:
        // days 1, 2, 4, 5 are four actionable days, never three in a row.
        let dom = Gambling::new();
        let mut st = GamblingState::default();
        let heavy = |d| day_activity(d, 2000.0, 200.0, 40, 0);
        for d in [1, 2, 4, 5, 6] {
            dom.ingest(&mut st, &heavy(d));
        }
        assert_eq!(
            st.first_exposure_day, None,
            "a missing day breaks the consecutive run"
        );
        dom.ingest(&mut st, &heavy(7)); // closes day 6: days 4, 5, 6 in a row
        assert_eq!(st.first_exposure_day, Some(6));
    }

    /// Deposit/withdrawal imbalance of the last closed day, fed through the real `ingest`.
    fn imbalance_after(events: &[crate::event::PlayerEvent]) -> f64 {
        imbalance_with(GamblingConfig::default(), events)
    }

    fn imbalance_with(cfg: GamblingConfig, events: &[crate::event::PlayerEvent]) -> f64 {
        use tw_core::Domain;
        let dom = Gambling::from_config(cfg);
        let mut st = GamblingState::default();
        for ev in events {
            dom.ingest(&mut st, ev);
        }
        dom.flush(&mut st);
        indicators::compute(&st.history).get(Indicator::DepositWithdrawalRatio)
    }

    fn daily_with(d: i64, deposits: u32, withdrawals: Option<u32>) -> crate::event::PlayerEvent {
        use crate::event::{EventKind, PlayerEvent, SECONDS_PER_DAY};
        use crate::money::Money;
        PlayerEvent {
            account: "u".into(),
            ts: d * SECONDS_PER_DAY,
            product: None,
            kind: EventKind::DailyActivity {
                stake: Money::from_units(20.0),
                loss: Money::from_units(10.0),
                bets: 4,
                deposits,
                withdrawals,
                products: 1,
            },
        }
    }

    #[test]
    fn imbalance_is_inert_on_aggregates_without_withdrawal_data() {
        // Ten days of two deposits each on an aggregate with no withdrawal column: the zero
        // withdrawal count is missing data, not a player who never cashes out.
        let evs: Vec<_> = (1..=10).map(|d| daily_with(d, 2, None)).collect();
        assert_eq!(imbalance_after(&evs), 0.0);
    }

    #[test]
    fn imbalance_reads_aggregates_that_declare_withdrawals() {
        // The same days, declared as withdrawal-carrying with none made: money in, never out.
        let evs: Vec<_> = (1..=10).map(|d| daily_with(d, 2, Some(0))).collect();
        assert_eq!(imbalance_after(&evs), 1.0);
    }

    #[test]
    fn imbalance_is_computed_on_sources_with_withdrawal_events() {
        use crate::event::{EventKind, PlayerEvent, SECONDS_PER_DAY};
        use crate::money::Money;
        let ev = |d: i64, kind: EventKind| PlayerEvent {
            account: "u".into(),
            ts: d * SECONDS_PER_DAY,
            product: None,
            kind,
        };
        let dep = |d| {
            ev(
                d,
                EventKind::Deposit {
                    amount: Money::from_units(50.0),
                },
            )
        };
        let wd = |d| {
            ev(
                d,
                EventKind::Withdrawal {
                    amount: Money::from_units(80.0),
                },
            )
        };
        // Twenty deposits, one withdrawal early on: rate 0.05, half the LOW_WITHDRAWAL_RATE floor.
        let mut evs = vec![wd(1)];
        for d in 1..=10 {
            evs.push(dep(d));
            evs.push(dep(d));
        }
        let v = imbalance_after(&evs);
        assert!((v - 0.5).abs() < 1e-9, "rate 1/20 -> 0.5, got {v}");

        // The known flag is sticky: once the only withdrawal has left the 28-day window, the
        // account still reads as withdrawal-carrying, and a month of deposits saturates.
        let mut evs = vec![wd(1)];
        for d in 2..=40 {
            evs.push(dep(d));
        }
        assert_eq!(imbalance_after(&evs), 1.0);
    }

    /// Twenty deposits over ten days on an event stream, never a withdrawal.
    fn never_withdrawn() -> Vec<crate::event::PlayerEvent> {
        use crate::event::{EventKind, PlayerEvent, SECONDS_PER_DAY};
        use crate::money::Money;
        (1..=10)
            .flat_map(|d| {
                (0..2).map(move |i| PlayerEvent {
                    account: "u".into(),
                    ts: d * SECONDS_PER_DAY + i,
                    product: None,
                    kind: EventKind::Deposit {
                        amount: Money::from_units(50.0),
                    },
                })
            })
            .collect()
    }

    #[test]
    fn a_never_withdrawn_account_is_blind_unless_the_source_records_withdrawals() {
        // Default: nothing has shown this source records withdrawals, so the ratio stays inert.
        assert_eq!(imbalance_after(&never_withdrawn()), 0.0);
        // Declared at the source: money in, never out, from the first day.
        let cfg = GamblingConfig {
            withdrawals_recorded: true,
            ..GamblingConfig::default()
        };
        assert_eq!(imbalance_with(cfg, &never_withdrawn()), 1.0);
    }

    #[test]
    fn declaring_withdrawals_changes_nothing_once_they_are_seen() {
        // The switch only fills the gap before the first withdrawal: with one seen, both agree.
        use crate::event::{EventKind, PlayerEvent, SECONDS_PER_DAY};
        use crate::money::Money;
        let mut evs = vec![PlayerEvent {
            account: "u".into(),
            ts: SECONDS_PER_DAY - 1,
            product: None,
            kind: EventKind::Withdrawal {
                amount: Money::from_units(80.0),
            },
        }];
        evs.extend(never_withdrawn());
        let cfg = GamblingConfig {
            withdrawals_recorded: true,
            ..GamblingConfig::default()
        };
        assert_eq!(imbalance_after(&evs), imbalance_with(cfg, &evs));
    }

    fn at(ts: i64, kind: EventKind) -> PlayerEvent {
        PlayerEvent {
            account: "u".into(),
            ts,
            product: None,
            kind,
        }
    }

    fn stake_bet(ts: i64, units: f64) -> PlayerEvent {
        use crate::money::Money;
        at(
            ts,
            EventKind::BetPlaced {
                stake: Money::from_units(units),
            },
        )
    }

    #[test]
    fn day_offset_keeps_a_late_night_session_on_one_gaming_day() {
        use tw_core::Domain;

        // 01:00-03:00 Paris summer time = 23:00-01:00 UTC, straddling UTC midnight of day 10.
        let d = 10 * SECONDS_PER_DAY;
        let session = [
            stake_bet(d - 3600, 50.0),
            stake_bet(d - 60, 50.0),
            stake_bet(d + 3000, 50.0),
        ];
        let run = |offset: i64| {
            let dom = Gambling::from_config(GamblingConfig {
                day_offset_secs: offset,
                ..GamblingConfig::default()
            });
            let mut st = GamblingState::default();
            for ev in &session {
                dom.ingest(&mut st, ev);
            }
            dom.flush(&mut st);
            // Turnover, booked on placement (the loss waits for the settlement).
            st.history.iter().map(|f| f.stake).collect::<Vec<_>>()
        };
        assert_eq!(
            run(0),
            vec![100.0, 50.0],
            "UTC bucketing splits the session"
        );
        assert_eq!(run(7200), vec![150.0], "a +2h offset keeps it on one day");

        // The UTC helper is the zero-offset gaming day, and stays correct before the epoch.
        assert_eq!(session[0].day(), 9);
        assert_eq!(session[0].gaming_day(7200), 10);
        assert_eq!(stake_bet(-1, 1.0).day(), -1);
    }

    #[test]
    fn alert_level_matches_first_alert_day() {
        use crate::money::Money;
        use tw_core::Domain;

        let dom = Gambling::new();
        let mut st = GamblingState::default();
        // Same heavy, broad player as `exposure_alert_is_sustained`: the INSTANTANEOUS exposure
        // band is actionable from the first closed day, the sustained alert only on the third.
        let mk = |d: i64| {
            at(
                d * SECONDS_PER_DAY,
                EventKind::DailyActivity {
                    stake: Money::from_units(2000.0),
                    loss: Money::from_units(200.0),
                    bets: 40,
                    deposits: 0,
                    withdrawals: None,
                    products: 4,
                },
            )
        };
        dom.ingest(&mut st, &mk(1));
        for d in 2..=5 {
            let a = dom
                .ingest(&mut st, &mk(d))
                .expect("closes the previous day");
            assert_eq!(
                a.alert_level() >= 2,
                st.first_alert_day.is_some(),
                "alert_level and first_alert_day must agree on day {}",
                a.day
            );
            if a.day == 1 {
                assert!(a.exposure_level >= 2 && !a.exposure_sustained);
                assert_eq!(
                    a.alert_level(),
                    1,
                    "an unsustained exposure band is a watch"
                );
            }
        }
        assert_eq!(st.first_alert_day, Some(3));
    }

    #[test]
    fn daily_activity_merge_is_order_independent() {
        use crate::money::Money;
        use tw_core::Domain;

        let d = 4 * SECONDS_PER_DAY;
        let agg = at(
            d + 100,
            EventKind::DailyActivity {
                stake: Money::from_units(30.0),
                loss: Money::from_units(12.0),
                bets: 3,
                deposits: 1,
                withdrawals: None,
                products: 2,
            },
        );
        let streamed = [
            stake_bet(d + 10, 20.0),
            at(
                d + 20,
                EventKind::Deposit {
                    amount: Money::from_units(50.0),
                },
            ),
            at(
                d + 30,
                EventKind::Withdrawal {
                    amount: Money::from_units(5.0),
                },
            ),
        ];
        let run = |agg_first: bool| {
            let dom = Gambling::new();
            let mut st = GamblingState::default();
            let mut evs: Vec<&PlayerEvent> = streamed.iter().collect();
            if agg_first {
                evs.insert(0, &agg);
            } else {
                evs.push(&agg);
            }
            for ev in evs {
                dom.ingest(&mut st, ev);
            }
            dom.flush(&mut st);
            let f = st.history.back().unwrap().clone();
            (
                f.stake,
                f.loss,
                f.bets,
                f.deposits,
                f.withdrawals,
                f.products,
            )
        };
        assert_eq!(
            run(true),
            run(false),
            "the day must not depend on event order"
        );
        // The streamed bet only adds turnover: its loss is realised at settlement, which this
        // stream does not carry, so the day's loss is the aggregate's 12.
        assert_eq!(run(false), (50.0, 12.0, 4, 2, 1, 2));
    }

    #[test]
    fn self_exclusion_is_surfaced_and_switches_the_message() {
        use tw_core::Domain;

        let dom = Gambling::new();
        let mut st = GamblingState::default();
        dom.ingest(&mut st, &stake_bet(SECONDS_PER_DAY, 10.0));
        let before = dom
            .ingest(&mut st, &stake_bet(2 * SECONDS_PER_DAY, 10.0))
            .unwrap();
        assert!(!before.self_excluded);
        assert_eq!(
            before.message.headline,
            messages::message_for(before.level).headline
        );

        dom.ingest(
            &mut st,
            &at(2 * SECONDS_PER_DAY + 60, EventKind::SelfExclusion),
        );
        let after = dom
            .ingest(&mut st, &stake_bet(3 * SECONDS_PER_DAY, 10.0))
            .unwrap();
        assert!(after.self_excluded);
        assert_eq!(after.message.headline, messages::SELF_EXCLUDED.headline);
        assert!(after.exposure_message.is_none());
        // The risk read is not hidden: the moderation signal still shows in the contributions.
        let moderator = after
            .contributions
            .iter()
            .find(|c| c.indicator == Indicator::Moderator)
            .unwrap();
        assert!(moderator.value > 0.0);
        // Sticky: later days stay self-excluded.
        assert!(dom.flush(&mut st).unwrap().self_excluded);
    }

    #[test]
    fn the_watermark_uses_the_gaming_day_offset() {
        // A +2h offset: 23:00 UTC is already 01:00 of the next gaming day, and 21:00 UTC is still
        // the same one. The watermark must bucket like ingest does, or it would close a gaming
        // day that is still in progress (or keep one open that has ended).
        let dom = Gambling::from_config(GamblingConfig {
            day_offset_secs: 2 * 3600,
            ..GamblingConfig::default()
        });
        let mut st = dom.new_state();
        let bet = PlayerEvent {
            account: "u".into(),
            ts: 10 * SECONDS_PER_DAY + 3600, // 01:00 UTC = 03:00 local, gaming day 10
            product: None,
            kind: EventKind::BetPlaced {
                stake: crate::money::Money::from_units(5.0),
            },
        };
        dom.ingest(&mut st, &bet);
        assert!(
            dom.advance_to(&mut st, 10 * SECONDS_PER_DAY + 21 * 3600)
                .is_none(),
            "21:00 UTC is still gaming day 10"
        );
        let closed = dom.advance_to(&mut st, 10 * SECONDS_PER_DAY + 23 * 3600);
        assert_eq!(
            closed.map(|a| a.day),
            Some(10),
            "23:00 UTC starts gaming day 11"
        );
    }

    /// A rule that looks further back than the snapshots kept could never fire: refused at load.
    #[test]
    fn a_pack_that_outreaches_the_window_is_refused() {
        let load = |span: &str| {
            let src = format!(
                "rule r:\n when frequency high over the last {span}\n then add 1 points\n because \"x\"\n"
            );
            Gambling::from_dsl_str(GamblingConfig::default(), &src)
        };
        assert!(load("32 days").is_ok());
        let err = load("33 days").err().expect("one too many");
        assert!(matches!(
            err,
            tw_lang::CompileDslError::Window {
                needed: 33,
                retained: 32
            }
        ));
        // 24 hours are one day; 32 of them reach one day too far back.
        assert!(load("768 hours").is_err());
        assert!(load("744 hours").is_ok());
    }

    /// The snapshots are stamped in seconds and no population table is calibrated: a pack written
    /// for another axis would mean something else in silence, and a quantile would never fire.
    #[test]
    fn a_pack_this_domain_cannot_honour_is_refused() {
        let load = |head: &str, when: &str| {
            let src = format!("{head}rule r:\n when {when}\n then add 1 points\n because \"x\"\n");
            Gambling::from_dsl_str(GamblingConfig::default(), &src).map(|_| ())
        };
        assert!(
            load(
                "timebase seconds\n",
                "frequency high over the last 2 seconds"
            )
            .is_ok()
        );
        for (axis, span) in [("milliseconds", "2 seconds"), ("units", "2 units")] {
            let err = load(
                &format!("timebase {axis}\n"),
                &format!("frequency high over the last {span}"),
            )
            .expect_err(axis);
            assert!(err.to_string().contains("timebase"), "{err}");
        }
        let err = load("", "frequency above population quantile 0.9").expect_err("quantile");
        assert!(err.to_string().contains("'r'"), "{err}");
    }

    /// The day's count of distinct products saturates: 256 of them used to count as none.
    #[test]
    fn a_day_of_256_products_does_not_count_as_none() {
        let dom = Gambling::new();
        let mut st = dom.new_state();
        for i in 0..256 {
            let stake = eur(1.0);
            let mut ev = bet(i, EventKind::BetPlaced { stake });
            ev.product = Some(format!("game-{i}"));
            dom.ingest(&mut st, &ev);
        }
        dom.flush(&mut st).unwrap();
        assert_eq!(st.history.back().unwrap().products, u8::MAX);
    }

    /// `i64::MAX` is a natural "close everything" watermark, and an event may carry any stamp: the
    /// gaming-day offset must not overflow on either.
    #[test]
    fn an_extreme_timestamp_does_not_overflow_the_gaming_day() {
        for offset in [7200, -7200] {
            let dom = Gambling::from_config(GamblingConfig {
                day_offset_secs: offset,
                ..GamblingConfig::default()
            });
            let mut st = dom.new_state();
            let stake = eur(1.0);
            dom.ingest(&mut st, &bet(129_600, EventKind::BetPlaced { stake })); // noon
            assert_eq!(dom.advance_to(&mut st, i64::MAX).map(|a| a.day), Some(1));
            for ts in [i64::MIN, i64::MAX] {
                let ev = bet(ts, EventKind::BetPlaced { stake });
                assert_eq!(
                    ev.gaming_day(offset),
                    ev.ts.saturating_add(offset).div_euclid(86_400)
                );
            }
        }
    }
}
