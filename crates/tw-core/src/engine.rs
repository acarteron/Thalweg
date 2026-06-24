//! Orchestration engine, generic over the domain. It is a per-subject event multiplexer:
//! it routes each timestamped event to that account's state and lets the domain decide
//! what to do. Pure and deterministic for a given state, so the backtest is this engine
//! in replay mode: demo, quantified proof and production run the same logic.

use crate::domain::{Domain, Event};
use std::collections::HashMap;

pub struct Engine<D: Domain> {
    domain: D,
    accounts: HashMap<String, D::State>,
}

impl<D: Domain> Engine<D> {
    pub fn new(domain: D) -> Self {
        Engine {
            domain,
            accounts: HashMap::new(),
        }
    }

    /// Routes an event to its account's state and lets the domain process it.
    pub fn ingest(&mut self, ev: D::Event) -> Option<D::Assessment> {
        let account = ev.account().to_string();
        let state = self.accounts.entry(account).or_default();
        self.domain.ingest(state, &ev)
    }

    /// End of stream for an account: flush any pending state.
    pub fn flush(&mut self, account: &str) -> Option<D::Assessment> {
        let state = self.accounts.get_mut(account)?;
        self.domain.flush(state)
    }

    /// Read-only access to an account's domain state (the core does not interpret it;
    /// callers reach in for domain-defined fields such as a first-flag or intervention day).
    pub fn state(&self, account: &str) -> Option<&D::State> {
        self.accounts.get(account)
    }
}
