//! Default score-to-level mapping. Domain-agnostic; [`crate::fuse`] bands with [`level_of`], and
//! a domain that needs its own thresholds ignores the returned level and re-bands the score.

/// Level thresholds: 0 no signal, 1 watch, 2 moderate signal, 3 strong signal.
///
/// A NaN score is level 0, deliberately: it carries no evidence, and no evidence is no signal.
/// The fusion never produces one (see [`crate::fusion`]), so a NaN here means a caller banded a
/// value of its own.
pub fn level_of(score: f64) -> u8 {
    if score.is_nan() {
        0
    } else if score >= 70.0 {
        3
    } else if score >= 45.0 {
        2
    } else if score >= 20.0 {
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
