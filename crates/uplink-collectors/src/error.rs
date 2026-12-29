//! Error types shared by every pillar's collection sources and persistence
//! traits.

use thiserror::Error;
use uplink_proto::error::{ErrorCode, RemoteError};

/// Failure of an OS collection source (sampler, package source, flow source,
/// prober backend).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SourceError {
    /// The source does not support this operation (e.g. journal reads on a
    /// snapshot-only package source).
    #[error("operation not supported by this source")]
    Unsupported,
    /// Missing OS facility (no BTF, no NVML, service not installed ...).
    #[error("source unavailable: {0}")]
    Unavailable(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    /// Input the source could not parse (unexpected schema, corrupt log).
    #[error("parse error: {0}")]
    Parse(String),
    /// The source did not answer within its time limit.
    #[error("timed out: {0}")]
    TimedOut(String),
    #[error("i/o error: {0}")]
    Io(String),
}

impl From<std::io::Error> for SourceError {
    fn from(err: std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::PermissionDenied => SourceError::PermissionDenied(err.to_string()),
            std::io::ErrorKind::NotFound => SourceError::Unavailable(err.to_string()),
            _ => SourceError::Io(err.to_string()),
        }
    }
}

/// Failure of a persistence trait implementation (backed by `uplink-store`
/// in the agent, or in-memory in tests / degraded mode).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("persistence error: {0}")]
pub struct PersistError(pub String);

impl From<SourceError> for RemoteError {
    fn from(err: SourceError) -> Self {
        let code = match err {
            SourceError::Unsupported => ErrorCode::Unimplemented,
            SourceError::PermissionDenied(_) => ErrorCode::PermissionDenied,
            _ => ErrorCode::Internal,
        };
        RemoteError::new(code, err.to_string())
    }
}

impl From<PersistError> for RemoteError {
    fn from(err: PersistError) -> Self {
        RemoteError::new(ErrorCode::Internal, err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_remote_codes() {
        let denied: RemoteError = SourceError::PermissionDenied("x".into()).into();
        assert_eq!(denied.code, ErrorCode::PermissionDenied);
        let unsupported: RemoteError = SourceError::Unsupported.into();
        assert_eq!(unsupported.code, ErrorCode::Unimplemented);
        let persist: RemoteError = PersistError("db".into()).into();
        assert_eq!(persist.code, ErrorCode::Internal);
        let io = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(matches!(
            SourceError::from(io),
            SourceError::PermissionDenied(_)
        ));
    }
}
