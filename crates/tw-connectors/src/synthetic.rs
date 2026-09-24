//! Deterministic synthetic source: three player trajectories (stable recreational,
//! progressive escalation, chasing after a loss). Used for dev, demo and tests, with no
//! real data. Emits canonical `DailyActivity` events.

use tw_gambling::event::{EventKind, PlayerEvent, SECONDS_PER_DAY};
use tw_gambling::money::Money;

#[derive(Clone, Copy, Debug)]
pub enum Profile {
    StableRecreational,
    ProgressiveEscalation,
    ChasingAfterLoss,
}

impl Profile {
    pub fn label(self) -> &'static str {
        match self {
            Profile::StableRecreational => "stable recreational",
            Profile::ProgressiveEscalation => "progressive escalation",
            Profile::ChasingAfterLoss => "chasing after loss",
        }
    }
}

/// Deterministic PRNG (mulberry32), for reproducible trajectories.
struct Rng(u32);
impl Rng {
    fn new(seed: u32) -> Self {
        Rng(seed)
    }
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6D2B_79F5);
        let mut t = self.0;
        t = (t ^ (t >> 15)).wrapping_mul(1 | t);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t));
        ((t ^ (t >> 14)) as f64) / 4_294_967_296.0
    }
}

fn day_event(
    account: &str,
    day: i64,
    stake: f64,
    loss: f64,
    bets: u32,
    deposits: u32,
    products: u8,
) -> PlayerEvent {
    PlayerEvent {
        account: account.to_string(),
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

/// Produces the sequence of canonical events for a profile, account "demo".
pub fn generate(profile: Profile) -> Vec<PlayerEvent> {
    let acc = "demo";
    let mut out = Vec::new();
    match profile {
        Profile::StableRecreational => {
            let mut r = Rng::new(11);
            for i in 0..90 {
                let day = i + 1;
                if r.next() < 0.45 {
                    let stake = 6.0 + r.next() * 9.0;
                    let bets = 2 + (r.next() * 4.0) as u32;
                    let loss = (stake * (r.next() * 1.2 - 0.15)).max(0.0);
                    let dep = if r.next() < 0.13 { 1 } else { 0 };
                    let prod = 1 + if r.next() < 0.18 { 1 } else { 0 };
                    out.push(day_event(acc, day, stake, loss, bets, dep, prod));
                } else {
                    out.push(day_event(acc, day, 0.0, 0.0, 0, 0, 0));
                }
            }
        }
        Profile::ProgressiveEscalation => {
            let mut r = Rng::new(23);
            let inc = 82;
            for i in 0..inc {
                let day = i + 1;
                let t = i as f64 / (inc as f64 - 1.0);
                let ramp = t * t;
                if r.next() < 0.40 + t * 0.5 {
                    let stake = (6.0 + ramp * 70.0) * (0.7 + r.next() * 0.6);
                    let bets = 3 + (ramp * 14.0 + r.next() * 4.0) as u32;
                    let loss = (stake * (0.45 + r.next() * 0.5 + t * 0.25)).max(0.0);
                    let dep = if r.next() < 0.08 + t * 0.55 {
                        1 + (r.next() * t * 3.0) as u32
                    } else {
                        0
                    };
                    let prod = (1.0 + (t * 3.0 + r.next() * 1.5)).min(4.0) as u8;
                    out.push(day_event(acc, day, stake, loss, bets, dep, prod));
                } else {
                    out.push(day_event(acc, day, 0.0, 0.0, 0, 0, 0));
                }
            }
            // incident day: RG intervention + self-exclusion
            out.push(PlayerEvent {
                account: acc.to_string(),
                ts: (inc + 1) * SECONDS_PER_DAY,
                product: None,
                kind: EventKind::RgIntervention {
                    reason: "self-exclusion".to_string(),
                },
            });
            out.push(PlayerEvent {
                account: acc.to_string(),
                ts: (inc + 1) * SECONDS_PER_DAY,
                product: None,
                kind: EventKind::SelfExclusion,
            });
        }
        Profile::ChasingAfterLoss => {
            let mut r = Rng::new(37);
            let inc = 62;
            for i in 0..inc {
                let day = i + 1;
                if i < 50 {
                    if r.next() < 0.5 {
                        let stake = 8.0 + r.next() * 10.0;
                        let bets = 2 + (r.next() * 4.0) as u32;
                        let loss = (stake * (r.next() * 1.1 - 0.1)).max(0.0);
                        let dep = if r.next() < 0.12 { 1 } else { 0 };
                        let prod = 1 + if r.next() < 0.15 { 1 } else { 0 };
                        out.push(day_event(acc, day, stake, loss, bets, dep, prod));
                    } else {
                        out.push(day_event(acc, day, 0.0, 0.0, 0, 0, 0));
                    }
                } else if i == 50 {
                    out.push(day_event(acc, day, 185.0, 172.0, 21, 3, 2));
                } else {
                    let k = (61 - i) as f64 / 11.0;
                    let stake = 70.0 + k * 90.0 + r.next() * 30.0;
                    let bets = 12 + (k * 12.0 + r.next() * 4.0) as u32;
                    let loss = (stake * (0.7 + r.next() * 0.4)).max(0.0);
                    let dep = 2 + (k * 1.5 + r.next() * 1.2) as u32;
                    let prod = 2 + if r.next() < 0.5 { 1 } else { 0 };
                    out.push(day_event(acc, day, stake, loss, bets, dep, prod));
                }
            }
            out.push(PlayerEvent {
                account: acc.to_string(),
                ts: (inc + 1) * SECONDS_PER_DAY,
                product: None,
                kind: EventKind::RgIntervention {
                    reason: "responsible-gambling alert".to_string(),
                },
            });
        }
    }
    out
}
