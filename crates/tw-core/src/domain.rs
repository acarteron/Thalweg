//! The domain plugin contract. The core multiplexes timestamped events per subject and
//! hands each one to the domain, which owns all meaning: what state to keep, how to fold
//! the stream into it, and when to emit an assessment. The core imposes no notion of day,
//! indicator, or accumulator.
//!
//! # Ordering
//!
//! Events are expected with timestamps NON-DECREASING PER ACCOUNT (accounts may interleave
//! freely). The core does not reorder, buffer or check: it routes each event as it comes. What a
//! domain does with an event older than one it has already folded is the domain's documented
//! choice; the domains shipped here drop it and count it in their state, because folding it into
//! whatever bucket or window is open would silently misattribute it.

/// A timestamped event. The core needs only which subject it belongs to and when it
/// happened; everything else is the domain's.
pub trait Event {
    /// Subject/account key the event is routed to.
    fn account(&self) -> &str;
    /// Event time, in epoch seconds (UTC). Any bucketing (per day, per week, ...) is the
    /// domain's concern, derived from this. Non-decreasing per account (see the module docs).
    fn timestamp(&self) -> i64;
}

/// A detection domain. Implement this to plug a subject area into the core pipeline. The
/// core keeps one `State` per account and feeds it the account's timestamped events, in the
/// order described in the module docs.
pub trait Domain {
    type Event: Event;
    /// Everything the domain remembers per account (history, accumulators, smoothing,
    /// auxiliary flags). The core stores it but never inspects it.
    type State;
    /// What an emitted detection looks like. Opaque to the core.
    type Assessment;

    /// A fresh state for an account the engine has not seen yet. A method on the domain rather
    /// than a `Default` bound on the state, so the state can be sized from the domain's own
    /// configuration up front instead of lazily on its first event.
    fn new_state(&self) -> Self::State;
    /// Process one event for an account. Returns an assessment if this event completes a
    /// detection (e.g. closing a bucket); otherwise `None`.
    fn ingest(&self, state: &mut Self::State, ev: &Self::Event) -> Option<Self::Assessment>;
    /// End of stream for an account: flush any pending state into a final assessment.
    /// Idempotent: a second flush with nothing ingested in between returns `None`.
    fn flush(&self, state: &mut Self::State) -> Option<Self::Assessment>;
    /// Watermark: the caller asserts that no event older than `ts` will arrive for this account,
    /// so the domain may close whatever that makes complete (e.g. a day that ended before `ts`)
    /// without waiting for a later event. The default does nothing, which is right for a domain
    /// that emits on every event.
    fn advance_to(&self, _state: &mut Self::State, _ts: i64) -> Option<Self::Assessment> {
        None
    }
}
