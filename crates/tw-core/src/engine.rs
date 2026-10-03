//! Orchestration engine, generic over the domain. It is a per-subject event multiplexer:
//! it routes each timestamped event to that account's state and lets the domain decide
//! what to do. Pure and deterministic for a given state, so the backtest is this engine
//! in replay mode: demo, quantified proof and production run the same logic.
//!
//! Events must arrive with timestamps non-decreasing per account (see [`crate::domain`]); the
//! engine routes them as they come and leaves late events to the domain.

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

    /// Routes an event to its account's state and lets the domain process it. An unseen account
    /// starts from [`Domain::new_state`]. Timestamps must be non-decreasing per account.
    pub fn ingest(&mut self, ev: D::Event) -> Option<D::Assessment> {
        // Look up first: only a NEW account pays for the owned key.
        if !self.accounts.contains_key(ev.account()) {
            self.accounts
                .insert(ev.account().to_string(), self.domain.new_state());
        }
        let state = self.accounts.get_mut(ev.account())?;
        self.domain.ingest(state, &ev)
    }

    /// End of stream for an account: flush any pending state.
    pub fn flush(&mut self, account: &str) -> Option<D::Assessment> {
        let state = self.accounts.get_mut(account)?;
        self.domain.flush(state)
    }

    /// End of stream for every account: flushes each in [`Self::accounts`] order (sorted) and
    /// returns what was pending, so the output order does not depend on the map's.
    pub fn flush_all(&mut self) -> Vec<D::Assessment> {
        let mut ids: Vec<String> = self.accounts.keys().cloned().collect();
        ids.sort_unstable();
        ids.iter().filter_map(|id| self.flush(id)).collect()
    }

    /// Watermark for one account: the caller asserts no event older than `ts` will arrive for it,
    /// so the domain may close what that completes (see [`Domain::advance_to`]). This is how a
    /// streaming caller gets the last bucket of an account that went quiet assessed without
    /// waiting for a next event that may never come. `None` for an unknown account.
    pub fn advance_to(&mut self, account: &str, ts: i64) -> Option<D::Assessment> {
        let state = self.accounts.get_mut(account)?;
        self.domain.advance_to(state, ts)
    }

    /// Every account the engine holds state for, sorted, so the order is deterministic (the
    /// backing map's is not).
    pub fn accounts(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.accounts.keys().map(String::as_str).collect();
        ids.sort_unstable();
        ids
    }

    /// Read-only access to an account's domain state (the core does not interpret it;
    /// callers reach in for domain-defined fields such as a first-flag or intervention day).
    pub fn state(&self, account: &str) -> Option<&D::State> {
        self.accounts.get(account)
    }

    /// The domain the engine runs. A host keeps needing it after `new` took it: to build the
    /// events it pushes (a declared domain's slot table says where each value goes) or to read the
    /// pack's timebase. Without this a host cloned what it needed out of the domain before handing
    /// it over (reported by tw-scaphe, 2026-10-03).
    pub fn domain(&self) -> &D {
        &self.domain
    }

    /// Drops everything the engine remembers about `account`; returns whether there was anything.
    /// The next event under that name starts a fresh series.
    ///
    /// The counterpart to [`Self::state`], and it is not merely housekeeping. An account NAME is
    /// the caller's, and a caller that reuses names from a pool (a slot, a squad id, a session
    /// number) otherwise hands the next tenant the previous one's smoothing state, drift
    /// accumulator and history window - so the same situation scores differently depending on who
    /// held the name before. Without this the only cure is to rebuild the engine, which would also
    /// throw away every OTHER account. It is also what bounds `accounts` for a caller whose names
    /// are unbounded.
    pub fn forget(&mut self, account: &str) -> bool {
        self.accounts.remove(account).is_some()
    }
}
