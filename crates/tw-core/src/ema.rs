//! Exponential moving average: a generic one-scalar smoother. The first value seeds the
//! average; subsequent values blend in with weight `alpha`. The alpha is supplied per
//! update so the smoother itself carries no configuration (and has a meaningful default).
//!
//! A non-finite sample (NaN or an infinity) is IGNORED: it neither seeds nor moves the
//! average. One such sample would otherwise poison the state for good, since every later
//! blend inherits it.

#[derive(Clone, Debug, Default)]
pub struct Ema {
    value: Option<f64>,
}

impl Ema {
    pub fn new() -> Self {
        Ema::default()
    }

    /// Blends `raw` into the running average and returns the new value. The first call
    /// seeds the average with `raw` (no smoothing yet). A non-finite `raw` is skipped and the
    /// current average is returned unchanged (`0.0` if nothing has seeded it yet).
    ///
    /// # Panics
    ///
    /// If `alpha` is not in `(0, 1]`: outside it the average stops being a blend (it freezes
    /// on its seed at 0, and diverges above 1).
    pub fn update(&mut self, raw: f64, alpha: f64) -> f64 {
        assert!(
            alpha > 0.0 && alpha <= 1.0,
            "Ema alpha must be in (0, 1], got {alpha}"
        );
        if !raw.is_finite() {
            return self.value.unwrap_or(0.0);
        }
        let v = match self.value {
            Some(prev) => prev * (1.0 - alpha) + raw * alpha,
            None => raw,
        };
        self.value = Some(v);
        v
    }

    pub fn value(&self) -> Option<f64> {
        self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_non_finite_sample_is_ignored() {
        let mut ema = Ema::new();
        assert_eq!(ema.update(f64::NAN, 0.5), 0.0, "rien ne seme la moyenne");
        assert_eq!(ema.value(), None);
        ema.update(10.0, 0.5);
        assert_eq!(ema.update(f64::NAN, 0.5), 10.0);
        assert_eq!(ema.update(f64::INFINITY, 0.5), 10.0);
        assert_eq!(ema.update(f64::NEG_INFINITY, 0.5), 10.0);
        assert_eq!(ema.update(20.0, 0.5), 15.0, "la moyenne reste vivante");
    }

    #[test]
    #[should_panic(expected = "alpha")]
    fn an_alpha_above_one_is_rejected() {
        Ema::new().update(1.0, 1.5);
    }

    #[test]
    #[should_panic(expected = "alpha")]
    fn a_nan_alpha_is_rejected() {
        Ema::new().update(1.0, f64::NAN);
    }
}
