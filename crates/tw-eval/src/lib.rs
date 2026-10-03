//! Domain-parametric backtest harness. The engine is generic over the domain; so is this.
//! It replays a stream through `Engine<D>`, records each emitted assessment as a
//! `(time, score)` point per subject, reads the ground-truth label and first-flag time from
//! each subject's final state, and turns that into detection metrics: a confusion matrix
//! and median lead at the domain's actionable level, plus a score-threshold sweep to an
//! operating point under a false-positive budget.
//!
//! Pre-label cutoff: a positive subject is scored only on what was known strictly BEFORE its
//! label (`time < label_time`). The label instant itself is excluded because the labelling
//! event is folded into that same assessment (a gambling intervention lands with the
//! self-exclusion that feeds the moderation indicator, on the same day), so keeping it would
//! let the label leak into the score. A positive that only reaches the actionable level at or
//! after its label is a miss (FN), reported separately by [`Report::late_detections`].
//! Negatives have no label and keep their whole series.
//!
//! The two traits below are what the harness needs from ANY domain. They live here (a
//! surface), not in the core: the core keeps `Assessment` and `State` opaque. Each domain
//! implements them on its own `Assessment` / `State` (see `tw_gambling::eval`,
//! `tw_fraud::eval`).

use std::collections::HashMap;
use tw_core::{Domain, Engine, Event};

/// What the harness reads from a single emitted assessment.
pub trait Outcome {
    fn subject(&self) -> &str;
    fn time(&self) -> i64;
    fn score(&self) -> f64;
    /// A secondary channel score, for domains that carry one (gambling's chronic-exposure
    /// channel). Defaults to 0.0 for single-channel domains (e.g. fraud), so they are unaffected.
    fn exposure(&self) -> f64 {
        0.0
    }
    /// Further assessments the same emission carries, later in time than this one: what a
    /// bucketing domain closed in the same call without an event of their own (gambling's empty
    /// days). The harness records them after this one, so the score series has a point for every
    /// time the domain scored. Empty by default, which is right for a domain that emits once per
    /// scored event (fraud, the marker domain).
    fn followed_by(&self) -> &[Self]
    where
        Self: Sized,
    {
        &[]
    }
}

/// What the harness reads from a subject's final state: the ground-truth incident/fraud
/// time (if any) and the first time the subject reached the actionable level.
pub trait Labeled {
    fn label_time(&self) -> Option<i64>;
    fn first_flag_time(&self) -> Option<i64>;
    /// First time the subject reached the actionable level on its secondary channel, if any.
    /// Defaults to `None` for single-channel domains.
    fn exposure_flag_time(&self) -> Option<i64> {
        None
    }
}

pub struct Subject {
    pub id: String,
    pub label_time: Option<i64>,
    pub first_flag_time: Option<i64>,
    /// First actionable time on the secondary (exposure) channel, if the domain has one.
    pub exposure_flag_time: Option<i64>,
    /// (time, score) for every assessment emitted for this subject, in arrival order.
    pub series: Vec<(i64, f64)>,
    /// (time, exposure) for every assessment, in arrival order. Empty for single-channel domains.
    pub exposure_series: Vec<(i64, f64)>,
}

impl Subject {
    fn is_positive(&self) -> bool {
        self.label_time.is_some()
    }
    /// Whether something observed at `time` may be used to score this subject: always for a
    /// negative, only strictly before the label for a positive (the pre-label cutoff).
    fn before_label(&self, time: i64) -> bool {
        self.label_time.is_none_or(|l| time < l)
    }
    /// Whether the subject reached the actionable level in time: a flag counts only if it
    /// lands before the label (see [`Subject::before_label`]).
    fn flagged_in_time(&self, flag: Option<i64>) -> bool {
        flag.is_some_and(|f| self.before_label(f))
    }
    /// Peak of `series` over the points usable under the pre-label cutoff.
    fn peak_of(&self, series: &[(i64, f64)]) -> f64 {
        series
            .iter()
            .filter(|&&(ts, _)| self.before_label(ts))
            .map(|&(_, s)| s)
            .fold(0.0, f64::max)
    }
    fn peak_score(&self) -> f64 {
        self.peak_of(&self.series)
    }
    fn peak_exposure(&self) -> f64 {
        self.peak_of(&self.exposure_series)
    }
    /// The combined-alert peak: the stronger channel's peak (drift vs exposure).
    fn peak_combined(&self) -> f64 {
        self.peak_score().max(self.peak_exposure())
    }
    /// Flagged on the combined alert iff either channel reached its actionable level.
    fn combined_flagged(&self) -> bool {
        self.flagged_in_time(self.first_flag_time) || self.flagged_in_time(self.exposure_flag_time)
    }
    /// First time the score reaches `t` (the flag time at threshold `t`), before the label.
    fn first_cross(&self, t: f64) -> Option<i64> {
        self.series
            .iter()
            .filter(|&&(ts, _)| self.before_label(ts))
            .find(|&&(_, s)| s >= t)
            .map(|&(ts, _)| ts)
    }
}

pub struct Report {
    pub subjects: Vec<Subject>,
}

#[derive(Default, Clone, Copy)]
pub struct Confusion {
    pub tp: u32,
    pub fp: u32,
    pub fn_: u32,
    pub tn: u32,
}

impl Confusion {
    pub fn precision(&self) -> f64 {
        let d = self.tp + self.fp;
        if d == 0 {
            0.0
        } else {
            self.tp as f64 / d as f64
        }
    }
    pub fn recall(&self) -> f64 {
        let d = self.tp + self.fn_;
        if d == 0 {
            0.0
        } else {
            self.tp as f64 / d as f64
        }
    }
    pub fn fpr(&self) -> f64 {
        let d = self.fp + self.tn;
        if d == 0 {
            0.0
        } else {
            self.fp as f64 / d as f64
        }
    }
}

pub struct OpPoint {
    pub threshold: f64,
    pub confusion: Confusion,
    pub median_lead: Option<f64>,
}

impl Report {
    pub fn positives(&self) -> usize {
        self.subjects.iter().filter(|s| s.is_positive()).count()
    }
    pub fn negatives(&self) -> usize {
        self.subjects.len() - self.positives()
    }

    /// Ids of negative subjects that were flagged anyway (the false positives), for review.
    pub fn flagged_negatives(&self) -> Vec<&str> {
        self.subjects
            .iter()
            .filter(|s| s.label_time.is_none() && s.first_flag_time.is_some())
            .map(|s| s.id.as_str())
            .collect()
    }

    /// Positives that reached the actionable level only at or after their label: too late to
    /// act on, so counted as FN by [`Report::default_confusion`], but worth reporting apart
    /// from the positives that never flagged at all.
    pub fn late_detections(&self) -> usize {
        self.subjects
            .iter()
            .filter(|s| s.is_positive() && s.first_flag_time.is_some())
            .filter(|s| !s.flagged_in_time(s.first_flag_time))
            .count()
    }

    /// Threshold-free ROC AUC over subjects, ranking each by its peak score (positives vs
    /// negatives). This is the metric the gambling-detection literature reports (AUROC), so
    /// it makes this harness comparable to published models on the same data. Ties take the
    /// average rank (the Mann-Whitney U identity). `None` unless both classes are present.
    /// A positive's peak only covers its pre-label points.
    pub fn roc_auc(&self) -> Option<f64> {
        let points: Vec<(f64, bool)> = self
            .subjects
            .iter()
            .map(|s| (s.peak_score(), s.is_positive()))
            .collect();
        auc_over(&points)
    }

    /// Confusion at the domain's actionable level (a subject is "flagged" iff it reached
    /// `first_flag_time`, and for a positive only if that was before its label).
    pub fn default_confusion(&self) -> Confusion {
        let mut c = Confusion::default();
        for s in &self.subjects {
            match (s.is_positive(), s.flagged_in_time(s.first_flag_time)) {
                (true, true) => c.tp += 1,
                (false, true) => c.fp += 1,
                (true, false) => c.fn_ += 1,
                (false, false) => c.tn += 1,
            }
        }
        c
    }

    /// Confusion at the actionable level on the EXPOSURE channel alone (flagged iff the subject
    /// reached `exposure_flag_time`, before the label for a positive). All-`None` for
    /// single-channel domains.
    pub fn exposure_confusion(&self) -> Confusion {
        let mut c = Confusion::default();
        for s in &self.subjects {
            match (s.is_positive(), s.flagged_in_time(s.exposure_flag_time)) {
                (true, true) => c.tp += 1,
                (false, true) => c.fp += 1,
                (true, false) => c.fn_ += 1,
                (false, false) => c.tn += 1,
            }
        }
        c
    }

    /// Confusion on the COMBINED alert (flagged iff EITHER channel reached actionable).
    pub fn combined_confusion(&self) -> Confusion {
        let mut c = Confusion::default();
        for s in &self.subjects {
            match (s.is_positive(), s.combined_flagged()) {
                (true, true) => c.tp += 1,
                (false, true) => c.fp += 1,
                (true, false) => c.fn_ += 1,
                (false, false) => c.tn += 1,
            }
        }
        c
    }

    /// Threshold-free ROC AUC ranking subjects by their EXPOSURE-channel peak.
    pub fn roc_auc_exposure(&self) -> Option<f64> {
        auc_over(
            &self
                .subjects
                .iter()
                .map(|s| (s.peak_exposure(), s.is_positive()))
                .collect::<Vec<_>>(),
        )
    }

    /// Threshold-free ROC AUC ranking subjects by their COMBINED-alert peak.
    pub fn roc_auc_combined(&self) -> Option<f64> {
        auc_over(
            &self
                .subjects
                .iter()
                .map(|s| (s.peak_combined(), s.is_positive()))
                .collect::<Vec<_>>(),
        )
    }

    /// Median lead (label time - first flag time) over the positives flagged strictly before
    /// their label (the TPs), at the domain's actionable level. Every lead is therefore
    /// positive; late flags are counted by [`Report::late_detections`] instead.
    pub fn default_median_lead(&self) -> Option<f64> {
        let leads: Vec<i64> = self
            .subjects
            .iter()
            .filter(|s| s.flagged_in_time(s.first_flag_time))
            .filter_map(|s| match (s.label_time, s.first_flag_time) {
                (Some(l), Some(f)) => Some(l - f),
                _ => None,
            })
            .collect();
        median(&leads)
    }

    fn confusion_at(&self, t: f64) -> Confusion {
        let mut c = Confusion::default();
        for s in &self.subjects {
            let flagged = s.peak_score() >= t;
            match (s.is_positive(), flagged) {
                (true, true) => c.tp += 1,
                (false, true) => c.fp += 1,
                (true, false) => c.fn_ += 1,
                (false, false) => c.tn += 1,
            }
        }
        c
    }

    fn median_lead_at(&self, t: f64) -> Option<f64> {
        let leads: Vec<i64> = self
            .subjects
            .iter()
            .filter(|s| s.is_positive() && s.peak_score() >= t)
            .filter_map(|s| Some(s.label_time? - s.first_cross(t)?))
            .collect();
        median(&leads)
    }

    /// Sweeps the score threshold and returns the highest-PRECISION operating point that
    /// still keeps recall at or above `min_recall` (a meaningful precision-first point: with
    /// no recall floor, precision is trivially 1.0 at the very top of the scale). Ties on
    /// precision break toward the higher recall. Needs both classes present.
    pub fn precision_point(&self, min_recall: f64) -> Option<OpPoint> {
        if self.positives() == 0 || self.negatives() == 0 {
            return None;
        }
        let mut best: Option<(f64, Confusion)> = None;
        let mut t = 0.0;
        while t <= 100.0 {
            let c = self.confusion_at(t);
            if c.recall() >= min_recall {
                let better = match best {
                    None => true,
                    Some((_, bc)) => {
                        c.precision() > bc.precision()
                            || (c.precision() == bc.precision() && c.recall() > bc.recall())
                    }
                };
                if better {
                    best = Some((t, c));
                }
            }
            t += 1.0;
        }
        best.map(|(threshold, confusion)| OpPoint {
            threshold,
            confusion,
            median_lead: self.median_lead_at(threshold),
        })
    }

    /// Sweeps the score threshold and returns the operating point with the most recall
    /// while keeping FPR within `fpr_budget`. Needs at least one positive and one negative
    /// subject (FPR and recall are otherwise undefined).
    pub fn operating_point(&self, fpr_budget: f64) -> Option<OpPoint> {
        if self.positives() == 0 || self.negatives() == 0 {
            return None;
        }
        // FPR is non-decreasing as the threshold drops, so the lowest threshold within the
        // budget gives the most recall. Scan from high to low and keep the last admissible.
        let mut best: Option<f64> = None;
        let mut t = 100.0;
        while t >= 0.0 {
            if self.confusion_at(t).fpr() <= fpr_budget {
                best = Some(t);
            }
            t -= 1.0;
        }
        best.map(|threshold| OpPoint {
            threshold,
            confusion: self.confusion_at(threshold),
            median_lead: self.median_lead_at(threshold),
        })
    }
}

/// Threshold-free ROC AUC over `(score, is_positive)` points (the Mann-Whitney U identity;
/// ties take the average rank). `None` unless both classes are present. Used both by
/// [`Report::roc_auc`] (one point per subject) and by the temporal holdout (one point per
/// scored subject prefix). Non-finite scores (NaN, infinities) carry no usable rank and are
/// ignored, so they can neither panic the sort nor split a tie group.
pub fn auc_over(points: &[(f64, bool)]) -> Option<f64> {
    let mut scored: Vec<(f64, bool)> = points.iter().copied().filter(|p| p.0.is_finite()).collect();
    let pos = scored.iter().filter(|&&(_, p)| p).count();
    let neg = scored.len() - pos;
    if pos == 0 || neg == 0 {
        return None;
    }
    scored.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut rank_sum_pos = 0.0;
    let mut i = 0;
    while i < scored.len() {
        let mut j = i;
        while j + 1 < scored.len() && scored[j + 1].0 == scored[i].0 {
            j += 1;
        }
        let avg_rank = (i + 1 + j + 1) as f64 / 2.0;
        for s in &scored[i..=j] {
            if s.1 {
                rank_sum_pos += avg_rank;
            }
        }
        i = j + 1;
    }
    let (pos, neg) = (pos as f64, neg as f64);
    Some((rank_sum_pos - pos * (pos + 1.0) / 2.0) / (pos * neg))
}

/// Confusion over `(score, is_positive)` points at a score `threshold` (flagged iff
/// `score >= threshold`). The transaction-level counterpart of [`Report::default_confusion`]:
/// one point per emitted assessment rather than one per subject.
pub fn confusion_over(points: &[(f64, bool)], threshold: f64) -> Confusion {
    let mut c = Confusion::default();
    for &(score, pos) in points {
        match (pos, score >= threshold) {
            (true, true) => c.tp += 1,
            (false, true) => c.fp += 1,
            (true, false) => c.fn_ += 1,
            (false, false) => c.tn += 1,
        }
    }
    c
}

/// Lowest score threshold whose FPR is within `fpr_budget` (so, most recall), over points.
/// Returns the threshold and its confusion. Needs at least one positive and one negative.
pub fn best_operating_point(points: &[(f64, bool)], fpr_budget: f64) -> Option<(f64, Confusion)> {
    let has_pos = points.iter().any(|&(_, p)| p);
    let has_neg = points.iter().any(|&(_, p)| !p);
    if !has_pos || !has_neg {
        return None;
    }
    let mut best = None;
    let mut t = 100.0;
    while t >= 0.0 {
        if confusion_over(points, t).fpr() <= fpr_budget {
            best = Some(t);
        }
        t -= 1.0;
    }
    best.map(|t| (t, confusion_over(points, t)))
}

/// Replays `events` through `Engine<D>` and collects a [`Report`]. Subjects are discovered
/// from the stream (so the harness needs no subject list), flushed at end of stream, and
/// their final state is read through [`Labeled`]. The events are replayed sorted by
/// (account, timestamp), and the subjects are reported sorted by account.
///
/// Two sources feed a [`Subject`]: the flag times come from the domain's STATE (`Labeled`) and
/// the score series from the EMITTED assessments (`Outcome`, with what each carries in
/// [`Outcome::followed_by`]). A domain must report every time it scores, or the state could
/// name a flag time the series has no point for, and `default_confusion` would count a flag
/// that `first_cross` and `operating_point` cannot find (docs/improvements.md, G1).
pub fn evaluate<D>(domain: D, events: Vec<D::Event>) -> Report
where
    D: Domain,
    D::Assessment: Outcome,
    D::State: Labeled,
{
    // The engine expects timestamps non-decreasing per account and the domains drop what is
    // not. A recorded dataset owes no such order, so the replay establishes it: stable, so
    // same-time events keep their recorded order.
    let mut events = events;
    events.sort_by(|a, b| {
        a.account()
            .cmp(b.account())
            .then(a.timestamp().cmp(&b.timestamp()))
    });

    let mut engine = Engine::new(domain);
    let mut series: HashMap<String, Vec<(i64, f64)>> = HashMap::new();
    let mut exposure: HashMap<String, Vec<(i64, f64)>> = HashMap::new();
    // An emitted assessment, then whatever it carries after it (`Outcome::followed_by`), so the
    // series holds every point the domain scored, in time order.
    fn record<A: Outcome>(
        a: &A,
        series: &mut HashMap<String, Vec<(i64, f64)>>,
        exposure: &mut HashMap<String, Vec<(i64, f64)>>,
    ) {
        series
            .entry(a.subject().to_string())
            .or_default()
            .push((a.time(), a.score()));
        exposure
            .entry(a.subject().to_string())
            .or_default()
            .push((a.time(), a.exposure()));
        for f in a.followed_by() {
            record(f, series, exposure);
        }
    }
    for ev in events {
        if let Some(a) = engine.ingest(ev) {
            record(&a, &mut series, &mut exposure);
        }
    }
    for a in engine.flush_all() {
        record(&a, &mut series, &mut exposure);
    }

    let subjects = engine
        .accounts()
        .into_iter()
        .map(|id| {
            let st = engine.state(id);
            Subject {
                label_time: st.and_then(|s| s.label_time()),
                first_flag_time: st.and_then(|s| s.first_flag_time()),
                exposure_flag_time: st.and_then(|s| s.exposure_flag_time()),
                series: series.remove(id).unwrap_or_default(),
                exposure_series: exposure.remove(id).unwrap_or_default(),
                id: id.to_string(),
            }
        })
        .collect();

    Report { subjects }
}

fn median(xs: &[i64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let mut v = xs.to_vec();
    v.sort_unstable();
    let n = v.len();
    Some(if n % 2 == 1 {
        v[n / 2] as f64
    } else {
        (v[n / 2 - 1] + v[n / 2]) as f64 / 2.0
    })
}

/// Prints the metrics a [`Report`] yields. `scale`/`unit` convert the domain's lead (in its
/// own time unit) into something readable (gambling lead is already in days; fraud lead is
/// in seconds, shown as hours).
pub fn print_metrics(title: &str, report: &Report, unit: &str, scale: f64) {
    println!("\n------------------------------------------------------------------");
    println!("{}", title);
    println!("------------------------------------------------------------------");
    println!(
        "subjects: {} ({} positive, {} negative)",
        report.subjects.len(),
        report.positives(),
        report.negatives()
    );

    if let Some(auc) = report.roc_auc() {
        println!("ROC AUC (threshold-free, peak score): {auc:.3}");
    }
    let c = report.default_confusion();
    println!(
        "at the actionable level: TP {} FP {} FN {} TN {}",
        c.tp, c.fp, c.fn_, c.tn
    );
    println!(
        "  precision {:.2} | recall {:.2} | FPR {:.2}",
        c.precision(),
        c.recall(),
        c.fpr()
    );
    let fps = report.flagged_negatives();
    if !fps.is_empty() {
        // List them when few; on a large population just show a sample (the full dump is noise).
        if fps.len() <= 20 {
            println!("  false positives: {}", fps.join(", "));
        } else {
            println!(
                "  false positives: {} (e.g. {}, ...)",
                fps.len(),
                fps[..10].join(", ")
            );
        }
    }
    let late = report.late_detections();
    if late > 0 {
        println!("  late detections (flagged at/after the label, counted as FN): {late}");
    }
    if let Some(l) = report.default_median_lead() {
        println!("  median lead: {:.1} {}", l * scale, unit);
    }

    match report.operating_point(0.05) {
        Some(op) => {
            println!(
                "operating point at FPR <= 5%: score threshold {:.0}",
                op.threshold
            );
            println!(
                "  recall {:.2} | precision {:.2} | FPR {:.2}{}",
                op.confusion.recall(),
                op.confusion.precision(),
                op.confusion.fpr(),
                match op.median_lead {
                    Some(l) => format!(" | median lead {:.1} {}", l * scale, unit),
                    None => String::new(),
                }
            );
        }
        None => println!("{}", no_operating_point_reason(report, 0.05)),
    }
}

/// Why [`Report::operating_point`] returned `None`: either a class is missing, or no
/// threshold on the sweep keeps FPR within the budget.
fn no_operating_point_reason(report: &Report, fpr_budget: f64) -> String {
    if report.positives() == 0 || report.negatives() == 0 {
        "operating-point sweep needs both positive and negative subjects.".to_string()
    } else {
        format!(
            "no score threshold keeps FPR <= {:.0}%: no operating point.",
            fpr_budget * 100.0
        )
    }
}

/// Transaction-level metrics: one prediction per emitted point, scored against a per-point
/// label (the proper granularity for fraud, where the subject-level [`Report`] is too coarse:
/// it asks only whether a card ever flagged).
pub fn print_tx_metrics(title: &str, points: &[(f64, bool)]) {
    println!("\n------------------------------------------------------------------");
    println!("{title}");
    println!("------------------------------------------------------------------");
    let pos = points.iter().filter(|&&(_, p)| p).count();
    println!(
        "transactions: {} ({} fraud, {} legit)",
        points.len(),
        pos,
        points.len() - pos
    );
    let c = confusion_over(points, tw_core::ACTIONABLE_SCORE);
    println!(
        "at the actionable level (score >= {}): precision {:.2} | recall {:.2} | FPR {:.3}",
        tw_core::ACTIONABLE_SCORE,
        c.precision(),
        c.recall(),
        c.fpr()
    );
    match best_operating_point(points, 0.05) {
        Some((t, c)) => println!(
            "operating point at FPR <= 5%: threshold {:.0} -> precision {:.2} | recall {:.2} | FPR {:.3}",
            t,
            c.precision(),
            c.recall(),
            c.fpr()
        ),
        None => println!("operating-point sweep needs both fraud and legit transactions."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subj(id: &str, label: Option<i64>, flag: Option<i64>, series: &[(i64, f64)]) -> Subject {
        Subject {
            id: id.to_string(),
            label_time: label,
            first_flag_time: flag,
            exposure_flag_time: None,
            series: series.to_vec(),
            exposure_series: Vec::new(),
        }
    }

    fn subj_exp(
        id: &str,
        label: Option<i64>,
        flag: Option<i64>,
        exp_flag: Option<i64>,
        exp_series: &[(i64, f64)],
    ) -> Subject {
        Subject {
            id: id.to_string(),
            label_time: label,
            first_flag_time: flag,
            exposure_flag_time: exp_flag,
            series: Vec::new(),
            exposure_series: exp_series.to_vec(),
        }
    }

    #[test]
    fn confusion_metrics_and_lead() {
        let r = Report {
            subjects: vec![
                subj("p1", Some(100), Some(90), &[(90, 50.0)]), // TP, lead 10
                subj("p2", Some(100), None, &[(10, 5.0)]),      // FN
                subj("n1", None, Some(80), &[(80, 60.0)]),      // FP
                subj("n2", None, None, &[(5, 2.0)]),            // TN
            ],
        };
        let c = r.default_confusion();
        assert_eq!((c.tp, c.fp, c.fn_, c.tn), (1, 1, 1, 1));
        assert!((c.precision() - 0.5).abs() < 1e-9);
        assert!((c.recall() - 0.5).abs() < 1e-9);
        assert!((c.fpr() - 0.5).abs() < 1e-9);
        assert_eq!(r.default_median_lead(), Some(10.0));
        assert_eq!(r.flagged_negatives(), vec!["n1"]);
    }

    #[test]
    fn operating_point_picks_lowest_threshold_within_budget() {
        let r = Report {
            subjects: vec![
                subj("p1", Some(200), Some(150), &[(150, 70.0)]),
                subj("p2", Some(200), Some(150), &[(150, 72.0)]),
                subj("n1", None, None, &[(0, 30.0)]),
                subj("n2", None, None, &[(0, 10.0)]),
            ],
        };
        // FPR must be 0, so the threshold has to clear the highest negative peak (30).
        let op = r
            .operating_point(0.0)
            .expect("has both positives and negatives");
        assert_eq!(op.threshold, 31.0);
        assert!((op.confusion.recall() - 1.0).abs() < 1e-9);
        assert!((op.confusion.fpr() - 0.0).abs() < 1e-9);
    }

    #[test]
    fn roc_auc_ranks_positives_above_negatives() {
        // Perfectly separable: every positive peaks above every negative -> AUC 1.0.
        let r = Report {
            subjects: vec![
                subj("p1", Some(1), None, &[(0, 80.0)]),
                subj("p2", Some(1), None, &[(0, 60.0)]),
                subj("n1", None, None, &[(0, 40.0)]),
                subj("n2", None, None, &[(0, 20.0)]),
            ],
        };
        assert_eq!(r.roc_auc(), Some(1.0));
        // One positive and one negative tied at 50 -> half credit on that pair.
        let r2 = Report {
            subjects: vec![
                subj("p1", Some(1), None, &[(0, 50.0)]),
                subj("n1", None, None, &[(0, 50.0)]),
            ],
        };
        assert_eq!(r2.roc_auc(), Some(0.5));
        // Single class -> undefined.
        assert_eq!(
            Report {
                subjects: vec![subj("p1", Some(1), None, &[(0, 90.0)])]
            }
            .roc_auc(),
            None
        );
    }

    #[test]
    fn precision_point_maximises_precision_above_a_recall_floor() {
        // p1 peaks at 90, p2 at 40; negatives at 50 and 10. A threshold of 51 catches only p1
        // (precision 1.0, recall 0.5); dropping to 41 catches p2 too but also n at 50 (precision
        // 2/3). With a 0.4 recall floor the higher-precision point (t in (50,90]) wins.
        let r = Report {
            subjects: vec![
                subj("p1", Some(1), None, &[(0, 90.0)]),
                subj("p2", Some(1), None, &[(0, 40.0)]),
                subj("n1", None, None, &[(0, 50.0)]),
                subj("n2", None, None, &[(0, 10.0)]),
            ],
        };
        let op = r.precision_point(0.4).expect("both classes present");
        assert!((op.confusion.precision() - 1.0).abs() < 1e-9);
        assert!((op.confusion.recall() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn operating_point_needs_both_classes() {
        let r = Report {
            subjects: vec![subj("p1", Some(1), Some(0), &[(0, 90.0)])],
        };
        assert!(r.operating_point(0.05).is_none());
    }

    #[test]
    fn combined_channel_unions_drift_and_exposure() {
        // p1: caught on drift only. p2: caught on exposure only (drift never fired). p3: missed
        // by both. n1: a control that only the exposure channel flags (a heavy recreational).
        let mut p1 = subj("p1", Some(100), Some(90), &[(90, 60.0)]);
        p1.exposure_series = vec![(90, 10.0)];
        let p2 = subj_exp("p2", Some(100), None, Some(80), &[(80, 55.0)]);
        let p3 = subj_exp("p3", Some(100), None, None, &[(50, 10.0)]);
        let n1 = subj_exp("n1", None, None, Some(70), &[(70, 50.0)]);
        let r = Report {
            subjects: vec![p1, p2, p3, n1],
        };
        // Drift channel alone: only p1 flagged (TP 1, FN 2), no control flagged.
        let drift = r.default_confusion();
        assert_eq!((drift.tp, drift.fp, drift.fn_), (1, 0, 2));
        // Exposure channel alone: p2 + the control n1 (TP 1, FP 1).
        let exp = r.exposure_confusion();
        assert_eq!((exp.tp, exp.fp), (1, 1));
        // Combined: p1 (drift) + p2 (exposure) caught, p3 missed, control n1 a false alarm.
        let comb = r.combined_confusion();
        assert_eq!((comb.tp, comb.fp, comb.fn_), (2, 1, 1));
    }

    #[test]
    fn a_flag_after_the_label_is_a_late_detection_not_a_tp() {
        // p1 flags at 90, before its label at 100: a TP with lead 10. p_late only crosses after
        // its label (at 110, peak 95); before the label it peaks at 10, below the control n1.
        let r = Report {
            subjects: vec![
                subj("p1", Some(100), Some(90), &[(90, 80.0)]),
                subj("p_late", Some(100), Some(110), &[(50, 10.0), (110, 95.0)]),
                subj("n1", None, None, &[(0, 40.0)]),
            ],
        };
        let c = r.default_confusion();
        assert_eq!((c.tp, c.fp, c.fn_, c.tn), (1, 0, 1, 1));
        assert_eq!(r.late_detections(), 1);
        assert_eq!(r.default_median_lead(), Some(10.0));
        // The post-label peak must not rank p_late above n1: one of two pairs is won.
        assert_eq!(r.roc_auc(), Some(0.5));
        // Nor may the threshold sweep flag it: at FPR 0 (t = 41) only p1 is caught.
        let op = r.operating_point(0.0).expect("both classes present");
        assert!((op.confusion.recall() - 0.5).abs() < 1e-9);
        assert_eq!(op.median_lead, Some(10.0));
    }

    #[test]
    fn the_label_instant_itself_is_excluded() {
        // The labelling event is folded into the assessment at the label time (the gambling
        // self-exclusion on the intervention day), so that point must not count.
        let mut p = subj("p", Some(83), Some(83), &[(80, 20.0), (83, 90.0)]);
        p.exposure_flag_time = Some(83);
        p.exposure_series = vec![(80, 5.0), (83, 70.0)];
        let r = Report {
            subjects: vec![p, subj("n1", None, None, &[(0, 30.0)])],
        };
        assert_eq!(r.default_confusion().tp, 0);
        assert_eq!(r.exposure_confusion().tp, 0);
        assert_eq!(r.combined_confusion().tp, 0);
        assert_eq!(r.late_detections(), 1);
        assert_eq!(r.roc_auc(), Some(0.0));
        assert_eq!(r.roc_auc_combined(), Some(0.0));
    }

    #[test]
    fn auc_over_ignores_non_finite_scores() {
        let pts = [
            (f64::NAN, true),
            (80.0, true),
            (f64::NAN, false),
            (20.0, false),
            (f64::INFINITY, false),
            (f64::NAN, true),
        ];
        assert_eq!(auc_over(&pts), Some(1.0));
        // Only NaN left for one class -> undefined, not a panic.
        assert_eq!(auc_over(&[(f64::NAN, true), (10.0, false)]), None);
    }

    #[test]
    fn no_operating_point_reason_names_the_budget_when_both_classes_exist() {
        // The control peaks at 100, so every threshold on the sweep flags it: FPR is 1.
        let r = Report {
            subjects: vec![
                subj("p1", Some(10), Some(5), &[(5, 60.0)]),
                subj("n1", None, None, &[(0, 100.0)]),
            ],
        };
        assert!(r.operating_point(0.05).is_none());
        let msg = no_operating_point_reason(&r, 0.05);
        assert!(msg.contains("FPR <= 5%"), "{msg}");
        let one_class = Report {
            subjects: vec![subj("p1", Some(10), Some(5), &[(5, 60.0)])],
        };
        assert!(no_operating_point_reason(&one_class, 0.05).contains("both positive and negative"));
    }
}
