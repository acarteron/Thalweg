//! tw-core: generic, domain-agnostic detection substrate. Pure, deterministic, no I/O.
//!
//! The core owns only what is universal to a per-subject, timestamped event stream:
//! routing events to per-account state ([`Engine`]), the plugin contract ([`Domain`],
//! [`Event`]), and a small toolkit of reusable detection primitives ([`PageHinkley`]
//! drift, [`Ema`] smoothing, [`RulePack`] thresholding, score-to-level banding).
//!
//! It does not know about days, indicators, or accumulators: those are a domain's
//! concern. Nor does it know a language: the `.domain` and `.rules` languages live in the
//! `tw-lang` crate, which a domain uses when it wants declared rules. A domain decides how to fold a timestamped stream into whatever state it
//! wants and when to emit an assessment. See the `tw-gambling` crate for the reference
//! implementation.

pub mod config;
pub mod domain;
pub mod drift;
pub mod ema;
pub mod engine;
pub mod fusion;
pub mod rules;
pub mod source;
pub mod stats;
pub mod window_sum;

pub use config::{ACTIONABLE_SCORE, STRONG_SCORE, WATCH_SCORE, level_label, level_of, level_with};
pub use domain::{Domain, Event};
pub use drift::PageHinkley;
pub use ema::{Ema, half_life_alpha};
pub use engine::Engine;
pub use fusion::{Fused, Part, fuse, fuse_parts};
pub use rules::{Rule, RulePack, RuleTrigger};
pub use source::EventSource;
pub use window_sum::WindowSum;
