//! Graduated prevention messages for the gambling domain, and the `Message` type itself
//! (a domain artifact: the core has no notion of a user-facing message). Content treated
//! as data (hard-coded here for the demo; in production externalised, versioned and
//! validated by addiction specialists). Principle: one message per level, never an all-clear.

#[derive(Clone, Copy, Debug)]
pub struct Message {
    pub headline: &'static str,
    pub body: &'static str,
    pub help: Option<&'static str>,
}

/// Permanent disclaimer, shown at every level.
pub const DISCLAIMER: &str = "Detects a signal, not a diagnosis. Demonstration content, to be validated by addiction specialists.";

const LEVELS: [Message; 4] = [
    Message {
        headline: "Nothing concerning detected at this stage",
        body: "This says nothing about what comes next. Gambling always carries a risk. Set your deposit and time limits in advance.",
        help: None,
    },
    Message {
        headline: "A few variations to keep an eye on at this stage",
        body: "The trajectory stays within the ordinary. This is a good time to check that your limits match what you intend to spend.",
        help: None,
    },
    Message {
        headline: "Signs of intensification spotted over recent weeks",
        body: "Several indicators are rising. This is a good time to take stock. Your account's moderation tools can be activated right away.",
        help: Some("Confidential, free conversation with Joueurs Info Service."),
    },
    Message {
        headline: "Several indicators converge toward a possible loss of control",
        body: "The combination of signals warrants a pause. Consider deposit limits and self-exclusion, available on your account.",
        help: Some(
            "You are not alone. Confidential, free help: Joueurs Info Service, 09 74 75 13 13.",
        ),
    },
];

/// The message shown once the account has self-excluded, in place of the level messages (which
/// suggest limits and self-exclusion, moot at that point). Not an all-clear: it keeps the help line.
pub const SELF_EXCLUDED: Message = Message {
    headline: "Your self-exclusion is in place",
    body: "Taking this step matters. If the urge to play comes back, support is available at any time.",
    help: Some("You are not alone. Confidential, free help: Joueurs Info Service, 09 74 75 13 13."),
};

/// The message for a (drift) level (clamped to the available levels).
pub fn message_for(level: u8) -> Message {
    LEVELS[(level as usize).min(3)]
}

/// The chronic-EXPOSURE channel's messages. A distinct voice from the drift messages: it speaks
/// to sustained heavy/broad/irregular play (a level statement), not to a worsening trajectory.
/// It still opens a door to moderation tools and help (the ethical guardrail), but frames it as
/// taking stock of an intense playing PATTERN rather than reacting to an acute change.
const EXPOSURE_LEVELS: [Message; 4] = [
    Message {
        headline: "",
        body: "",
        help: None,
    },
    Message {
        headline: "Your play has been fairly intensive lately",
        body: "No worsening trend, but the overall level is high. A good moment to check your limits match what you intend to spend.",
        help: None,
    },
    Message {
        headline: "Sustained, intensive play over recent weeks",
        body: "The level of activity is high and steady rather than rising. Your account's moderation tools (limits, time-outs) can be set right away.",
        help: Some("Confidential, free conversation with Joueurs Info Service."),
    },
    Message {
        headline: "Very intensive, sustained play",
        body: "The overall exposure is high over a prolonged period. Even without a worsening trend, this is a good time to set deposit limits or a time-out, available on your account.",
        help: Some(
            "You are not alone. Confidential, free help: Joueurs Info Service, 09 74 75 13 13.",
        ),
    },
];

/// The exposure-channel message for a level. `None` at level 0: the drift channel's message
/// already carries the permanent never-an-all-clear baseline, so the exposure channel stays
/// silent there rather than emitting an empty banner.
pub fn exposure_message_for(level: u8) -> Option<Message> {
    if level == 0 {
        None
    } else {
        Some(EXPOSURE_LEVELS[(level as usize).min(3)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Never an all-clear: the low levels hedge ("at this stage") rather than deny any signal.
    #[test]
    fn low_level_headlines_are_hedged() {
        for level in 0..=1 {
            let h = message_for(level).headline;
            assert!(h.ends_with("at this stage"), "level {level}: {h}");
            assert!(
                !h.starts_with("No "),
                "level {level} reads as an all-clear: {h}"
            );
        }
    }
}
