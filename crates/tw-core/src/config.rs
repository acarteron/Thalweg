//! Default score-to-level mapping. Domain-agnostic; [`crate::fuse`] bands with [`level_of`], and
//! a domain that needs its own thresholds ignores the returned level and re-bands the score.

/// The score at which a subject enters "watch" (level 1).
pub const WATCH_SCORE: f64 = 20.0;
/// The score at which a subject becomes ACTIONABLE (level 2, a moderate signal): the threshold
/// every harness, demo and operating point refers to. One constant, so a caller that sweeps or
/// reports "at the actionable level" cannot drift from the banding.
pub const ACTIONABLE_SCORE: f64 = 45.0;
/// The score at which the signal is strong (level 3).
pub const STRONG_SCORE: f64 = 70.0;

/// Level thresholds: 0 no signal, 1 watch, 2 moderate signal, 3 strong signal
/// ([`WATCH_SCORE`], [`ACTIONABLE_SCORE`], [`STRONG_SCORE`]).
///
/// A NaN score is level 0, deliberately: it carries no evidence, and no evidence is no signal.
/// The fusion never produces one (see [`crate::fusion`]), so a NaN here means a caller banded a
/// value of its own.
pub fn level_of(score: f64) -> u8 {
    if score.is_nan() {
        0
    } else if score >= STRONG_SCORE {
        3
    } else if score >= ACTIONABLE_SCORE {
        2
    } else if score >= WATCH_SCORE {
        1
    } else {
        0
    }
}

/// The level of `score` against a domain's own `cuts` (watch, actionable, strong; increasing),
/// with HYSTERESIS: a level is reached at its cut, but left only once the score falls
/// `hysteresis` points under that cut. `previous` is the level of the tick before (read as 3 if
/// above). A score hovering on a cut then keeps its level instead of flipping every tick.
///
/// With `hysteresis` 0 and the default cuts this is [`level_of`]. A NaN score is level 0, like
/// [`level_of`].
pub fn level_with(score: f64, cuts: [f64; 3], hysteresis: f64, previous: u8) -> u8 {
    if score.is_nan() {
        return 0;
    }
    let reached = cuts.iter().filter(|&&c| score >= c).count() as u8;
    let mut level = previous.min(3);
    if reached >= level {
        return reached;
    }
    // Falling: each level above the one reached is left only under its cut minus the hysteresis.
    while level > reached && score < cuts[usize::from(level) - 1] - hysteresis {
        level -= 1;
    }
    level
}

pub fn level_label(level: u8) -> &'static str {
    match level {
        0 => "no signal",
        1 => "watch",
        2 => "moderate signal",
        _ => "strong signal",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUTS: [f64; 3] = [WATCH_SCORE, ACTIONABLE_SCORE, STRONG_SCORE];

    /// Without hysteresis, the default cuts band exactly like `level_of`, whatever the level
    /// before.
    #[test]
    fn without_hysteresis_the_default_cuts_band_like_level_of() {
        for score in [0.0, 19.9, 20.0, 44.9, 45.0, 69.9, 70.0, 100.0] {
            for previous in 0..=3 {
                assert_eq!(
                    level_with(score, CUTS, 0.0, previous),
                    level_of(score),
                    "score {score}, niveau precedent {previous}"
                );
            }
        }
    }

    /// A level is reached at its cut, and left only `hysteresis` points under its cut.
    #[test]
    fn a_reached_level_is_left_only_hysteresis_points_under_its_cut() {
        // Rising: the cut alone, whatever the hysteresis.
        assert_eq!(level_with(46.0, CUTS, 8.0, 0), 2);
        // Level 2 holds down to 45 - 8 = 37.
        assert_eq!(level_with(40.0, CUTS, 8.0, 2), 2);
        assert_eq!(level_with(36.9, CUTS, 8.0, 2), 1);
        // Level 1 holds down to 20 - 8 = 12.
        assert_eq!(level_with(13.0, CUTS, 8.0, 1), 1);
        assert_eq!(level_with(11.9, CUTS, 8.0, 1), 0);
        // A fall crosses as many levels as it must, each under its own cut.
        assert_eq!(level_with(50.0, CUTS, 8.0, 3), 2);
        assert_eq!(level_with(5.0, CUTS, 8.0, 3), 0);
    }

    /// A NaN score is level 0, like `level_of`; a previous level above 3 is read as 3.
    #[test]
    fn a_nan_score_or_a_previous_level_out_of_range_stays_sound() {
        assert_eq!(level_with(f64::NAN, CUTS, 8.0, 2), 0);
        assert_eq!(level_with(10.0, CUTS, 0.0, 9), 0);
    }
}
