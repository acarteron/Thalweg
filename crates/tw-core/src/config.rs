//! Default score-to-level mapping. Domain-agnostic; a domain may override
//! [`crate::Domain::level_of`] with its own thresholds.

/// Level thresholds: 0 no signal, 1 watch, 2 moderate signal, 3 strong signal.
pub fn level_of(score: f64) -> u8 {
    if score >= 70.0 {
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
