//! tw-connectors: SYNTHETIC source adapters to a domain's canonical event model.
//! `EventSource` (defined in `tw_core`) is generic over the event type it produces, so a
//! source can feed any domain. This crate ships only the data-free synthetic sources that
//! demonstrate the mechanism; real-data readers live in the private `tw-connectors-real`.

use tw_gambling::event::PlayerEvent;

pub mod synthetic;

// The source contract lives in the core (the substrate boundary). Re-exported here so
// existing `tw_connectors::EventSource` paths keep working.
pub use tw_core::EventSource;

pub struct SyntheticSource(pub synthetic::Profile);
impl EventSource for SyntheticSource {
    type Event = PlayerEvent;
    fn into_events(self) -> Vec<PlayerEvent> {
        synthetic::generate(self.0)
    }
}
