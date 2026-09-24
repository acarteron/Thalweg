//! Slow-drift detector (Page-Hinkley, a CUSUM variant) over a plain scalar series.
//! Captures the gradual upward drift that no fixed threshold fires on, because the
//! running mean catches up to it. Domain-agnostic: a domain feeds it whatever series
//! it cares about (gambling: daily net loss; fraud: transaction amount). Emits a
//! discrete signal for the explanation.
//!
//! # What happens AFTER a signal
//!
//! Firing always resets the cumulative sum, but what to do with the running MEAN is a policy, and
//! it decides whether drift is an EVENT or a STATE. It used to be implicit; it is now
//! [`PageHinkley::with_restart`], because the wrong one is invisible until you read the detector
//! every tick.
//!
//! - **Re-baseline on the new regime** (the DEFAULT). Once a change point is declared, the detector
//!   restarts its estimator on the regime it just found, so the same break is reported once rather
//!   than rediscovered forever. This is the behaviour a change-point test is named for, and it is
//!   what any reader testing the signal per tick needs.
//! - **Keep the mean** ([`PageHinkley::with_restart`] with `false`). The reference stays the whole
//!   history, so a subject that moved up and STAYED up keeps signalling. That answers a different
//!   question - "is this subject still above their historical norm" - and it is a legitimate one,
//!   but it is not a change-point test and it should be asked for explicitly.
//!
//! The default was the other way round until 2026-08-25. Keeping the mean makes the SAME break trip
//! the detector every `lambda / (x - mean - delta)` steps, so `last_signal_at` can land after the
//! alert it is supposed to explain, and a per-tick reader sees a flag that depends on how long the
//! session has run rather than on what happened. Flipping it was measured against the private
//! validation corpus first, on both domains: every figure identical. See `D1` in
//! `docs/improvements.md`.

#[derive(Clone, Debug)]
pub struct PageHinkley {
    delta: f64,
    lambda: f64,
    restart_on_signal: bool,
    mean: f64,
    cum: f64,
    min_cum: f64,
    n: u64,
    last_signal_at: Option<i64>,
}

impl PageHinkley {
    pub fn new() -> Self {
        // Reference defaults, calibrated for large-magnitude series (e.g. daily net loss).
        Self::with_params(0.5, 60.0)
    }

    /// Creates a detector with explicit sensitivity, for series whose scale differs from the
    /// reference defaults. `delta` is the per-step slack the running mean is allowed before a
    /// value counts as drift; `lambda` is the cumulative deviation that fires a change point.
    /// Smaller `delta`/`lambda` make the detector more sensitive (fires on smaller, shorter
    /// drifts) - appropriate for a bounded signal such as a `0..1` rate.
    ///
    /// The detector RE-BASELINES on each signal (see the module docs). Use [`Self::with_restart`]
    /// to opt out.
    ///
    /// # Panics
    ///
    /// If `delta` is not finite and `>= 0`, or `lambda` not finite and `> 0`: a negative slack
    /// counts a flat series as drift, and a zero threshold fires on any noise.
    pub fn with_params(delta: f64, lambda: f64) -> Self {
        Self::with_restart(delta, lambda, true)
    }

    /// As [`Self::with_params`], plus the post-signal policy. `restart_on_signal` re-bases the
    /// running mean on the value that fired, so a declared change point is not rediscovered
    /// against a reference the new regime has already left behind.
    ///
    /// # Panics
    ///
    /// On the same parameter ranges as [`Self::with_params`].
    pub fn with_restart(delta: f64, lambda: f64, restart_on_signal: bool) -> Self {
        assert!(
            delta.is_finite() && delta >= 0.0,
            "PageHinkley delta must be finite and >= 0, got {delta}"
        );
        assert!(
            lambda.is_finite() && lambda > 0.0,
            "PageHinkley lambda must be finite and > 0, got {lambda}"
        );
        PageHinkley {
            delta,
            lambda,
            restart_on_signal,
            mean: 0.0,
            cum: 0.0,
            min_cum: 0.0,
            n: 0,
            last_signal_at: None,
        }
    }

    /// Where the last change point was declared: the `at` passed to the [`Self::update`] that
    /// fired, in whatever unit the caller indexes its series by (a day, a transaction index, a
    /// tick). `None` until the detector first fires.
    pub fn last_signal_at(&self) -> Option<i64> {
        self.last_signal_at
    }

    /// Returns `true` if a change point (upward drift) is detected on this step. `at` is the
    /// caller's position in the series, recorded as [`Self::last_signal_at`] when it fires.
    ///
    /// A non-finite `x` (NaN or an infinity) is IGNORED and returns `false`: it is not counted
    /// in the running mean, which it would otherwise turn into NaN for good (and a NaN sum never
    /// crosses `lambda` again, so the detector would go silent forever).
    pub fn update(&mut self, x: f64, at: i64) -> bool {
        if !x.is_finite() {
            return false;
        }
        self.n += 1;
        self.mean += (x - self.mean) / self.n as f64;
        self.cum += x - self.mean - self.delta;
        if self.cum < self.min_cum {
            self.min_cum = self.cum;
        }
        let ph = self.cum - self.min_cum;
        if ph > self.lambda {
            self.last_signal_at = Some(at);
            self.cum = 0.0;
            self.min_cum = 0.0;
            if self.restart_on_signal {
                // The estimator restarts on the regime just found. Without this the reference
                // stays the pre-break history, `x - mean` stays large, and the SAME break trips
                // the detector again every `lambda / (x - mean - delta)` steps.
                self.mean = x;
                self.n = 1;
            }
            true
        } else {
            false
        }
    }
}

impl Default for PageHinkley {
    fn default() -> Self {
        Self::new()
    }
}
