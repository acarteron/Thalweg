//! Exponential moving average: a generic one-scalar smoother. The first value seeds the
//! average; subsequent values blend in with weight `alpha`. The alpha is supplied per
//! update so the smoother itself carries no configuration (and has a meaningful default).

#[derive(Clone, Debug, Default)]
pub struct Ema {
    value: Option<f64>,
}

impl Ema {
    pub fn new() -> Self {
        Ema::default()
    }

    /// Blends `raw` into the running average and returns the new value. The first call
    /// seeds the average with `raw` (no smoothing yet).
    pub fn update(&mut self, raw: f64, alpha: f64) -> f64 {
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
