//! Exponential moving average: a generic one-scalar smoother. The first value seeds the
//! average; subsequent values blend in with weight `alpha`. The alpha is supplied per
//! update so the smoother itself carries no configuration (and has a meaningful default).
//!
//! A non-finite sample (NaN or an infinity) is IGNORED: it neither seeds nor moves the
//! average. One such sample would otherwise poison the state for good, since every later
//! blend inherits it.
//!
//! An alpha is a weight PER UPDATE, so the same alpha means a different speed at a different
//! update rate. [`half_life_alpha`] gives the alpha for a smoothing declared on the time axis
//! instead: a half-life, and the time elapsed since the previous update.

use std::f64::consts::LN_2;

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

/// The alpha that makes an [`Ema`] forget with half-life `half_life` when `dt` has elapsed since
/// its previous update (both in the same unit): `1 - 0.5^(dt / half_life)`. Updated with it, the
/// weight of an old value halves every `half_life`, whatever the update rate: one update after
/// `2h`, or two after `h` each, land on the same average for a constant input.
///
/// A `dt` that is not above 0 (two updates at the same instant, or out of order) returns the
/// smallest positive alpha: time did not advance, so the average moves by nothing measurable, but
/// a first value still seeds it. The result is always in `(0, 1]`, what [`Ema::update`] accepts.
///
/// Computed with `+ - * /` only, in a fixed order: IEEE 754 rounds those exactly on every target,
/// so the alpha is the same bit for bit natively and in WASM, which a libm call such as
/// `f64::powf` does not promise.
///
/// # Panics
///
/// If `half_life` is not finite and above 0.
pub fn half_life_alpha(dt: f64, half_life: f64) -> f64 {
    assert!(
        half_life.is_finite() && half_life > 0.0,
        "half-life must be finite and above 0, got {half_life}"
    );
    let x = dt / half_life;
    // Not above 0, NaN included.
    if x.is_nan() || x <= 0.0 {
        return f64::MIN_POSITIVE;
    }
    // Past 64 half-lives, 0.5^x is below 2^-64 and 1 - 0.5^x rounds to exactly 1.
    if x >= 64.0 {
        return 1.0;
    }
    (1.0 - half_pow(x)).clamp(f64::MIN_POSITIVE, 1.0)
}

/// `0.5^x` for `0 < x < 64`, without libm: `0.5^floor(x)` by exact halvings, times
/// `e^(-frac(x) ln 2)` by its Taylor series. `|frac(x) ln 2| < 0.7`, so 24 terms are well past f64
/// precision.
fn half_pow(x: f64) -> f64 {
    let whole = x.floor();
    let y = -(x - whole) * LN_2;
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..=24 {
        term *= y / f64::from(k);
        sum += term;
    }
    for _ in 0..whole as u32 {
        sum *= 0.5;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_half_life_halves_the_weight_whatever_the_rate() {
        // One half-life: a whole number of halvings is exact, so the old value keeps exactly
        // half its weight.
        assert_eq!(half_life_alpha(2.0, 2.0), 0.5);
        assert_eq!(half_life_alpha(1.0, 1.0), 0.5);
        // Agrees with the closed form to within a few ulps (powf only as the test oracle: its
        // own last bits depend on the libm, so it cannot be pinned bit for bit).
        for &(dt, h) in &[
            (0.25, 2.409),
            (1.0, 2.409),
            (3.7, 0.9),
            (250.0, 1000.0),
            (40.0, 1.0),
        ] {
            let want = 1.0 - 0.5f64.powf(dt / h);
            let got = half_life_alpha(dt, h);
            assert!(
                ((got - want) / want).abs() < 1e-15,
                "{dt} / {h}: {got:e} vs {want:e}"
            );
        }
        // A constant input pushed at 4 Hz or at 1 Hz lands on the same average after 1 s.
        let (mut fast, mut slow) = (Ema::new(), Ema::new());
        fast.update(0.0, 1.0);
        slow.update(0.0, 1.0);
        for _ in 0..4 {
            fast.update(1.0, half_life_alpha(0.25, 2.0));
        }
        slow.update(1.0, half_life_alpha(1.0, 2.0));
        assert!((fast.value().unwrap() - slow.value().unwrap()).abs() < 1e-15);
    }

    #[test]
    fn time_that_does_not_advance_moves_nothing() {
        assert_eq!(half_life_alpha(0.0, 1.0), f64::MIN_POSITIVE);
        assert_eq!(half_life_alpha(-3.0, 1.0), f64::MIN_POSITIVE);
        assert_eq!(half_life_alpha(f64::NAN, 1.0), f64::MIN_POSITIVE);
        assert_eq!(half_life_alpha(1e9, 1.0), 1.0);
        let mut ema = Ema::new();
        ema.update(4.0, 1.0);
        assert_eq!(ema.update(100.0, half_life_alpha(0.0, 1.0)), 4.0);
    }

    /// The claim is `+ - * /` only, in a fixed order, hence the same bits on every target. These
    /// are the bits this implementation produces; a libm call or a reordering would move them.
    #[test]
    fn half_life_alpha_is_bit_exact() {
        for &(dt, h, bits) in &[
            (0.25, 2.409, 0x3fb1_c4a5_6e29_0c18_u64),
            (1.0, 2.409, 0x3fd0_009e_16e6_a740),
            (3.7, 0.9, 0x3fee_25f3_bfed_10bb),
            (250.0, 1000.0, 0x3fc4_5d81_9a94_b148),
            (40.0, 1.0, 0x3fef_ffff_ffff_e000),
            (0.001, 1.0, 0x3f46_b486_78fb_8400),
        ] {
            let got = half_life_alpha(dt, h);
            assert_eq!(
                got.to_bits(),
                bits,
                "{dt} / {h}: got {:#018x} ({got:e})",
                got.to_bits()
            );
        }
    }

    #[test]
    #[should_panic(expected = "half-life")]
    fn a_zero_half_life_is_rejected() {
        half_life_alpha(1.0, 0.0);
    }

    /// Alpha 0 freezes the average on its seed; a negative one blends the wrong way. Both were
    /// documented as refused, neither was pinned.
    #[test]
    #[should_panic(expected = "alpha")]
    fn a_zero_alpha_is_rejected() {
        Ema::new().update(1.0, 0.0);
    }

    #[test]
    #[should_panic(expected = "alpha")]
    fn a_negative_alpha_is_rejected() {
        Ema::new().update(1.0, -0.1);
    }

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
