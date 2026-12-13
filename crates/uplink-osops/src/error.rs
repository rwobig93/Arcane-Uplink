//! Error codes shared by every operation, mirroring the action failure codes
//! the agent reports over IPC so executors map them one to one.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    TargetChanged,
    AccessDenied,
    InUse,
    Timeout,
    TooMany,
    Unsupported,
    Internal,
}

/// One item that could not be handled, with a user-facing message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathFailure {
    pub path: String,
    pub code: ErrorCode,
    pub message: String,
}

/// Failures are capped so a huge tree cannot produce a huge report; the
/// count keeps going past the cap.
pub const MAX_FAILURES: usize = 100;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureList {
    pub items: Vec<PathFailure>,
    pub total: u64,
}

impl FailureList {
    pub fn push(&mut self, failure: PathFailure) {
        self.total += 1;
        if self.items.len() < MAX_FAILURES {
            self.items.push(failure);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    pub fn truncated(&self) -> bool {
        self.total > self.items.len() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_cap_but_keep_counting() {
        let mut list = FailureList::default();
        for n in 0..150 {
            list.push(PathFailure {
                path: format!("/x/{n}"),
                code: ErrorCode::InUse,
                message: "In use.".into(),
            });
        }
        assert_eq!(list.items.len(), MAX_FAILURES);
        assert_eq!(list.total, 150);
        assert!(list.truncated());
    }
}
