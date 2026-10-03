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

pub fn level_label(level: u8) -> &'static str {
    match level {
        0 => "no signal",
        1 => "watch",
        2 => "moderate signal",
        _ => "strong signal",
    }
}
