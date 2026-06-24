//! The source contract: turn some external source into a domain's canonical event stream.
//!
//! This is the substrate boundary between a connector and the engine. It lives in the core
//! because it is universal (every domain is fed by some source), but the core ships NO
//! concrete implementations: synthetic sources live in the public `tw-connectors`, real
//! data sources live in private connector crates. Both implement this one trait.

/// A source of canonical events for some domain. Generic over the event type it produces,
/// so a single source kind can feed any domain (a gambling source yields gambling events, a
/// fraud source yields transactions).
pub trait EventSource {
    /// The canonical event type this source produces (a domain's [`crate::Event`]).
    type Event;
    fn into_events(self) -> Vec<Self::Event>;
}
