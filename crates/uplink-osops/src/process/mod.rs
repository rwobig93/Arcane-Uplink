//! Verified process termination: the process is opened once and its identity
//! is checked on that handle, so a reused PID is never ended.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::ErrorCode;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::ProcessHandle;
#[cfg(windows)]
pub use windows::ProcessHandle;

/// The systemd unit (`name.service`) a process belongs to, from its cgroup. Linux only; `None`
/// for processes outside a system service or that cannot be read.
#[cfg(target_os = "linux")]
pub fn unit_of(pid: u32) -> Option<String> {
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    crate::holders::procscan::parse_cgroup_service(&cgroup)
}

/// How long callers wait for a process to exit when they have no reason to
/// choose otherwise.
pub const DEFAULT_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminateMode {
    /// Ask the process to exit (`SIGTERM`). Not available on Windows.
    Graceful,
    /// End it immediately (`SIGKILL`, `TerminateProcess`).
    Force,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Termination {
    Exited,
    /// A graceful request was delivered but the process is still running
    /// after the timeout; the caller can offer Force.
    StillRunning,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProcessError {
    #[error("the process has already ended")]
    NotFound,
    #[error("the process ID now belongs to a different process")]
    TargetChanged,
    #[error("access denied")]
    AccessDenied,
    #[error("the process did not exit in time")]
    Timeout,
    #[error("{0}")]
    Unsupported(&'static str),
    #[error("OS error: {0}")]
    Internal(String),
}

impl ProcessError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::NotFound => ErrorCode::NotFound,
            Self::TargetChanged => ErrorCode::TargetChanged,
            Self::AccessDenied => ErrorCode::AccessDenied,
            Self::Timeout => ErrorCode::Timeout,
            Self::Unsupported(_) => ErrorCode::Unsupported,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }

    /// User-facing wording; the technical detail of `Internal` is logged by
    /// the caller, not shown.
    pub fn message(&self) -> String {
        match self {
            Self::NotFound => "The process has already ended.".to_string(),
            Self::TargetChanged => {
                "The process ID now belongs to a different process. Refresh the list and try again."
                    .to_string()
            }
            Self::AccessDenied => "Ending this process needs administrator rights.".to_string(),
            Self::Timeout => "The process did not end in time. Try again.".to_string(),
            Self::Unsupported(reason) => (*reason).to_string(),
            Self::Internal(_) => {
                "The process could not be ended. Check the log for details.".to_string()
            }
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const GRACEFUL_UNSUPPORTED: &str =
    "Windows cannot ask this process to close from here. End it instead.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_codes_and_sentences() {
        let errors = [
            ProcessError::NotFound,
            ProcessError::TargetChanged,
            ProcessError::AccessDenied,
            ProcessError::Timeout,
            ProcessError::Unsupported(GRACEFUL_UNSUPPORTED),
            ProcessError::Internal("x".into()),
        ];
        for error in &errors {
            assert!(error.message().ends_with('.'), "{error:?}");
        }
        assert_eq!(ProcessError::Timeout.code(), ErrorCode::Timeout);
        assert_eq!(
            ProcessError::Unsupported("x").code(),
            ErrorCode::Unsupported
        );
    }
}
