//! The WASM surfaces: the real core compiled to the browser. No scoring logic lives here: this
//! crate only marshals values in and the core's verdicts out.
//!
//! Two surfaces, for two kinds of page:
//!
//! - [`run_trajectory`]: the gambling core, whole. The dashboard's live risk scope replays the
//!   SAME `tw_core::Engine<Gambling>` used by the backtest and (in production) the operator
//!   service: the demo-equals-prod proof. One function on purpose (the README's "Web dashboard"
//!   section says what the page does with it); the gambling domain is not exposed beyond it.
//! - [`director::Director`]: a DECLARED domain (`.domain` + `.rules`) driven tick by tick, the
//!   browser twin of `tw-ffi`, for a host that plays what a native host plays (see `director`).

pub mod director;

use serde::{Deserialize, Serialize};
use tw_core::Engine;
use tw_gambling::{EventKind, Gambling, Money, PlayerEvent, SECONDS_PER_DAY};
use wasm_bindgen::prelude::*;

/// One input day: a pre-aggregated `DailyActivity` (the player-export / public-dataset shape).
#[derive(Deserialize)]
struct InEvent {
    day: i64,
    stake: f64,
    loss: f64,
    bets: u32,
    deposits: u32,
    /// Absent (or null) when the source does not record withdrawals.
    #[serde(default)]
    withdrawals: Option<u32>,
    products: u8,
}

#[derive(Serialize)]
struct OutContribution {
    indicator: String,
    value: f64,
    weight: f64,
    /// The human-readable reason the core attaches once the indicator is materially elevated
    /// (`None` below that floor). Surfaced so the explanation is the core's, not the front end's.
    reason: Option<String>,
    /// True for the financial-movement indicators (the core's own classification).
    financial: bool,
}

#[derive(Serialize)]
struct OutMessage {
    headline: String,
    help: Option<String>,
}

#[derive(Serialize)]
struct OutAssessment {
    day: i64,
    /// The DRIFT channel: the trajectory-led fused score and its band.
    score: f64,
    level: u8,
    /// The EXPOSURE channel: the core's separate absolute-level read (sustained heavy / broad /
    /// irregular play) and its band. The core computes it on every closed day; the dashboard's
    /// whole thesis is the drift-vs-exposure split, so it must reach the display, not be dropped
    /// in this marshalling layer.
    exposure: f64,
    exposure_level: u8,
    /// Whether the exposure band has held long enough to count as the SUSTAINED exposure alert,
    /// and the combined alert band that follows from it (`Assessment::alert_level`): the only
    /// correct "did anything fire" read. `level` and `exposure_level` alone would let the page
    /// raise an alert on a single heavy day, which the core deliberately does not.
    exposure_sustained: bool,
    alert_level: u8,
    contributions: Vec<OutContribution>,
    drift_day: Option<i64>,
    message: OutMessage,
    /// The exposure channel's own message (`None` at exposure level 0, per the core).
    exposure_message: Option<OutMessage>,
}

/// Pseudonymous account id for the single demo trajectory. The engine is per-account; the
/// dashboard scopes one player at a time.
const ACCOUNT: &str = "scope";

/// Run one trajectory through the real gambling engine and return one assessment per closed day.
///
/// Input: a JSON array of `InEvent`, one entry per day, days strictly increasing. Output: a JSON
/// array of `OutAssessment` in day order, one per calendar day from the first to the last: a day
/// missing from the input comes back scored as a zero-activity day. Throws (returns `Err`) on a JSON parse error, on a day
/// that is not after the previous one, and on a day too large to express in epoch seconds.
#[wasm_bindgen]
pub fn run_trajectory(events_json: &str) -> Result<String, JsValue> {
    trajectory(events_json).map_err(|e| JsValue::from_str(&e))
}

/// [`run_trajectory`] without the JS error type, so it can be exercised natively.
fn trajectory(events_json: &str) -> Result<String, String> {
    let evs: Vec<InEvent> =
        serde_json::from_str(events_json).map_err(|e| format!("bad input: {e}"))?;

    let mut engine = Engine::new(Gambling::new());
    let mut assessments = Vec::new();
    let mut prev_day: Option<i64> = None;

    for ev in &evs {
        // Each entry IS one day's aggregate, so a repeated or earlier day cannot be folded into
        // anything meaningful: the engine would drop it and the output would silently have fewer
        // days than the input. Refuse it instead.
        if let Some(p) = prev_day
            && ev.day <= p
        {
            return Err(format!(
                "bad input: day {} does not follow day {p} (days must be strictly increasing)",
                ev.day
            ));
        }
        prev_day = Some(ev.day);
        let ts = ev
            .day
            .checked_mul(SECONDS_PER_DAY)
            .ok_or_else(|| format!("bad input: day {} is out of range", ev.day))?;

        // Each InEvent is a closed day, fed as a `DailyActivity` event. ingest emits an
        // assessment when the day advances (it closes the PRIOR day); the final open day is
        // closed by flush below, so we capture every day exactly once.
        let player_event = PlayerEvent {
            account: ACCOUNT.to_string(),
            ts,
            product: None,
            kind: EventKind::DailyActivity {
                stake: Money::from_units(ev.stake),
                loss: Money::from_units(ev.loss),
                bets: ev.bets,
                deposits: ev.deposits,
                withdrawals: ev.withdrawals,
                products: ev.products,
            },
        };
        // A gap in the input days comes back as the closed day's `gap_days`: flattened, so the
        // output keeps one assessment per calendar day.
        if let Some(a) = engine.ingest(player_event) {
            assessments.extend(a.into_days());
        }
    }
    if let Some(a) = engine.flush(ACCOUNT) {
        assessments.push(a);
    }

    let out: Vec<OutAssessment> = assessments
        .into_iter()
        .map(|a| OutAssessment {
            day: a.day,
            score: a.score,
            level: a.level,
            exposure: a.exposure,
            exposure_level: a.exposure_level,
            exposure_sustained: a.exposure_sustained,
            alert_level: a.alert_level(),
            // Sorted by their contribution to the score, strongest first, for the display.
            contributions: a
                .top_contributions()
                .into_iter()
                .map(|c| OutContribution {
                    indicator: c.indicator.label().to_string(),
                    value: c.value,
                    weight: c.weight,
                    reason: c.reason.map(|r| r.to_string()),
                    financial: c.financial,
                })
                .collect(),
            drift_day: a.drift_day,
            message: OutMessage {
                headline: a.message.headline.to_string(),
                help: a.message.help.map(|h| h.to_string()),
            },
            exposure_message: a.exposure_message.map(|m| OutMessage {
                headline: m.headline.to_string(),
                help: m.help.map(|h| h.to_string()),
            }),
        })
        .collect();

    serde_json::to_string(&out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::trajectory;

    fn days(ds: &[i64]) -> String {
        let items: Vec<String> = ds
            .iter()
            .map(|d| {
                format!(r#"{{"day":{d},"stake":10,"loss":4,"bets":3,"deposits":0,"products":1}}"#)
            })
            .collect();
        format!("[{}]", items.join(","))
    }

    /// Every calendar day comes back, the days missing from the input included: they are scored
    /// as zero-activity days, as the domain closes them, and the page can draw them.
    #[test]
    fn increasing_days_give_one_assessment_per_calendar_day() {
        let out = trajectory(&days(&[1, 2, 5])).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let got: Vec<i64> = v
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["day"].as_i64().unwrap())
            .collect();
        assert_eq!(got, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_day_not_after_the_previous_is_refused() {
        let back = trajectory(&days(&[2, 1])).unwrap_err();
        assert!(back.contains("day 1 does not follow day 2"), "{back}");
        let repeated = trajectory(&days(&[3, 3])).unwrap_err();
        assert!(
            repeated.contains("day 3 does not follow day 3"),
            "{repeated}"
        );
    }

    #[test]
    fn a_day_beyond_epoch_seconds_is_refused_not_overflowed() {
        let err = trajectory(&days(&[i64::MAX / 1000])).unwrap_err();
        assert!(err.contains("out of range"), "{err}");
        let err = trajectory(&days(&[i64::MIN / 1000])).unwrap_err();
        assert!(err.contains("out of range"), "{err}");
    }
}
