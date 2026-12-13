//! `uplink_osops` errors as action failures, shared by the Windows executor
//! and the Linux root helper.

use uplink_osops::process::ProcessError;
use uplink_osops::ErrorCode;
use uplink_proto::actions::{ActionErrorCode, ActionFailure};

/// `uplink_osops` codes are the action codes they mirror.
pub fn action_code(code: ErrorCode) -> ActionErrorCode {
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

pub fn process_failure(error: &ProcessError) -> ActionFailure {
    if let ProcessError::Internal(detail) = error {
        tracing::warn!(%detail, "process operation failed");
    }
    ActionFailure::new(action_code(error.code()), error.message())
}
