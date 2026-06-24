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
        PageHinkley {
            delta: 0.5,
            lambda: 60.0,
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
