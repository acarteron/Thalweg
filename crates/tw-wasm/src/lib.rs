//! The single WASM surface: the real gambling core compiled to the browser. This is the only
//! place the engine runs client-side, and it is the demo-equals-prod proof - the dashboard's
//! live risk scope drives `run_trajectory`, which replays the SAME `tw_core::Engine<Gambling>`
//! used by the backtest and (in production) the operator service. No scoring logic lives here:
//! this crate only marshals JSON in and the domain `Assessment` out.
//!
//! The WASM boundary is deliberately one function (see docs/HANDOFF-wasm-dashboard.md). Resist
//! exposing the engine itself to JS.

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
/// Input: a time-ordered JSON array of `InEvent` (one entry per day). Output: a JSON array of
/// `OutAssessment` in day order. Throws (returns `Err`) on a JSON parse error.
#[wasm_bindgen]
pub fn run_trajectory(events_json: &str) -> Result<String, JsValue> {
    let evs: Vec<InEvent> = serde_json::from_str(events_json)
        .map_err(|e| JsValue::from_str(&format!("bad input: {e}")))?;

    let mut engine = Engine::new(Gambling::new());
    let mut assessments = Vec::new();

    for ev in &evs {
        // Each InEvent is a closed day, fed as a `DailyActivity` event. ingest emits an
        // assessment when the day advances (it closes the PRIOR day); the final open day is
        // closed by flush below, so we capture every day exactly once.
        let player_event = PlayerEvent {
            account: ACCOUNT.to_string(),
            ts: ev.day * SECONDS_PER_DAY,
            product: None,
            kind: EventKind::DailyActivity {
                stake: Money::from_units(ev.stake),
                loss: Money::from_units(ev.loss),
                bets: ev.bets,
                deposits: ev.deposits,
                products: ev.products,
            },
        };
        if let Some(a) = engine.ingest(player_event) {
            assessments.push(a);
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

    serde_json::to_string(&out).map_err(|e| JsValue::from_str(&e.to_string()))
}
