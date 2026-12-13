//! The contract between the unelevated app and the short-lived elevated
//! helpers it launches through a UAC prompt (`uplink-agent elevated-action`
//! and the elevated scan mode): the request file the app writes, its name
//! shape, its limits and the helper's exit codes.
//!
//! The app writes one JSON [`ElevatedEnvelope`] per launch to a new file named
//! by [`request_file_name`] and passes the sha256 of its exact bytes on the
//! helper's command line. The helper validates everything again inside the
//! elevated process; nothing here is trusted there except these constants.

use serde::{Deserialize, Serialize};

use crate::actions::{ActCommand, WatchToken};
use crate::query::UnixMs;

/// Envelope version; the helper refuses any other.
pub const REQUEST_VERSION: u16 = 1;
/// Leaf prefix of every request file.
pub const REQUEST_FILE_PREFIX: &str = "arcane-uplink-elevated-";
/// Lowercase hex characters between the prefix and the extension.
pub const REQUEST_FILE_HEX_LEN: usize = 32;
/// Extension of every request file.
pub const REQUEST_FILE_EXTENSION: &str = ".json";
/// Largest request file the helper reads.
pub const MAX_REQUEST_BYTES: u64 = 64 * 1024;
/// How old a request may be when the helper reads it: the user is answering
/// a prompt already on screen, and a request left behind is inert after this.
pub const MAX_REQUEST_AGE_MS: i64 = 120_000;
/// How far in the future a request may be stamped (clock jitter).
pub const MAX_REQUEST_SKEW_MS: i64 = 5_000;
/// Length of the sha256 digest argument in lowercase hex.
pub const DIGEST_HEX_LEN: usize = 64;

/// Subcommand of the per-action helper.
pub const ACTION_SUBCOMMAND: &str = "elevated-action";
/// Subcommand of the elevated scan helper.
pub const SCAN_SUBCOMMAND: &str = "elevated-scan";
pub const REQUEST_FLAG: &str = "--request";
pub const DIGEST_FLAG: &str = "--digest";

/// A fresh request file leaf from the OS CSPRNG.
pub fn request_file_name() -> String {
    format!(
        "{REQUEST_FILE_PREFIX}{}{REQUEST_FILE_EXTENSION}",
        uuid::Uuid::new_v4().simple()
    )
}

/// Whether `leaf` has exactly the shape [`request_file_name`] produces.
pub fn is_request_file_name(leaf: &str) -> bool {
    leaf.strip_prefix(REQUEST_FILE_PREFIX)
        .and_then(|rest| rest.strip_suffix(REQUEST_FILE_EXTENSION))
        .is_some_and(|hex| {
            hex.len() == REQUEST_FILE_HEX_LEN
                && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// Whether `digest` is a lowercase hex sha256.
pub fn is_digest(digest: &str) -> bool {
    digest.len() == DIGEST_HEX_LEN
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// What a request asks the helper to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElevatedKind {
    Action,
    VolumeScan,
}

/// Who the app says it is. Recorded, never trusted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestedBy {
    pub sid: String,
    pub pid: u32,
}

/// The request file. Unknown top-level fields are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElevatedEnvelope<B> {
    pub version: u16,
    pub kind: ElevatedKind,
    pub created_at_ms: UnixMs,
    pub requested_by: RequestedBy,
    pub body: B,
}

/// The body of an [`ElevatedKind::Action`] request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionBody {
    /// The app follows the job with this token.
    pub watch: WatchToken,
    pub command: ActCommand,
}

/// Prefix of the single-use pipe a scan helper writes to; 32 lowercase hex
/// characters follow.
pub const SCAN_PIPE_PREFIX: &str = r"\\.\pipe\arcane-uplink-scan-";

/// The only rights the scan pipe grants and the helper asks for:
/// `FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE`. Not
/// `GENERIC_WRITE`, whose `FILE_APPEND_DATA` is the right to create pipe
/// instances.
pub const SCAN_PIPE_CLIENT_ACCESS: u32 = 0x0010_0082;

/// A fresh scan pipe name from the OS CSPRNG.
pub fn scan_pipe_name() -> String {
    format!("{SCAN_PIPE_PREFIX}{}", uuid::Uuid::new_v4().simple())
}

/// Whether `pipe` has exactly the shape [`scan_pipe_name`] produces.
pub fn is_scan_pipe_name(pipe: &str) -> bool {
    pipe.strip_prefix(SCAN_PIPE_PREFIX).is_some_and(|hex| {
        hex.len() == REQUEST_FILE_HEX_LEN
            && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// Whether `volume` is exactly a volume GUID path, `\\?\Volume{GUID}\`.
pub fn is_volume_guid_path(volume: &str) -> bool {
    let Some(guid) = volume
        .strip_prefix(r"\\?\Volume{")
        .and_then(|rest| rest.strip_suffix(r"}\"))
    else {
        return false;
    };
    let groups: Vec<&str> = guid.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The body of an [`ElevatedKind::VolumeScan`] request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeScanBody {
    /// `\\?\Volume{GUID}\`.
    pub volume: String,
    /// The app's pipe, named by [`scan_pipe_name`].
    pub pipe: String,
    /// The app process that created the pipe.
    pub app_pid: u32,
}

impl VolumeScanBody {
    /// Shape checks only; the helper also checks the pipe's server process.
    pub fn is_well_formed(&self) -> bool {
        is_scan_pipe_name(&self.pipe) && is_volume_guid_path(&self.volume) && self.app_pid != 0
    }
}

/// The helper's exit code: its only result channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HelperExit {
    /// The agent accepted the request and answered with a job.
    Submitted,
    /// The helper's token is not elevated.
    NotElevated,
    /// The request failed validation, the allow-list or the policy.
    Refused,
    /// The agent could not be reached.
    ServiceUnreachable,
    /// The agent refused the request.
    ServiceRefused,
    /// Anything else, including the watchdog.
    Failed,
    /// Not Windows.
    Unsupported,
    /// The request was older than [`MAX_REQUEST_AGE_MS`] when read.
    Expired,
    /// Scan: the volume cannot be read directly; the reason was sent over
    /// the pipe when it was reachable.
    ScanNotEligible,
    /// Scan: the pipe was not the app's (name, server process or open).
    ScanPipeCheckFailed,
    /// Scan: reading the volume failed after streaming began.
    ScanReadFailed,
}

impl HelperExit {
    /// Codes 17-19 belong to the elevated scan mode.
    pub const ALL: [HelperExit; 11] = [
        HelperExit::Submitted,
        HelperExit::NotElevated,
        HelperExit::Refused,
        HelperExit::ServiceUnreachable,
        HelperExit::ServiceRefused,
        HelperExit::Failed,
        HelperExit::Unsupported,
        HelperExit::Expired,
        HelperExit::ScanNotEligible,
        HelperExit::ScanPipeCheckFailed,
        HelperExit::ScanReadFailed,
    ];

    pub fn code(self) -> u8 {
        match self {
            HelperExit::Submitted => 0,
            HelperExit::NotElevated => 10,
            HelperExit::Refused => 11,
            HelperExit::ServiceUnreachable => 12,
            HelperExit::ServiceRefused => 13,
            HelperExit::Failed => 14,
            HelperExit::Unsupported => 15,
            HelperExit::Expired => 16,
            HelperExit::ScanNotEligible => 17,
            HelperExit::ScanPipeCheckFailed => 18,
            HelperExit::ScanReadFailed => 19,
        }
    }

    pub fn from_code(code: u32) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|exit| u32::from(exit.code()) == code)
    }

    /// Stable lowercase name for audit lines.
    pub fn label(self) -> &'static str {
        match self {
            HelperExit::Submitted => "submitted",
            HelperExit::NotElevated => "not_elevated",
            HelperExit::Refused => "refused",
            HelperExit::ServiceUnreachable => "service_unreachable",
            HelperExit::ServiceRefused => "service_refused",
            HelperExit::Failed => "failed",
            HelperExit::Unsupported => "unsupported",
            HelperExit::Expired => "expired",
            HelperExit::ScanNotEligible => "scan_not_eligible",
            HelperExit::ScanPipeCheckFailed => "scan_pipe_check_failed",
            HelperExit::ScanReadFailed => "scan_read_failed",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_names_match_the_shape_check() {
        let name = request_file_name();
        assert!(is_request_file_name(&name), "{name}");
        assert_ne!(name, request_file_name());
        for refused in [
            "arcane-uplink-elevated-0123456789ABCDEF0123456789abcdef.json",
            "arcane-uplink-elevated-0123456789abcdef0123456789abcde.json",
            "arcane-uplink-elevated-0123456789abcdef0123456789abcdef.json.exe",
            "arcane-uplink-elevated-0123456789abcdef0123456789abcdef.json:zone",
            "0123456789abcdef0123456789abcdef.json",
            "",
        ] {
            assert!(!is_request_file_name(refused), "{refused}");
        }
    }

    #[test]
    fn exit_codes_are_stable_and_round_trip() {
        let codes: Vec<u8> = HelperExit::ALL.iter().map(|exit| exit.code()).collect();
        assert_eq!(codes, vec![0, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19]);
        for exit in HelperExit::ALL {
            assert_eq!(HelperExit::from_code(u32::from(exit.code())), Some(exit));
        }
        for reserved in [1, 9, 20, 255] {
            assert_eq!(HelperExit::from_code(reserved), None);
        }
    }

    #[test]
    fn scan_bodies_accept_only_the_exact_shapes() {
        let good = VolumeScanBody {
            volume: r"\\?\Volume{0a1b2c3d-0000-4e5f-8a9b-0123456789ab}\".into(),
            pipe: scan_pipe_name(),
            app_pid: 42,
        };
        assert!(good.is_well_formed(), "{good:?}");
        let hex = "0123456789abcdef0123456789abcdef";
        for pipe in [
            format!(r"\\.\pipe\arcane-uplink-scan-{}", hex.to_uppercase()),
            format!(r"\\.\pipe\arcane-uplink-scan-{hex}0"),
            format!(r"\\server\pipe\arcane-uplink-scan-{hex}"),
            format!(r"\\.\pipe\arcane-uplink-scan-{hex}\x"),
            String::new(),
        ] {
            let body = VolumeScanBody {
                pipe: pipe.clone(),
                ..good.clone()
            };
            assert!(!body.is_well_formed(), "{pipe}");
        }
        for volume in [
            r"\\?\Volume{0a1b2c3d-0000-4e5f-8a9b-0123456789ab}",
            r"\\.\Volume{0a1b2c3d-0000-4e5f-8a9b-0123456789ab}\",
            r"\\?\Volume{0a1b2c3d-0000-4e5f-8a9b-0123456789}\",
            r"\\?\Volume{0a1b2c3d-0000-4e5f-8a9b-0123456789ag}\",
            r"C:\",
            r"\\.\PhysicalDrive0",
        ] {
            let body = VolumeScanBody {
                volume: volume.into(),
                ..good.clone()
            };
            assert!(!body.is_well_formed(), "{volume}");
        }
        assert!(!VolumeScanBody {
            app_pid: 0,
            ..good
        }
        .is_well_formed());
    }

    #[test]
    fn digests_are_lowercase_hex_of_the_right_length() {
        assert!(is_digest(&"a".repeat(64)));
        assert!(!is_digest(&"A".repeat(64)));
        assert!(!is_digest(&"a".repeat(63)));
    }
}
