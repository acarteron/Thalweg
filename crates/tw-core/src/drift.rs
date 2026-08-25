//! Slow-drift detector (Page-Hinkley, a CUSUM variant) over a plain scalar series.
//! Captures the gradual upward drift that no fixed threshold fires on, because the
//! running mean catches up to it. Domain-agnostic: a domain feeds it whatever series
//! it cares about (gambling: daily net loss; fraud: transaction amount). Emits a
//! discrete signal for the explanation.
//!
//! # What happens AFTER a signal
//!
//! Firing always resets the cumulative sum, but what to do with the running MEAN is a policy, and
//! the two answers suit different readers. It used to be implicit; it is now
//! [`PageHinkley::with_restart`], because the wrong one is invisible until you read the detector
//! every tick.
//!
//! - **Keep the mean** (the default, and what gambling and fraud rely on). The reference stays the
//!   whole history, so a subject that moved up and STAYED up keeps signalling. Read as
//!   `last_signal_day` over a per-day series a hundred points long, that is the right answer: the
//!   escalation has not gone away just because it was reported once.
//! - **Re-baseline on the new regime** ([`PageHinkley::with_restart`]). The change point is an
//!   EVENT: once declared, the detector restarts its estimator on the regime it just found, so the
//!   same break is not rediscovered forever. This is what a host reading drift as a per-tick
//!   boolean wants, and without it the flag is a function of how long the session has been running
//!   rather than of what happened. See `D1` in `docs/improvements.md`.

#[derive(Clone, Debug)]
pub struct PageHinkley {
    delta: f64,
    lambda: f64,
    restart_on_signal: bool,
    mean: f64,
    cum: f64,
    min_cum: f64,
    n: u64,
    pub last_signal_day: Option<i64>,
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
    /// The mean is KEPT across signals. See [`Self::with_restart`] for the other policy, and the
    /// module docs for which reader wants which.
    pub fn with_params(delta: f64, lambda: f64) -> Self {
        Self::with_restart(delta, lambda, false)
    }

    /// As [`Self::with_params`], plus the post-signal policy. `restart_on_signal` re-bases the
    /// running mean on the value that fired, so a declared change point is not rediscovered
    /// against a reference the new regime has already left behind.
    pub fn with_restart(delta: f64, lambda: f64, restart_on_signal: bool) -> Self {
        PageHinkley {
            delta,
            lambda,
            restart_on_signal,
            mean: 0.0,
            cum: 0.0,
            min_cum: 0.0,
            n: 0,
            last_signal_day: None,
        }
    }

    /// Returns `true` if a change point (upward drift) is detected on this day.
    pub fn update(&mut self, x: f64, day: i64) -> bool {
        self.n += 1;
        self.mean += (x - self.mean) / self.n as f64;
        self.cum += x - self.mean - self.delta;
        if self.cum < self.min_cum {
            self.min_cum = self.cum;
        }
        let ph = self.cum - self.min_cum;
        if ph > self.lambda {
            self.last_signal_day = Some(day);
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
