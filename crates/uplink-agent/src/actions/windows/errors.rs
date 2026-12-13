//! One table from Win32 error codes to action failures, and the conversions
//! from `uplink_osops` errors, so every Windows failure reads the same way.

use uplink_osops::delete::RestartError;
use uplink_osops::path::PathError;
use uplink_osops::process::ProcessError;
use uplink_osops::ErrorCode;
use uplink_proto::actions::{ActionErrorCode, ActionFailure};

pub(crate) const ERROR_FILE_NOT_FOUND: u32 = 2;
pub(crate) const ERROR_PATH_NOT_FOUND: u32 = 3;
pub(crate) const ERROR_ACCESS_DENIED: u32 = 5;
pub(crate) const ERROR_SHARING_VIOLATION: u32 = 32;
pub(crate) const ERROR_LOCK_VIOLATION: u32 = 33;
pub(crate) const ERROR_NOT_SUPPORTED: u32 = 50;
pub(crate) const ERROR_INVALID_NAME: u32 = 123;
pub(crate) const ERROR_MORE_DATA: u32 = 234;
pub(crate) const ERROR_DELETE_PENDING: u32 = 303;
pub(crate) const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
pub(crate) const ERROR_DEPENDENT_SERVICES_RUNNING: u32 = 1051;
pub(crate) const ERROR_INVALID_SERVICE_CONTROL: u32 = 1052;
pub(crate) const ERROR_SERVICE_REQUEST_TIMEOUT: u32 = 1053;
pub(crate) const ERROR_SERVICE_ALREADY_RUNNING: u32 = 1056;
pub(crate) const ERROR_SERVICE_DISABLED: u32 = 1058;
pub(crate) const ERROR_SERVICE_DOES_NOT_EXIST: u32 = 1060;
pub(crate) const ERROR_SERVICE_CANNOT_ACCEPT_CTRL: u32 = 1061;
pub(crate) const ERROR_SERVICE_NOT_ACTIVE: u32 = 1062;
pub(crate) const ERROR_SERVICE_DEPENDENCY_FAIL: u32 = 1068;
pub(crate) const ERROR_SERVICE_LOGON_FAILED: u32 = 1069;
pub(crate) const ERROR_SERVICE_MARKED_FOR_DELETE: u32 = 1072;
pub(crate) const ERROR_SERVICE_DEPENDENCY_DELETED: u32 = 1075;
pub(crate) const ERROR_TIMEOUT: u32 = 1460;

/// Every Win32 code the executor expects, with what the user is told.
pub(crate) const WIN32_TABLE: &[(u32, ActionErrorCode, &str)] = &[
    (
        ERROR_ACCESS_DENIED,
        ActionErrorCode::AccessDenied,
        "Windows denied access, even to the Arcane Uplink service.",
    ),
    (
        ERROR_SHARING_VIOLATION,
        ActionErrorCode::InUse,
        "A running program is using this item. Close it and try again.",
    ),
    (
        ERROR_LOCK_VIOLATION,
        ActionErrorCode::InUse,
        "A running program has locked this item. Close it and try again.",
    ),
    (
        ERROR_FILE_NOT_FOUND,
        ActionErrorCode::NotFound,
        "The item no longer exists. Refresh and try again.",
    ),
    (
        ERROR_PATH_NOT_FOUND,
        ActionErrorCode::NotFound,
        "The item no longer exists. Refresh and try again.",
    ),
    (
        ERROR_DELETE_PENDING,
        ActionErrorCode::NotFound,
        "The item is already being deleted.",
    ),
    (
        ERROR_INVALID_NAME,
        ActionErrorCode::NotFound,
        "Windows does not accept this name.",
    ),
    (
        ERROR_NOT_SUPPORTED,
        ActionErrorCode::Unsupported,
        "Windows does not support this here.",
    ),
    (
        ERROR_SERVICE_DOES_NOT_EXIST,
        ActionErrorCode::NotFound,
        "The service no longer exists. Refresh and try again.",
    ),
    (
        ERROR_SERVICE_MARKED_FOR_DELETE,
        ActionErrorCode::NotFound,
        "The service is being removed. Restart the PC to finish removing it.",
    ),
    (
        ERROR_SERVICE_CANNOT_ACCEPT_CTRL,
        ActionErrorCode::CannotStop,
        "The service can't take this request right now. Wait a moment and try again.",
    ),
    (
        ERROR_INVALID_SERVICE_CONTROL,
        ActionErrorCode::CannotStop,
        "The service can't be stopped while Windows is running.",
    ),
    (
        ERROR_DEPENDENT_SERVICES_RUNNING,
        ActionErrorCode::DependentsRunning,
        "Other running services depend on this one.",
    ),
    (
        ERROR_SERVICE_DISABLED,
        ActionErrorCode::Disabled,
        "The service is turned off. Turn the service on in Services first.",
    ),
    (
        ERROR_SERVICE_REQUEST_TIMEOUT,
        ActionErrorCode::Timeout,
        "The service did not answer in time.",
    ),
    (
        ERROR_TIMEOUT,
        ActionErrorCode::Timeout,
        "Windows did not finish this in time.",
    ),
    (
        ERROR_SERVICE_DEPENDENCY_FAIL,
        ActionErrorCode::Internal,
        "A service this one needs could not start.",
    ),
    (
        ERROR_SERVICE_DEPENDENCY_DELETED,
        ActionErrorCode::Internal,
        "A service this one needs is missing.",
    ),
    (
        ERROR_SERVICE_LOGON_FAILED,
        ActionErrorCode::Internal,
        "The service could not sign in with its account. Check its Log On settings in Services.",
    ),
];

/// Maps Win32 codes to action failures.
pub(crate) struct Win32;

impl Win32 {
    pub(crate) fn code(code: u32) -> ActionErrorCode {
        WIN32_TABLE
            .iter()
            .find(|(known, _, _)| *known == code)
            .map_or(ActionErrorCode::Internal, |(_, mapped, _)| *mapped)
    }

    /// The failure for `code`; unknown codes carry Windows' own text.
    pub(crate) fn failure(code: u32) -> ActionFailure {
        match WIN32_TABLE.iter().find(|(known, _, _)| *known == code) {
            Some((_, mapped, message)) => ActionFailure::new(*mapped, *message),
            None => ActionFailure::new(ActionErrorCode::Internal, Self::unknown(code)),
        }
    }

    /// The failure for `code` with `subject` (a service or program name)
    /// leading the sentence.
    pub(crate) fn failure_for(subject: &str, code: u32) -> ActionFailure {
        let mut failure = Self::failure(code);
        failure.message = format!("{subject}: {}", failure.message);
        failure
    }

    fn unknown(code: u32) -> String {
        let text = Self::system_text(code);
        let text = text.trim().trim_end_matches('.');
        if text.is_empty() {
            format!("Windows error {code}.")
        } else {
            format!("Windows error {code}: {text}.")
        }
    }

    fn system_text(code: u32) -> String {
        windows::core::HRESULT::from_win32(code).message()
    }
}

/// `uplink_osops` codes are the action codes they mirror.
pub(crate) fn action_code(code: ErrorCode) -> ActionErrorCode {
    match code {
        ErrorCode::NotFound => ActionErrorCode::NotFound,
        ErrorCode::TargetChanged => ActionErrorCode::TargetChanged,
        ErrorCode::AccessDenied => ActionErrorCode::AccessDenied,
        ErrorCode::InUse => ActionErrorCode::InUse,
        ErrorCode::Timeout => ActionErrorCode::Timeout,
        ErrorCode::TooMany => ActionErrorCode::TooMany,
        ErrorCode::Unsupported => ActionErrorCode::Unsupported,
        ErrorCode::Internal => ActionErrorCode::Internal,
    }
}

pub(crate) fn process_failure(error: &ProcessError) -> ActionFailure {
    if let ProcessError::Internal(detail) = error {
        tracing::warn!(%detail, "ending a process failed");
    }
    ActionFailure::new(action_code(error.code()), error.message())
}

/// SYSTEM has no network credentials, so a drive the service cannot see is
/// most often a user's mapped network drive.
pub(crate) const NETWORK_DRIVE: &str = "Delete files on network drives from File Explorer.";

pub(crate) fn path_failure(error: &PathError) -> ActionFailure {
    match error {
        PathError::Network => ActionFailure::new(ActionErrorCode::Unsupported, NETWORK_DRIVE),
        PathError::Os { code } => {
            tracing::warn!(code, "opening a path failed");
            ActionFailure::new(action_code(error.code()), error.message())
        }
        other => ActionFailure::new(action_code(other.code()), other.message()),
    }
}

pub(crate) fn restart_failure(error: &RestartError) -> ActionFailure {
    match error {
        RestartError::Path(path) => path_failure(path),
        other => ActionFailure::new(action_code(other.code()), other.message()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mapped_code_yields_its_documented_action_code() {
        let expected = [
            (ERROR_ACCESS_DENIED, ActionErrorCode::AccessDenied),
            (ERROR_SHARING_VIOLATION, ActionErrorCode::InUse),
            (ERROR_LOCK_VIOLATION, ActionErrorCode::InUse),
            (ERROR_FILE_NOT_FOUND, ActionErrorCode::NotFound),
            (ERROR_PATH_NOT_FOUND, ActionErrorCode::NotFound),
            (ERROR_SERVICE_DOES_NOT_EXIST, ActionErrorCode::NotFound),
            (
                ERROR_SERVICE_CANNOT_ACCEPT_CTRL,
                ActionErrorCode::CannotStop,
            ),
            (ERROR_INVALID_SERVICE_CONTROL, ActionErrorCode::CannotStop),
            (
                ERROR_DEPENDENT_SERVICES_RUNNING,
                ActionErrorCode::DependentsRunning,
            ),
            (ERROR_SERVICE_DISABLED, ActionErrorCode::Disabled),
            (ERROR_SERVICE_REQUEST_TIMEOUT, ActionErrorCode::Timeout),
            (ERROR_TIMEOUT, ActionErrorCode::Timeout),
            (ERROR_NOT_SUPPORTED, ActionErrorCode::Unsupported),
        ];
        for (code, action) in expected {
            assert_eq!(Win32::code(code), action, "code {code}");
            assert_eq!(Win32::failure(code).code, action, "code {code}");
        }
        for (code, _, message) in WIN32_TABLE {
            assert!(message.ends_with('.'), "code {code}: {message}");
            assert!(!message.contains('\u{2014}'), "code {code}");
        }
    }

    #[test]
    fn unknown_codes_are_internal_and_name_the_code() {
        let failure = Win32::failure(1_234_567);
        assert_eq!(failure.code, ActionErrorCode::Internal);
        assert!(failure.message.starts_with("Windows error 1234567"));
        assert!(failure.message.ends_with('.'));
    }

    #[test]
    fn a_subject_leads_the_message() {
        let failure = Win32::failure_for("Print Spooler", ERROR_SERVICE_DISABLED);
        assert_eq!(failure.code, ActionErrorCode::Disabled);
        assert!(failure.message.starts_with("Print Spooler: "));
    }

    #[test]
    fn network_paths_are_unsupported_with_the_explorer_hint() {
        let failure = path_failure(&PathError::Network);
        assert_eq!(failure.code, ActionErrorCode::Unsupported);
        assert_eq!(failure.message, NETWORK_DRIVE);
    }
}
