//! Domain-agnostic core tests: level thresholds, the slow-drift detector, the smoother, the rule
//! pack, the stats helpers and the engine's routing / flush / forget contract.

use std::collections::VecDeque;

use tw_core::config::level_of;
use tw_core::drift::PageHinkley;
use tw_core::stats::{clamp01, last_k, mean, slope, std_dev};
use tw_core::{Domain, Ema, Engine, Event, Rule, RulePack};

#[test]
fn levels_partition_the_score() {
    assert_eq!(level_of(0.0), 0);
    assert_eq!(level_of(19.9), 0);
    assert_eq!(level_of(20.0), 1);
    assert_eq!(level_of(44.999), 1);
    assert_eq!(level_of(45.0), 2);
    assert_eq!(level_of(69.999), 2);
    assert_eq!(level_of(70.0), 3);
    assert_eq!(level_of(100.0), 3);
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
    assert!(ph.last_signal_at().is_some());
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
/// reader that only wants `last_signal_at`, which is why the per-day domains never saw it; fatal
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

// ---- Page-Hinkley: the D1 figures, pinned exactly ----------------------------------------------

/// Deterministic zero-mean noise in `[-amp, amp)` (splitmix64, fixed seed): no RNG dependency, and
/// the same bytes on every run and platform.
fn noise(n: usize, amp: f64, seed: u64) -> Vec<f64> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            let u = (z >> 11) as f64 / (1u64 << 53) as f64;
            (u * 2.0 - 1.0) * amp
        })
        .collect()
}

/// `page_hinkley_quiet_on_stable_series` passes trivially: its +/-0.3 wobble never exceeds the 0.5
/// slack, so `x - mean - delta` is negative on every step. This is the real negative: a flat level
/// under noise whose amplitude is several times `delta`, so individual steps DO push the cumulative
/// sum up, and only the absence of a regime change keeps it under `lambda`. Checked under both
/// post-signal policies and at both parameter scales in use (the reference defaults, and the game
/// director's `delta 0.02`, `lambda 1.0`).
#[test]
fn page_hinkley_quiet_on_noisy_flat_series_under_both_policies() {
    let cases = [
        // (delta, lambda, level, noise amplitude)
        (0.5, 60.0, 10.0, 3.0),
        (0.02, 1.0, 0.30, 0.10),
    ];
    for (delta, lambda, level, amp) in cases {
        assert!(
            amp > delta,
            "the noise must exceed the slack to mean anything"
        );
        let series: Vec<f64> = noise(1800, amp, 0x5EED)
            .into_iter()
            .map(|e| level + e)
            .collect();
        let above = series.iter().filter(|&&x| x - level > delta).count();
        assert!(above > 100, "the noise must actually cross the slack often");
        for restart in [false, true] {
            let mut ph = PageHinkley::with_restart(delta, lambda, restart);
            let signals = fires(&mut ph, &series);
            assert!(
                signals.is_empty(),
                "noisy flat series fired (delta {delta}, lambda {lambda}, restart {restart}): \
                 {signals:?}"
            );
        }
    }
}

/// The D1 table in `docs/improvements.md`, first two rows, pinned to the exact figures (the looser
/// property tests above would survive the numbers drifting).
#[test]
fn step_fire_counts_match_the_documented_figures() {
    let series = step_series();

    let mut kept = PageHinkley::with_restart(0.02, 1.0, false);
    let k = fires(&mut kept, &series);
    assert_eq!(k.len(), 188, "mean kept: 188 signals");
    assert_eq!(k.first(), Some(&607), "first signal 7 s after the break");
    assert_eq!(k.last(), Some(&1794), "still firing at the end of the run");
    assert_eq!(kept.last_signal_at(), Some(1794));

    let mut restarted = PageHinkley::with_restart(0.02, 1.0, true);
    let r = fires(&mut restarted, &series);
    assert_eq!(r, vec![607], "restart: a single signal at t=607");
    assert_eq!(restarted.last_signal_at(), Some(607));
}

/// A FRESH detector on the same step: fed the smoothed series from the break (t=600) on, with no
/// quiet history before it. Measured on this code: 2 signals with the mean kept, 1 with the
/// restart. (The third row of the D1 table reads 0 for the mean-kept case; that figure does not
/// reproduce with this setup.) What the test pins is the point of that row: the SAME event fires
/// far less often without ten minutes of history behind it, so the kept-mean verdict depends on
/// session length.
#[test]
fn fresh_detector_on_the_step_fires_far_less_than_one_with_history() {
    let series = step_series();
    let tail = &series[600..];

    let mut kept = PageHinkley::with_restart(0.02, 1.0, false);
    assert_eq!(fires(&mut kept, tail), vec![18, 42]);

    let mut restarted = PageHinkley::with_restart(0.02, 1.0, true);
    assert_eq!(fires(&mut restarted, tail), vec![18]);
}

// ---- Ema ----------------------------------------------------------------------------------------

#[test]
fn ema_is_empty_until_first_update_which_seeds_it() {
    let mut e = Ema::new();
    assert_eq!(e.value(), None);
    // The first value seeds the average whatever the alpha.
    assert_eq!(e.update(40.0, 0.1), 40.0);
    assert_eq!(e.value(), Some(40.0));
}

#[test]
fn ema_blends_with_alpha() {
    let mut e = Ema::new();
    e.update(10.0, 0.25);
    // 10 * 0.75 + 30 * 0.25 = 15
    assert!((e.update(30.0, 0.25) - 15.0).abs() < 1e-12);
    // 15 * 0.75 + 15 * 0.25 = 15: a constant input is a fixed point.
    assert!((e.update(15.0, 0.25) - 15.0).abs() < 1e-12);
    assert_eq!(e.value(), Some(15.0));
}

#[test]
fn ema_alpha_one_tracks_the_input() {
    // alpha 0 would freeze on the seed, which is why it is refused (see ema.rs).
    let mut track = Ema::new();
    track.update(1.0, 1.0);
    assert_eq!(track.update(7.0, 1.0), 7.0, "alpha 1 follows the input");
}

#[test]
fn ema_converges_monotonically_to_a_step() {
    let mut e = Ema::new();
    e.update(0.0, 0.2);
    let mut prev = 0.0;
    for _ in 0..200 {
        let v = e.update(1.0, 0.2);
        assert!(v >= prev && v <= 1.0);
        prev = v;
    }
    assert!((prev - 1.0).abs() < 1e-12);
}

// ---- stats helpers ------------------------------------------------------------------------------

#[test]
fn stats_on_empty_and_single_inputs() {
    assert_eq!(mean(&[]), 0.0);
    assert_eq!(mean(&[4.5]), 4.5);
    assert_eq!(std_dev(&[], 0.0), 0.0);
    assert_eq!(std_dev(&[4.5], 4.5), 0.0, "one sample has no spread");
    assert_eq!(slope(&[]), 0.0);
    assert_eq!(slope(&[4.5]), 0.0, "one point has no trend");

    let empty: VecDeque<u32> = VecDeque::new();
    assert!(last_k(&empty, 3).is_empty());
    let one: VecDeque<u32> = VecDeque::from([9]);
    assert_eq!(last_k(&one, 3), vec![&9]);
    assert!(last_k(&one, 0).is_empty());
}

#[test]
fn stats_on_known_values() {
    let xs = [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0];
    let m = mean(&xs);
    assert_eq!(m, 5.0);
    // Sample (n - 1) standard deviation: sum of squares 32 over 7.
    assert!((std_dev(&xs, m) - (32.0f64 / 7.0).sqrt()).abs() < 1e-12);

    assert!((slope(&[1.0, 3.0, 5.0, 7.0]) - 2.0).abs() < 1e-12);
    assert!(slope(&[5.0, 5.0, 5.0]).abs() < 1e-12);
    assert!((slope(&[3.0, 1.0]) + 2.0).abs() < 1e-12);

    let h: VecDeque<u32> = (1..=5).collect();
    assert_eq!(last_k(&h, 2), vec![&4, &5], "the LAST k, oldest first");
    assert_eq!(last_k(&h, 9).len(), 5);
}

#[test]
fn clamp01_bounds_finite_values() {
    assert_eq!(clamp01(-0.5), 0.0);
    assert_eq!(clamp01(0.0), 0.0);
    assert_eq!(clamp01(0.42), 0.42);
    assert_eq!(clamp01(1.0), 1.0);
    assert_eq!(clamp01(3.0), 1.0);
}

/// The max-then-min order is deliberate: `NaN.max(0.0)` is 0, where `f64::clamp` would hand the
/// NaN through. The comment in stats.rs claims it; this pins it, infinities included.
#[test]
fn clamp01_maps_nan_to_zero() {
    assert_eq!(clamp01(f64::NAN), 0.0);
    assert_eq!(clamp01(f64::INFINITY), 1.0);
    assert_eq!(clamp01(f64::NEG_INFINITY), 0.0);
}

// ---- RulePack -----------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum K {
    A,
    B,
    C,
}

fn rule(id: &'static str, key: K, threshold: f64, bonus: f64) -> Rule<K> {
    Rule {
        id,
        key,
        threshold,
        bonus,
        reason: "test",
    }
}

#[test]
fn rules_fire_at_or_above_threshold_only() {
    let pack = RulePack {
        bonus_cap: 100.0,
        rules: vec![rule("a", K::A, 0.5, 10.0), rule("b", K::B, 0.5, 5.0)],
    };
    let (t, bonus) = pack.evaluate(&[(K::A, 0.5), (K::B, 0.4999)]);
    assert_eq!(
        t.len(),
        1,
        "the threshold is inclusive, and just below does not fire"
    );
    assert_eq!(t[0].id, "a");
    assert_eq!(t[0].key, K::A);
    assert_eq!(t[0].value, 0.5);
    assert_eq!(t[0].bonus, 10.0);
    assert_eq!(bonus, 10.0);

    let (t, bonus) = pack.evaluate(&[(K::A, 0.1), (K::B, 0.1)]);
    assert!(t.is_empty());
    assert_eq!(bonus, 0.0);
}

#[test]
fn rule_bonus_sums_then_caps() {
    let rules = vec![
        rule("a", K::A, 0.5, 10.0),
        rule("b", K::B, 0.5, 8.0),
        rule("c", K::C, 0.5, 7.0),
    ];
    let values = [(K::A, 0.9), (K::B, 0.9), (K::C, 0.9)];

    let roomy = RulePack {
        bonus_cap: 100.0,
        rules: rules.clone(),
    };
    let (t, bonus) = roomy.evaluate(&values);
    assert_eq!(bonus, 25.0, "under the cap the bonuses add up");
    assert_eq!(t.len(), 3);

    let capped = RulePack {
        bonus_cap: 20.0,
        rules,
    };
    let (t, bonus) = capped.evaluate(&values);
    assert_eq!(bonus, 20.0, "the total is capped");
    assert_eq!(
        t.len(),
        3,
        "the cap limits the bonus, not the reported triggers"
    );
    assert_eq!(
        t.iter().map(|t| t.bonus).sum::<f64>(),
        25.0,
        "each trigger keeps its own uncapped bonus for the explanation"
    );
}

#[test]
fn triggers_follow_rule_order_and_share_keys() {
    let pack = RulePack {
        bonus_cap: 100.0,
        rules: vec![
            rule("b_hi", K::B, 0.8, 3.0),
            rule("a", K::A, 0.2, 1.0),
            rule("b_lo", K::B, 0.3, 2.0),
        ],
    };
    // Value order in the input does not matter; rule order does.
    let (t, bonus) = pack.evaluate(&[(K::A, 0.5), (K::B, 0.9)]);
    let ids: Vec<_> = t.iter().map(|t| t.id).collect();
    assert_eq!(ids, ["b_hi", "a", "b_lo"]);
    assert_eq!(bonus, 6.0);
}

// ---- Engine: routing, flush, forget --------------------------------------------------------------

struct Tick {
    account: &'static str,
    t: i64,
    v: i64,
}

impl Event for Tick {
    fn account(&self) -> &str {
        self.account
    }
    fn timestamp(&self) -> i64 {
        self.t
    }
}

#[derive(Default, Debug, PartialEq)]
struct Acc {
    seen: Vec<i64>,
    pending: i64,
    flushed: u32,
}

/// Emits the running sum every third event of an account; flush emits whatever is pending.
struct Summer;

impl Domain for Summer {
    type Event = Tick;
    type State = Acc;
    type Assessment = (i64, i64);

    fn new_state(&self) -> Acc {
        Acc::default()
    }

    fn ingest(&self, st: &mut Acc, ev: &Tick) -> Option<(i64, i64)> {
        st.seen.push(ev.v);
        st.pending += ev.v;
        if st.seen.len().is_multiple_of(3) {
            let out = (ev.timestamp(), st.pending);
            st.pending = 0;
            Some(out)
        } else {
            None
        }
    }

    fn flush(&self, st: &mut Acc) -> Option<(i64, i64)> {
        st.flushed += 1;
        (st.pending != 0).then(|| {
            let p = st.pending;
            st.pending = 0;
            (-1, p)
        })
    }
}

fn tick(account: &'static str, t: i64, v: i64) -> Tick {
    Tick { account, t, v }
}

#[test]
fn engine_routes_each_event_to_its_own_account() {
    let mut e = Engine::new(Summer);
    assert!(e.state("a").is_none(), "no state before the first event");
    let out: Vec<_> = [
        tick("a", 0, 1),
        tick("b", 0, 10),
        tick("a", 1, 2),
        tick("b", 1, 20),
        tick("a", 2, 3),
        tick("b", 2, 30),
    ]
    .into_iter()
    .map(|ev| e.ingest(ev))
    .collect();
    // Interleaving does not mix accounts: each emits on ITS third event.
    assert_eq!(out, [None, None, None, None, Some((2, 6)), Some((2, 60))]);
    assert_eq!(e.state("a").unwrap().seen, [1, 2, 3]);
    assert_eq!(e.state("b").unwrap().seen, [10, 20, 30]);
    assert!(e.state("c").is_none());
}

#[test]
fn engine_flush_hands_pending_state_to_the_domain() {
    let mut e = Engine::new(Summer);
    assert_eq!(
        e.flush("a"),
        None,
        "an unknown account has nothing to flush"
    );
    assert!(
        e.state("a").is_none(),
        "flushing an unknown account creates nothing"
    );

    e.ingest(tick("a", 0, 4));
    e.ingest(tick("a", 1, 5));
    assert_eq!(e.flush("a"), Some((-1, 9)));
    assert_eq!(e.flush("a"), None, "flush drained the pending sum");
    let st = e.state("a").unwrap();
    assert_eq!(st.flushed, 2, "flush reached the domain both times");
    assert_eq!(st.seen, [4, 5], "flush does not drop the account");
}

#[test]
fn engine_forget_drops_one_account_and_the_name_starts_afresh() {
    let mut e = Engine::new(Summer);
    e.ingest(tick("a", 0, 1));
    e.ingest(tick("a", 1, 2));
    e.ingest(tick("b", 0, 7));

    assert!(e.forget("a"), "there was state to forget");
    assert!(!e.forget("a"), "forgetting twice finds nothing");
    assert!(!e.forget("never-seen"));
    assert!(e.state("a").is_none());
    assert_eq!(e.flush("a"), None);

    // The other account is untouched.
    assert_eq!(e.state("b").unwrap().seen, [7]);

    // The reused name does NOT inherit the previous tenant's two events: the third event under
    // the name is the new series' first, so nothing is emitted.
    assert_eq!(e.ingest(tick("a", 5, 100)), None);
    assert_eq!(
        e.state("a").unwrap(),
        &Acc {
            seen: vec![100],
            pending: 100,
            flushed: 0
        }
    );
}

/// One corrupt sample must not blind the detector: it is skipped, and the same drift that fires on
/// a clean series still fires with NaN and infinities sprinkled into it, on the same day.
#[test]
fn page_hinkley_ignores_non_finite_samples() {
    let clean: Vec<i64> = {
        let mut ph = PageHinkley::new();
        (0..120).filter(|&d| ph.update(d as f64 * 1.5, d)).collect()
    };
    let mut ph = PageHinkley::new();
    assert!(!ph.update(f64::NAN, -3));
    assert!(!ph.update(f64::INFINITY, -2));
    assert!(!ph.update(f64::NEG_INFINITY, -1));
    let dirty: Vec<i64> = (0..120).filter(|&d| ph.update(d as f64 * 1.5, d)).collect();
    assert!(!clean.is_empty(), "the reference series must fire");
    assert_eq!(dirty, clean, "non-finite samples leave no trace");
}

#[test]
#[should_panic(expected = "lambda")]
fn page_hinkley_rejects_a_zero_lambda() {
    PageHinkley::with_params(0.5, 0.0);
}

#[test]
#[should_panic(expected = "delta")]
fn page_hinkley_rejects_a_nan_delta() {
    PageHinkley::with_restart(f64::NAN, 1.0, true);
}

/// A negative slack counts a flat series as drift (see `with_params`): refused, like NaN.
#[test]
#[should_panic(expected = "delta")]
fn page_hinkley_rejects_a_negative_delta() {
    PageHinkley::with_params(-0.1, 1.0);
}

/// NaN has no band. It maps to 0 on purpose (no evidence is no signal), not by falling through.
#[test]
fn a_nan_score_is_no_signal() {
    assert_eq!(level_of(f64::NAN), 0);
    assert_eq!(level_of(f64::INFINITY), 3);
    assert_eq!(level_of(-5.0), 0);
}
