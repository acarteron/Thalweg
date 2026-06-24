//! tw-gambling: the gambling domain. The reference implementation of [`tw_core::Domain`].
//!
//! Everything subject-specific lives here: the canonical betting event model, money in
//! minor units, the per-day feature accumulator and the day bucketing, the explainable
//! indicator set (financial-heavy, cf. ANJ), the rule pack, the assessment and graduated
//! prevention messages, and the [`Gambling`] type that wires them onto the core's
//! per-subject pipeline. The core knows none of this; it only routes timestamped events.

pub mod assessment;
pub mod domain;
pub mod eval;
pub mod event;
pub mod features;
pub mod indicators;
pub mod messages;
pub mod money;
pub mod rules;

pub use assessment::{Assessment, Contribution};
pub use domain::{Gambling, GamblingConfig, GamblingState};
pub use event::{AccountId, EventKind, PlayerEvent, ProductId, SECONDS_PER_DAY};
pub use features::DailyFeatures;
pub use indicators::Indicator;
pub use messages::{DISCLAIMER, Message};
pub use money::Money;
