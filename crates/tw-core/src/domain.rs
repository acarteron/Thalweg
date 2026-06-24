//! The domain plugin contract. The core multiplexes timestamped events per subject and
//! hands each one to the domain, which owns all meaning: what state to keep, how to fold
//! the stream into it, and when to emit an assessment. The core imposes no notion of day,
//! indicator, or accumulator.

/// A timestamped event. The core needs only which subject it belongs to and when it
/// happened; everything else is the domain's.
pub trait Event {
    /// Subject/account key the event is routed to.
    fn account(&self) -> &str;
    /// Event time, in epoch seconds (UTC). Any bucketing (per day, per week, ...) is the
    /// domain's concern, derived from this.
    fn timestamp(&self) -> i64;
}

/// A detection domain. Implement this to plug a subject area into the core pipeline. The
/// core keeps one `State` per account and feeds it the account's timestamped events.
pub trait Domain {
    type Event: Event;
    /// Everything the domain remembers per account (history, accumulators, smoothing,
    /// auxiliary flags). The core stores it but never inspects it.
    type State: Default;
    /// What an emitted detection looks like. Opaque to the core.
    type Assessment;

    /// Process one event for an account. Returns an assessment if this event completes a
    /// detection (e.g. closing a bucket); otherwise `None`.
    fn ingest(&self, state: &mut Self::State, ev: &Self::Event) -> Option<Self::Assessment>;
    /// End of stream for an account: flush any pending state into a final assessment.
    fn flush(&self, state: &mut Self::State) -> Option<Self::Assessment>;
}
