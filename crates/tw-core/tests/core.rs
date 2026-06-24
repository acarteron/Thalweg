//! Domain-agnostic core tests: level thresholds and the slow-drift detector.

use tw_core::config::level_of;
use tw_core::drift::PageHinkley;

#[test]
fn levels_partition_the_score() {
    assert_eq!(level_of(0.0), 0);
    assert_eq!(level_of(19.9), 0);
    assert_eq!(level_of(20.0), 1);
    assert_eq!(level_of(45.0), 2);
    assert_eq!(level_of(70.0), 3);
}

#[test]
fn page_hinkley_fires_on_sustained_upward_drift() {
    let mut ph = PageHinkley::new();
    let mut fired = false;
    for d in 0..120 {
        // steadily increasing series
        if ph.update(d as f64 * 1.5, d) {
            fired = true;
        }
    }
    assert!(fired, "a sustained upward drift must fire Page-Hinkley");
    assert!(ph.last_signal_day.is_some());
}

#[test]
fn page_hinkley_quiet_on_stable_series() {
    let mut ph = PageHinkley::new();
    let mut fired = false;
    for d in 0..120 {
        let x = 10.0 + if d % 2 == 0 { 0.3 } else { -0.3 };
        if ph.update(x, d) {
            fired = true;
        }
    }
    assert!(!fired, "a stable series must not fire any drift");
}
