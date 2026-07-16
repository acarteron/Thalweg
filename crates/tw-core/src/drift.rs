//! Slow-drift detector (Page-Hinkley, a CUSUM variant) over a plain scalar series.
//! Captures the gradual upward drift that no fixed threshold fires on, because the
//! running mean catches up to it. Domain-agnostic: a domain feeds it whatever series
//! it cares about (gambling: daily net loss; fraud: transaction amount). Emits a
//! discrete signal for the explanation.

#[derive(Clone, Debug)]
pub struct PageHinkley {
    delta: f64,
    lambda: f64,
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
    pub fn with_params(delta: f64, lambda: f64) -> Self {
        PageHinkley {
            delta,
            lambda,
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
