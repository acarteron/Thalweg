//! End-to-end behaviour of the gambling domain through the generic engine.

use tw_core::Engine;
use tw_gambling::event::{EventKind, PlayerEvent, SECONDS_PER_DAY};
use tw_gambling::{Gambling, Money};

fn daily(day: i64, stake: f64, loss: f64, bets: u32, deposits: u32, products: u8) -> PlayerEvent {
    PlayerEvent {
        account: "t".to_string(),
        ts: day * SECONDS_PER_DAY,
        product: None,
        kind: EventKind::DailyActivity {
            stake: Money::from_units(stake),
            loss: Money::from_units(loss),
            bets,
            deposits,
            withdrawals: None,
            products,
        },
    }
}

#[test]
fn stable_recreational_player_never_flags() {
    let mut engine = Engine::new(Gambling::new());
    for day in 1..=90 {
        let active = day % 2 == 0;
        let ev = if active {
            daily(day, 10.0, 4.0, 3, 0, 1)
        } else {
            daily(day, 0.0, 0.0, 0, 0, 0)
        };
        engine.ingest(ev);
    }
    engine.flush("t");
    assert!(
        engine.state("t").and_then(|s| s.first_flag_day).is_none(),
        "a stable recreational player must not be flagged"
    );
}

#[test]
fn escalating_player_flags_before_the_end() {
    let mut engine = Engine::new(Gambling::new());
    let n = 80;
    for day in 1..=n {
        let t = day as f64 / n as f64;
        // increasing stakes and losses
        let stake = 10.0 + t * t * 120.0;
        let loss = stake * 0.7;
        let deposits = (t * 3.0) as u32;
        engine.ingest(daily(
            day,
            stake,
            loss,
            5 + (t * 15.0) as u32,
            deposits,
            1 + (t * 3.0) as u8,
        ));
    }
    engine.flush("t");
    let flag = engine.state("t").and_then(|s| s.first_flag_day);
    assert!(
        flag.is_some(),
        "escalation must produce an actionable signal"
    );
    assert!(flag.unwrap() < n, "the signal must arrive before the end");
}

#[test]
fn moderation_tool_use_raises_the_moderator_indicator_and_score() {
    use tw_gambling::Indicator;

    // Two identical light-betting players; one also tightens a limit and self-excludes. The
    // moderator player must show a non-zero Moderator contribution and a higher peak score.
    fn run(with_moderation: bool) -> (f64, f64) {
        let mut engine = Engine::new(Gambling::new());
        let mut peak = 0.0_f64;
        let mut moderator_value = 0.0_f64;
        for day in 1..=40 {
            engine.ingest(daily(day, 12.0, 6.0, 4, 0, 1));
            if with_moderation && (day == 30 || day == 31) {
                engine.ingest(PlayerEvent {
                    account: "t".to_string(),
                    ts: day * SECONDS_PER_DAY + 3600,
                    product: None,
                    kind: EventKind::LimitChange { tightened: true },
                });
            }
        }
        if let Some(a) = engine.flush("t") {
            peak = peak.max(a.score);
            moderator_value = a
                .contributions
                .iter()
                .find(|c| c.indicator == Indicator::Moderator)
                .map(|c| c.value)
                .unwrap_or(0.0);
        }
        (peak, moderator_value)
    }

    let (peak_plain, mod_plain) = run(false);
    let (peak_mod, mod_mod) = run(true);
    assert_eq!(
        mod_plain, 0.0,
        "no moderation events -> Moderator indicator stays 0"
    );
    assert!(
        mod_mod > 0.0,
        "moderation-tool use must light up the Moderator indicator"
    );
    assert!(
        peak_mod > peak_plain,
        "the moderation signal must raise the score ({peak_mod} vs {peak_plain})"
    );
}

#[test]
fn intervention_day_is_recorded_in_aux() {
    let mut engine = Engine::new(Gambling::new());
    engine.ingest(daily(1, 10.0, 4.0, 3, 0, 1));
    engine.ingest(PlayerEvent {
        account: "t".to_string(),
        ts: 5 * SECONDS_PER_DAY,
        product: None,
        kind: EventKind::RgIntervention {
            reason: "alert".to_string(),
        },
    });
    engine.flush("t");
    assert_eq!(engine.state("t").and_then(|s| s.intervention_day), Some(5));
}

fn bet(ts: i64, stake: f64) -> PlayerEvent {
    PlayerEvent {
        account: "t".to_string(),
        ts,
        product: None,
        kind: EventKind::BetPlaced {
            stake: Money::from_units(stake),
        },
    }
}

#[test]
fn a_late_event_is_dropped_and_counted_not_folded_into_the_open_day() {
    let mut engine = Engine::new(Gambling::new());
    engine.ingest(bet(2 * SECONDS_PER_DAY, 60.0));
    // Arrives after day 2 opened, but belongs to day 1.
    engine.ingest(bet(SECONDS_PER_DAY + 3600, 40.0));
    let a = engine.flush("t").expect("day 2 is pending");
    assert_eq!(a.day, 2);
    let st = engine.state("t").unwrap();
    assert_eq!(st.late_events, 1);
    assert_eq!(st.history.len(), 1);
    assert_eq!(
        st.history[0].stake, 60.0,
        "day 1's bet must not land in day 2"
    );
}

#[test]
fn flush_is_idempotent_and_a_closed_day_is_not_reopened() {
    let mut engine = Engine::new(Gambling::new());
    engine.ingest(bet(SECONDS_PER_DAY, 10.0));
    assert!(engine.flush("t").is_some());
    assert!(
        engine.flush("t").is_none(),
        "a second flush re-emits nothing"
    );

    // Same day after the flush: late, not a second day-1 bucket.
    assert!(engine.ingest(bet(SECONDS_PER_DAY + 60, 10.0)).is_none());
    assert!(engine.flush("t").is_none());
    let st = engine.state("t").unwrap();
    assert_eq!(st.history.len(), 1, "day 1 must be assessed once");
    assert_eq!(st.late_events, 1);

    // A later day still opens normally.
    engine.ingest(bet(3 * SECONDS_PER_DAY, 10.0));
    assert_eq!(engine.flush("t").map(|a| a.day), Some(3));
}

#[test]
fn advance_to_closes_the_last_day_of_an_account_that_went_quiet() {
    let mut engine = Engine::new(Gambling::new());
    engine.ingest(bet(4 * SECONDS_PER_DAY, 10.0));
    engine.ingest(bet(4 * SECONDS_PER_DAY + 7200, 10.0));
    assert!(
        engine.advance_to("t", 5 * SECONDS_PER_DAY - 1).is_none(),
        "day 4 is not over yet"
    );
    let a = engine
        .advance_to("t", 5 * SECONDS_PER_DAY)
        .expect("the watermark passed day 4");
    assert_eq!(a.day, 4);
    assert!(engine.flush("t").is_none(), "already closed");
    assert!(engine.advance_to("t", 9 * SECONDS_PER_DAY).is_none());
}

#[test]
fn newcomer_day_one_loss_is_not_actionable() {
    use tw_gambling::{GamblingConfig, Indicator};

    // A brand-new account whose first day is a 10 EUR loss with three deposits and one declined
    // reload. With no baseline, Losses has no norm to be "above": it must stay 0 and must not
    // fire `acute_loss`, under either profile. (Before the gate it read 1.0 and flagged day 1.)
    for cfg in [GamblingConfig::anj(), GamblingConfig::behavioural()] {
        let mut engine = Engine::new(Gambling::from_config(cfg));
        engine.ingest(daily(1, 10.0, 10.0, 3, 3, 1));
        engine.ingest(PlayerEvent {
            account: "t".to_string(),
            ts: SECONDS_PER_DAY + 3600,
            product: None,
            kind: EventKind::DepositDeclined {
                amount: Money::from_units(20.0),
            },
        });
        let a = engine.flush("t").expect("day 1 assessed");
        let losses = a
            .contributions
            .iter()
            .find(|c| c.indicator == Indicator::Losses)
            .map(|c| c.value)
            .unwrap_or(0.0);
        assert_eq!(losses, 0.0, "no baseline -> Losses stays 0");
        assert!(
            a.triggers.iter().all(|t| t.id != "acute_loss"),
            "acute_loss must not fire on a newcomer"
        );
        assert!(
            a.level < 2,
            "day one must not be actionable, score {}",
            a.score
        );
        assert!(
            engine.state("t").and_then(|s| s.first_flag_day).is_none(),
            "a newcomer must not be flagged on day one"
        );
    }
}

#[test]
fn newcomer_loss_ramp_is_not_read_as_drift() {
    use tw_gambling::Indicator;

    // Three days of 0 -> 10 -> 20 EUR losses: two differences, not a trend. Drift must stay 0
    // until a baseline has formed (it read a saturated 1.0 here before the gate).
    let mut engine = Engine::new(Gambling::new());
    engine.ingest(daily(1, 5.0, 0.0, 2, 0, 1));
    engine.ingest(daily(2, 15.0, 10.0, 3, 0, 1));
    engine.ingest(daily(3, 25.0, 20.0, 3, 0, 1));
    let a = engine.flush("t").expect("day 3 assessed");
    let drift = a
        .contributions
        .iter()
        .find(|c| c.indicator == Indicator::Drift)
        .map(|c| c.value)
        .unwrap_or(0.0);
    assert_eq!(drift, 0.0, "no baseline -> Drift stays 0");
}

#[test]
fn established_player_loss_spike_still_fires_acute_loss() {
    use tw_gambling::GamblingConfig;

    // Three weeks of steady small losses form the baseline; then a sharp loss spike. The gate
    // only waits for a norm to exist, so a spike above that norm must still fire.
    for cfg in [GamblingConfig::anj(), GamblingConfig::behavioural()] {
        let mut engine = Engine::new(Gambling::from_config(cfg));
        for day in 1..=21 {
            engine.ingest(daily(day, 10.0, 5.0, 3, 0, 1));
        }
        engine.ingest(daily(22, 60.0, 60.0, 3, 3, 1));
        let a = engine.flush("t").expect("spike day assessed");
        assert!(
            a.triggers.iter().any(|t| t.id == "acute_loss"),
            "a loss spike above an established norm must fire acute_loss, got {:?}",
            a.triggers
        );
    }
}

#[test]
fn a_second_intervention_keeps_the_first_label_day() {
    // Interventions on day 5 and day 50: the label is day 5, not 50 (last-wins would inflate
    // the lead of any flag by 45 days).
    let mut engine = Engine::new(Gambling::new());
    engine.ingest(daily(1, 10.0, 4.0, 3, 0, 1));
    for day in [5, 50] {
        engine.ingest(PlayerEvent {
            account: "t".to_string(),
            ts: day * SECONDS_PER_DAY,
            product: None,
            kind: EventKind::RgIntervention {
                reason: "alert".to_string(),
            },
        });
    }
    engine.flush("t");
    assert_eq!(engine.state("t").and_then(|s| s.intervention_day), Some(5));
}

#[test]
fn a_late_intervention_label_is_recorded_not_dropped() {
    // Activity up to day 10, then the ground truth arrives stamped day 5: a label joined from
    // another system after the fact. It is not activity, so there is nothing to misattribute:
    // the label is kept (earliest wins) and it does not count as a late event. Any other late
    // kind is still dropped and counted.
    let mut engine = Engine::new(Gambling::new());
    for day in 1..=10 {
        engine.ingest(daily(day, 10.0, 4.0, 3, 0, 1));
    }
    engine.ingest(PlayerEvent {
        account: "t".to_string(),
        ts: 5 * SECONDS_PER_DAY,
        product: None,
        kind: EventKind::RgIntervention {
            reason: "alert".to_string(),
        },
    });
    engine.ingest(daily(5, 10.0, 4.0, 3, 0, 1));
    engine.flush("t");
    let st = engine.state("t").unwrap();
    assert_eq!(st.intervention_day, Some(5));
    assert_eq!(st.late_events, 1, "only the late activity is counted");
}

#[test]
fn a_first_flag_on_an_empty_day_is_a_day_the_output_shows() {
    // Forty calm days, one acute day (a loss of 300 on a baseline of 5), then nothing for three
    // days. The smoothing lags the spike, so day 41 closes under the actionable band while the
    // windowed indicators keep the empty day 42 high enough to cross it: `first_flag_day` is 42,
    // a day without any event. It must be a day the output shows: day 41 comes back with the
    // empty days 42 and 43 as its `gap_days`, each scored, and day 42 is actionable there.
    let mut engine = Engine::new(Gambling::new());
    let mut days = Vec::new();
    for day in 1..=40 {
        days.extend(engine.ingest(daily(day, 10.0, 5.0, 2, 0, 1)));
    }
    days.extend(engine.ingest(daily(41, 450.0, 300.0, 20, 0, 3)));
    let closing = engine
        .ingest(daily(44, 10.0, 5.0, 2, 0, 1))
        .expect("day 41 closes on day 44");
    assert_eq!(closing.day, 41);
    let gap: Vec<i64> = closing.gap_days.iter().map(|a| a.day).collect();
    assert_eq!(
        gap,
        vec![42, 43],
        "the empty days follow the day they close after"
    );
    days.extend(closing.into_days());
    days.extend(engine.flush("t"));

    let st = engine.state("t").unwrap();
    assert_eq!(st.first_flag_day, Some(42));
    let flagged = days
        .iter()
        .find(|a| a.day == 42)
        .expect("day 42 is in the output");
    assert!(
        flagged.level >= 2,
        "and it is the actionable day: {}",
        flagged.score
    );
    let all: Vec<i64> = days.iter().map(|a| a.day).collect();
    assert_eq!(
        all,
        (1..=44).collect::<Vec<_>>(),
        "one assessment per calendar day"
    );
}

#[test]
fn empty_days_after_a_watermark_close_come_back_with_the_next_event() {
    // Closed by a watermark on day 3, then nothing until day 6: no day with activity closes on
    // the day-6 event, so the first empty day carries the others.
    let mut engine = Engine::new(Gambling::new());
    for day in 1..=3 {
        engine.ingest(daily(day, 10.0, 5.0, 2, 0, 1));
    }
    let closed = engine
        .advance_to("t", 4 * SECONDS_PER_DAY)
        .expect("day 3 closes");
    assert_eq!(closed.day, 3);
    let gap = engine
        .ingest(daily(6, 10.0, 5.0, 2, 0, 1))
        .expect("the empty days 4 and 5 come back");
    let days: Vec<i64> = gap.days().map(|a| a.day).collect();
    assert_eq!(days, vec![4, 5]);
}
