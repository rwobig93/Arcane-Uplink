//! The single safety policy for destructive actions on paths, processes and
//! services.
//!
//! Every executor (the Windows agent, the Linux root helper, the Windows
//! per-action UAC helper and the app acting as the signed-in user) runs these
//! checks before it touches anything, and the app runs the same checks to
//! disable menu items and to word warnings. Nothing here performs I/O: every
//! machine-specific fact arrives in [`PathEnv`] or [`ProcessFacts`], and every
//! check takes an [`OsFlavor`] so both tables are tested on every host.

pub mod paths;
pub mod processes;
pub mod services;
mod tables;

use serde::{Deserialize, Serialize};

pub use paths::{NormalPath, PathEnv, PathPolicy, PathRefusal};
pub use processes::{ProcessFacts, ProcessPolicy};
pub use services::{ServiceOp, ServicePolicy};

/// The outcome of a policy check. Reasons are user-facing sentences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    Allowed,
    /// Allowed only after the user acknowledges `reason`.
    Warn {
        reason: String,
    },
    Denied {
        reason: String,
    },
}

impl Verdict {
    pub fn warn(reason: &str) -> Self {
        Self::Warn {
            reason: reason.to_string(),
        }
    }

    pub fn denied(reason: &str) -> Self {
        Self::Denied {
            reason: reason.to_string(),
        }
    }

    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }

    pub fn is_denied(&self) -> bool {
        matches!(self, Self::Denied { .. })
    }

    pub fn needs_acknowledgement(&self) -> bool {
        matches!(self, Self::Warn { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Allowed => None,
            Self::Warn { reason } | Self::Denied { reason } => Some(reason),
        }
    }
}

/// Which operating system's rules apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsFlavor {
    Windows,
    Linux,
}

impl OsFlavor {
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    pub fn is_windows(self) -> bool {
        self == Self::Windows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_helpers_classify_each_variant() {
        assert!(Verdict::Allowed.is_allowed());
        assert!(Verdict::warn("Careful.").needs_acknowledgement());
        assert!(Verdict::denied("No.").is_denied());
        assert_eq!(Verdict::denied("No.").reason(), Some("No."));
        assert_eq!(Verdict::Allowed.reason(), None);
    }

    /// Reasons are shown as full sentences in confirmation dialogs and failure
    /// messages, which the UI text guide writes as `<What happened>. <What to
    /// do next>.` - so every reason starts with a capital and ends with a period.
    #[test]
    fn every_reason_reads_as_ui_sentences() {
        for reason in tables::all_reasons() {
            assert!(!reason.trim().is_empty(), "empty reason");
            assert!(
                reason.chars().next().is_some_and(char::is_uppercase),
                "reason must start with a capital: {reason}"
            );
            assert!(
                reason.ends_with('.'),
                "reason must end with a period: {reason}"
            );
            assert!(
                !reason.contains('\u{2014}'),
                "reason uses an em dash: {reason}"
            );
            assert!(
                !reason.ends_with(".."),
                "reason ends with two periods: {reason}"
            );
        }
        for refusal in PathRefusal::ALL {
            let message = refusal.message();
            assert!(
                message.ends_with('.') && message.chars().next().is_some_and(char::is_uppercase)
            );
        }
    }
}
