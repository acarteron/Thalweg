//! Deterministic demo trajectories, the fraud counterpart of the gambling synthetic
//! connector. No randomness (so the backtest is reproducible): a steady legitimate card,
//! and a compromised card that goes through card-testing then an account-takeover burst
//! and carries a ground-truth `FraudLabel`. A real connector (ULB / PaySim CSV) would live
//! in tw-connectors and replace this; it is kept in-crate so the workspace stays runnable.

use crate::event::{Amount, Transaction, TxKind};

const BASE_TS: i64 = 1_700_000_000;
const SIX_HOURS: i64 = 6 * 3600;

#[derive(Clone, Copy, Debug)]
pub enum Profile {
    Legit,
    Fraud,
}

fn purchase(
    card: &str,
    ts: i64,
    units: f64,
    merchant: u16,
    country: u16,
    device: u32,
) -> Transaction {
    Transaction {
        card: card.to_string(),
        ts,
        kind: TxKind::Purchase {
            amount: Amount((units * 100.0).round() as i64),
            merchant,
            country,
            device,
        },
    }
}

/// A steady stream of everyday purchases: regular cadence, home country, one device, a
/// couple of familiar merchant types, amounts in a normal band.
fn steady_run(card: &str, start: i64, n: usize) -> Vec<Transaction> {
    let amounts = [30.0, 45.0, 38.0, 52.0, 41.0];
    let merchants = [5u16, 5, 12, 5, 12];
    (0..n)
        .map(|i| {
            purchase(
                card,
                start + i as i64 * SIX_HOURS,
                amounts[i % amounts.len()],
                merchants[i % merchants.len()],
                250,
                1001,
            )
        })
        .collect()
}

pub fn generate(profile: Profile) -> Vec<Transaction> {
    match profile {
        Profile::Legit => steady_run("card_legit", BASE_TS, 40),
        Profile::Fraud => {
            let card = "card_fraud";
            let mut evs = steady_run(card, BASE_TS, 18);
            let mut t = BASE_TS + 18 * SIX_HOURS + 3600;

            // Card testing: a burst of tiny authorizations on a new device/merchant.
            for _ in 0..4 {
                evs.push(purchase(card, t, 1.50, 99, 250, 2002));
                t += 120;
            }

            // Account takeover: large foreign purchases in quick succession.
            for &units in &[400.0, 650.0, 900.0, 1200.0, 800.0] {
                t += 120;
                evs.push(purchase(card, t, units, 77, 840, 2002));
            }

            // Ground-truth label, recorded once the fraud is confirmed.
            evs.push(Transaction {
                card: card.to_string(),
                ts: t + 60,
                kind: TxKind::FraudLabel,
            });
            evs
        }
    }
}
