//! Graduated action messages by level. The fraud domain does not serve a vulnerable
//! population, so (unlike gambling) a level-0 all-clear is acceptable. The output is
//! operational: it drives a step-up-auth / review decision, never a silent block, and is
//! paired with the contributions so the action is explainable.

#[derive(Clone, Copy, Debug)]
pub struct Message {
    pub level: u8,
    pub headline: &'static str,
    pub action: &'static str,
}

pub fn message_for(level: u8) -> Message {
    match level {
        0 => Message {
            level,
            headline: "No anomaly.",
            action: "Approve.",
        },
        1 => Message {
            level,
            headline: "Mild deviation from the card's pattern.",
            action: "Approve and monitor.",
        },
        2 => Message {
            level,
            headline: "Behaviour inconsistent with the card's history.",
            action: "Step up authentication before approving.",
        },
        _ => Message {
            level,
            headline: "Strong fraud signal.",
            action: "Hold for review / decline and contact the cardholder.",
        },
    }
}
