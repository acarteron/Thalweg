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

/// A step, smoothed the way an interactive host smooths: quiet, then durably better. Replays the
/// game director's actual parameters (delta 0.02, lambda 1.0, marker EMA alpha 0.15, 1 Hz).
fn step_series() -> Vec<f64> {
    let mut ema: Option<f64> = None;
    (0..1800)
        .map(|t| {
            let raw = if t < 600 { 0.15 } else { 0.50 };
            let v = match ema {
                Some(prev) => prev * 0.85 + raw * 0.15,
                None => raw,
            };
            ema = Some(v);
            v
        })
        .collect()
}

fn fires(ph: &mut PageHinkley, series: &[f64]) -> Vec<i64> {
    series
        .iter()
        .enumerate()
        .filter_map(|(t, &x)| ph.update(x, t as i64).then_some(t as i64))
        .collect()
}

/// THE property, and the reason the default is what it is: keeping the mean makes a change point
/// recur forever, because the reference never reaches the regime that broke it. Harmless for a
/// reader that only wants `last_signal_day`, which is why the per-day domains never saw it; fatal
/// for one that reads the signal every tick. Opting back in must still BE possible, and must still
/// behave this way - that is what this pins.
#[test]
fn keeping_the_mean_rediscovers_the_same_break_forever() {
    let mut ph = PageHinkley::with_restart(0.02, 1.0, false);
    let signals = fires(&mut ph, &step_series());
    assert!(
        signals.len() > 50,
        "the default policy keeps re-firing on one break, got {} signals",
        signals.len()
    );
    assert!(
        signals.iter().any(|&t| t > 1500),
        "and it is still firing 15 minutes later: last signal at {:?}",
        signals.last()
    );
}

/// With the restart, the same break is an EVENT: declared once, on the tick it happened. Built
/// through `with_params` on purpose - this is the DEFAULT policy, and the test says so.
#[test]
fn restarting_reports_a_change_point_once() {
    let mut ph = PageHinkley::with_params(0.02, 1.0);
    let signals = fires(&mut ph, &step_series());
    assert_eq!(
        signals.len(),
        1,
        "a change point is one event, got {signals:?}"
    );
    assert!(
        (600..640).contains(&signals[0]),
        "and it lands just after the break at t=600, got {}",
        signals[0]
    );
}

/// The restart must not invent breaks: a series that never changes regime stays silent under
/// either policy. Otherwise the fix would trade a stuck flag for a chattering one.
#[test]
fn restarting_stays_quiet_without_a_regime_change() {
    let flat: Vec<f64> = (0..1800).map(|_| 0.30).collect();
    let mut ph = PageHinkley::with_restart(0.02, 1.0, true);
    assert!(
        fires(&mut ph, &flat).is_empty(),
        "a flat series has no change point"
    );
}
