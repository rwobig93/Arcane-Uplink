//! What the user reads when an entity action cannot run or fails: one table for every failure
//! source (the service, local operations and the approval helper).

use uplink_osops::path::PathError;
use uplink_osops::process::ProcessError;
use uplink_proto::actions::{ActionErrorCode, ActionFailure, PathFailure};

use crate::client::Failure;
use crate::platform::elevated_request::ElevatedActionError;

pub const UPDATE_SERVICE: &str = "Update the Arcane Uplink service to use this.";
pub const NOT_CONNECTED: &str = "The Arcane Uplink service is not running. Start it and try again.";
pub const CONNECTION_LOST: &str =
    "The service connection was lost. The action may still finish; check again.";
pub const NOT_CONFIRMED: &str =
    "The service did not answer. The action may still finish; check again.";
pub const NOT_RECEIVED: &str = "The service did not receive the action. Try again.";
pub const HELPER_MISSING: &str = "Reinstall Arcane Uplink to use this.";
pub const UAC_REFUSES: &str =
    "Windows is set to refuse administrator requests from this account. Ask an administrator.";
pub const APPROVAL_CANCELLED: &str = "Administrator approval was cancelled. Nothing was changed.";
pub const APPROVAL_EXPIRED: &str = "Approval took too long. Try again.";
pub const NOT_ELEVATED: &str = "Windows did not give administrator rights. Ask an administrator.";
pub const JOB_CANCELLED: &str = "The action was cancelled.";
pub const TARGET_CHANGED: &str =
    "The process or file changed since you chose it. Refresh and try again.";
pub const FINISH_OPEN_ACTION: &str = "Finish the open action first.";
pub const ACCESS_DENIED_RETRY: &str = "This needs administrator approval.";

/// Shown with the irreversible tick of every delete on Windows.
pub const PERMANENT_DELETE_WINDOWS: &str =
    "Deleted items don't go to the Recycle Bin and can't be recovered";
/// Shown with the irreversible tick of every delete on Linux.
pub const PERMANENT_DELETE_LINUX: &str =
    "Deleted items don't go to the Trash and can't be recovered";

/// The permanent-delete warning for the running OS.
pub fn permanent_delete_warning(windows: bool) -> &'static str {
    if windows {
        PERMANENT_DELETE_WINDOWS
    } else {
        PERMANENT_DELETE_LINUX
    }
}

/// Text for a service failure code that carried no message of its own.
pub fn code_message(code: ActionErrorCode) -> &'static str {
    match code {
        ActionErrorCode::Protected => {
            "Arcane Uplink does not allow this change to protect your system."
        }
        ActionErrorCode::NeedsAcknowledgement => {
            "Confirm that you understand the risk, then try again."
        }
        ActionErrorCode::NotFound => "The item no longer exists. Refresh and try again.",
        ActionErrorCode::TargetChanged => TARGET_CHANGED,
        ActionErrorCode::AccessDenied => {
            "Access was denied. Try again with administrator approval."
        }
        ActionErrorCode::InUse => "Another program is using this item. Close it and try again.",
        ActionErrorCode::DependentsRunning => "Other services depend on this one.",
        ActionErrorCode::CannotStop => "The service cannot be stopped right now.",
        ActionErrorCode::Disabled => "This action is turned off on this computer.",
        ActionErrorCode::Timeout => "The action took too long. Try again.",
        ActionErrorCode::TooMany => "Too many items were chosen. Choose fewer and try again.",
        ActionErrorCode::Busy => "The service is busy with other actions. Try again in a moment.",
        ActionErrorCode::Unsupported => "This action is not supported on this computer.",
        ActionErrorCode::Internal => "The action failed. Check the log for details.",
    }
}

/// Every fixed sentence above, for the wording tests.
pub const FIXED: &[&str] = &[
    UPDATE_SERVICE,
    NOT_CONNECTED,
    CONNECTION_LOST,
    NOT_CONFIRMED,
    NOT_RECEIVED,
    HELPER_MISSING,
    UAC_REFUSES,
    APPROVAL_CANCELLED,
    APPROVAL_EXPIRED,
    NOT_ELEVATED,
    JOB_CANCELLED,
    TARGET_CHANGED,
    FINISH_OPEN_ACTION,
    ACCESS_DENIED_RETRY,
];

/// How the system's approval prompt ended without running the action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    /// The prompt was dismissed or denied; nothing changed.
    Cancelled,
    /// The request waited too long before it was approved.
    Expired,
}

/// A failed or stopped entity action, written for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionError {
    pub code: ActionErrorCode,
    pub message: String,
    pub failures: Vec<PathFailure>,
    /// Running services that depend on the one being stopped.
    pub dependents: Vec<String>,
    pub approval: Option<ApprovalOutcome>,
    /// The user cancelled the running job.
    pub cancelled: bool,
    /// The action may still be running; the user can check again.
    pub connection_lost: bool,
    /// Access was denied locally; the privileged route can be offered.
    pub retry_privileged: bool,
}

impl ActionError {
    pub fn new(code: ActionErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            failures: Vec::new(),
            dependents: Vec::new(),
            approval: None,
            cancelled: false,
            connection_lost: false,
            retry_privileged: false,
        }
    }

    pub fn from_failure(failure: ActionFailure) -> Self {
        let message = if failure.message.trim().is_empty() {
            code_message(failure.code).to_owned()
        } else {
            failure.message
        };
        Self {
            failures: failure.failures,
            dependents: failure.dependents,
            ..Self::new(failure.code, message)
        }
    }

    pub fn from_client(failure: &Failure) -> Self {
        match failure {
            Failure::Unsupported { .. } => Self::new(ActionErrorCode::Unsupported, UPDATE_SERVICE),
            Failure::NotConnected => Self::new(ActionErrorCode::Internal, NOT_CONNECTED),
            Failure::Unconfirmed => Self {
                connection_lost: true,
                ..Self::new(ActionErrorCode::Internal, NOT_CONFIRMED)
            },
            other => Self::new(ActionErrorCode::Internal, other.message()),
        }
    }

    pub fn from_process(error: &ProcessError) -> Self {
        let mut mapped = Self::new(map_osops_code(error.code()), error.message());
        mapped.retry_privileged = matches!(error, ProcessError::AccessDenied);
        mapped
    }

    pub fn from_path(error: &PathError) -> Self {
        let mut mapped = Self::new(map_osops_code(error.code()), error.message());
        mapped.retry_privileged = matches!(error, PathError::AccessDenied);
        mapped
    }

    pub fn from_elevated(error: &ElevatedActionError) -> Self {
        match error {
            ElevatedActionError::Cancelled => Self {
                approval: Some(ApprovalOutcome::Cancelled),
                ..Self::new(ActionErrorCode::AccessDenied, APPROVAL_CANCELLED)
            },
            ElevatedActionError::Expired => Self {
                approval: Some(ApprovalOutcome::Expired),
                ..Self::new(ActionErrorCode::Timeout, APPROVAL_EXPIRED)
            },
            ElevatedActionError::NotElevated => {
                Self::new(ActionErrorCode::AccessDenied, NOT_ELEVATED)
            }
            ElevatedActionError::Unavailable(_) => {
                Self::new(ActionErrorCode::Unsupported, HELPER_MISSING)
            }
            ElevatedActionError::Invalid(message) => {
                Self::new(ActionErrorCode::NotFound, message.clone())
            }
            ElevatedActionError::Refused
            | ElevatedActionError::ServiceUnreachable
            | ElevatedActionError::ServiceRefused
            | ElevatedActionError::TimedOut
            | ElevatedActionError::Failed(_) => {
                Self::new(ActionErrorCode::Internal, error.to_string())
            }
        }
    }

    /// `deleted` is what a delete had already removed, where that is known.
    pub fn cancelled(deleted: Option<u64>) -> Self {
        let message = match deleted {
            None => JOB_CANCELLED.to_owned(),
            Some(0) => format!("{JOB_CANCELLED} Nothing was deleted."),
            Some(1) => format!("{JOB_CANCELLED} 1 item was already deleted."),
            Some(items) => format!("{JOB_CANCELLED} {items} items were already deleted."),
        };
        Self {
            cancelled: true,
            ..Self::new(ActionErrorCode::Internal, message)
        }
    }

    pub fn connection_lost() -> Self {
        Self {
            connection_lost: true,
            ..Self::new(ActionErrorCode::Internal, CONNECTION_LOST)
        }
    }

    pub fn not_received() -> Self {
        Self::new(ActionErrorCode::Internal, NOT_RECEIVED)
    }

    /// The approval prompt did not run the action, so the dialog goes back to Confirm.
    pub fn is_approval_stop(&self) -> bool {
        self.approval.is_some()
    }

    /// The user can acknowledge a warning and send the action again.
    pub fn needs_acknowledgement(&self) -> bool {
        self.code == ActionErrorCode::NeedsAcknowledgement
    }

    /// Lines for the "Copy details" button.
    pub fn details(&self) -> String {
        let mut lines = vec![self.message.clone()];
        lines.extend(
            self.failures
                .iter()
                .map(|failure| format!("{}: {}", failure.path, failure.message)),
        );
        lines.join("\n")
    }
}

fn map_osops_code(code: uplink_osops::ErrorCode) -> ActionErrorCode {
    use uplink_osops::ErrorCode as Os;
    match code {
        Os::NotFound => ActionErrorCode::NotFound,
        Os::TargetChanged => ActionErrorCode::TargetChanged,
        Os::AccessDenied => ActionErrorCode::AccessDenied,
        Os::InUse => ActionErrorCode::InUse,
        Os::Timeout => ActionErrorCode::Timeout,
        Os::TooMany => ActionErrorCode::TooMany,
        Os::Unsupported => ActionErrorCode::Unsupported,
        Os::Internal => ActionErrorCode::Internal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODES: [ActionErrorCode; 14] = [
        ActionErrorCode::Protected,
        ActionErrorCode::NeedsAcknowledgement,
        ActionErrorCode::NotFound,
        ActionErrorCode::TargetChanged,
        ActionErrorCode::AccessDenied,
        ActionErrorCode::InUse,
        ActionErrorCode::DependentsRunning,
        ActionErrorCode::CannotStop,
        ActionErrorCode::Disabled,
        ActionErrorCode::Timeout,
        ActionErrorCode::TooMany,
        ActionErrorCode::Busy,
        ActionErrorCode::Unsupported,
        ActionErrorCode::Internal,
    ];

    #[test]
    fn every_code_has_text_and_keeps_the_services_own_message() {
        for code in CODES {
            let silent = ActionError::from_failure(ActionFailure::new(code, " "));
            assert_eq!(silent.message, code_message(code));
            assert_eq!(silent.code, code);
            let own = ActionError::from_failure(ActionFailure::new(code, "Their text."));
            assert_eq!(own.message, "Their text.");
        }
    }

    #[test]
    fn every_helper_error_maps_to_a_message() {
        let errors = [
            ElevatedActionError::Cancelled,
            ElevatedActionError::Unavailable("x".into()),
            ElevatedActionError::Invalid("Bad.".into()),
            ElevatedActionError::NotElevated,
            ElevatedActionError::Refused,
            ElevatedActionError::ServiceUnreachable,
            ElevatedActionError::ServiceRefused,
            ElevatedActionError::Expired,
            ElevatedActionError::TimedOut,
            ElevatedActionError::Failed("x".into()),
        ];
        for error in &errors {
            let mapped = ActionError::from_elevated(error);
            assert!(!mapped.message.is_empty(), "{error:?}");
        }
        let cancelled = ActionError::from_elevated(&ElevatedActionError::Cancelled);
        assert_eq!(cancelled.approval, Some(ApprovalOutcome::Cancelled));
        assert!(cancelled.is_approval_stop());
        let expired = ActionError::from_elevated(&ElevatedActionError::Expired);
        assert_eq!(expired.approval, Some(ApprovalOutcome::Expired));
        assert_eq!(expired.message, APPROVAL_EXPIRED);
        assert_eq!(
            ActionError::from_elevated(&ElevatedActionError::NotElevated).message,
            NOT_ELEVATED
        );
        assert_eq!(
            ActionError::from_elevated(&ElevatedActionError::Unavailable("x".into())).message,
            HELPER_MISSING
        );
    }

    #[test]
    fn unknown_pillar_asks_for_a_service_update() {
        let error = ActionError::from_client(&Failure::unsupported("actions"));
        assert_eq!(error.message, UPDATE_SERVICE);
    }

    #[test]
    fn local_access_denied_offers_the_privileged_route() {
        assert!(ActionError::from_process(&ProcessError::AccessDenied).retry_privileged);
        assert!(ActionError::from_path(&PathError::AccessDenied).retry_privileged);
        assert!(!ActionError::from_process(&ProcessError::NotFound).retry_privileged);
    }

    #[test]
    fn only_the_permanent_delete_warnings_name_the_bin() {
        let mut named = Vec::new();
        let all = FIXED
            .iter()
            .copied()
            .chain(CODES.iter().map(|code| code_message(*code)))
            .chain([PERMANENT_DELETE_WINDOWS, PERMANENT_DELETE_LINUX]);
        for text in all {
            if text.contains("Recycle Bin") || text.contains("Trash") {
                named.push(text);
            }
        }
        assert_eq!(named, [PERMANENT_DELETE_WINDOWS, PERMANENT_DELETE_LINUX]);
    }

    #[test]
    fn connection_loss_and_cancel_are_flagged() {
        assert!(ActionError::connection_lost().connection_lost);
        assert!(ActionError::cancelled(None).cancelled);
        assert!(!ActionError::not_received().connection_lost);
        let unconfirmed = ActionError::from_client(&Failure::Unconfirmed);
        assert!(unconfirmed.connection_lost);
        assert_eq!(unconfirmed.message, NOT_CONFIRMED);
    }

    #[test]
    fn a_cancelled_delete_says_what_is_gone() {
        let text = |deleted| ActionError::cancelled(deleted).message;
        assert_eq!(text(None), "The action was cancelled.");
        assert_eq!(
            text(Some(0)),
            "The action was cancelled. Nothing was deleted."
        );
        assert_eq!(
            text(Some(1)),
            "The action was cancelled. 1 item was already deleted."
        );
        assert_eq!(
            text(Some(12)),
            "The action was cancelled. 12 items were already deleted."
        );
    }
}
