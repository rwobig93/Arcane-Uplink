//! Stable application identity. Collectors across every pillar (resources,
//! installs, network, reachability) emit the same [`AppIdentity`] for the
//! same underlying app so data can be joined and, later, keyed on for
//! enforcement actions (see [`crate::action`]).

use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

use crate::time::Timestamp;

/// Executable path of the shared identity for processes whose image could
/// not be read. Every such process maps to this one identity instead of one
/// identity per pid.
pub const UNKNOWN_PROCESS_EXE: &str = "unresolved";

/// [`AppIdentity::derive_id`] of [`UNKNOWN_PROCESS_EXE`]. Store migrations
/// write this literal, so it must never change.
pub const UNKNOWN_PROCESS_ID: &str = "app-6fd57f9b19c62093";

/// Display name of the shared unknown-process identity.
pub const UNKNOWN_PROCESS_NAME: &str = "Unknown process";

/// Uniquely identifies a running or previously observed OS process instance.
/// `start_time` disambiguates PID re-use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProcessKey {
    pub pid: u32,
    /// Process start time, used to disambiguate PID re-use. Represented as a
    /// platform-reported tick count (Windows `CreateTime` / Linux
    /// `/proc/[pid]/stat` `starttime`) rather than [`Timestamp`], since the
    /// precision and epoch differ per OS and callers only need it for
    /// equality/ordering, not wall-clock display.
    pub start_time_ticks: u64,
}

/// A stable, deterministic identity for an application/service, independent
/// of any single process instance. Collectors derive `id` from normalized,
/// slow-changing attributes (executable path plus service/unit name when
/// present) so the same app is recognised across restarts and re-launches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppIdentity {
    /// Deterministic identifier derived by [`AppIdentity::derive_id`]. Stable
    /// across process restarts as long as the inputs are unchanged.
    pub id: String,
    pub exe_path: String,
    pub file_hash: Option<String>,
    pub signer: Option<String>,
    pub windows_service: Option<String>,
    pub systemd_unit: Option<String>,
    pub cgroup_path: Option<String>,
    pub first_seen: Timestamp,
    pub last_seen: Timestamp,
}

impl AppIdentity {
    /// Builds a new [`AppIdentity`], deriving [`AppIdentity::id`] from the
    /// normalized `exe_path` and optional service/unit name. `first_seen` and
    /// `last_seen` are both set to `seen_at`; callers update `last_seen` on
    /// subsequent sightings.
    pub fn new(
        exe_path: impl Into<String>,
        windows_service: Option<String>,
        systemd_unit: Option<String>,
        seen_at: Timestamp,
    ) -> Self {
        let exe_path = exe_path.into();
        let id = Self::derive_id(
            &exe_path,
            windows_service.as_deref(),
            systemd_unit.as_deref(),
        );
        Self {
            id,
            exe_path,
            file_hash: None,
            signer: None,
            windows_service,
            systemd_unit,
            cgroup_path: None,
            first_seen: seen_at,
            last_seen: seen_at,
        }
    }

    /// Deterministically derives a stable id from a normalized executable
    /// path and optional service/unit name. Same inputs always produce the
    /// same id (uses a fixed-key hash, not a randomized one) so the id is
    /// stable across process restarts, agent restarts and OS reboots.
    pub fn derive_id(
        exe_path: &str,
        windows_service: Option<&str>,
        systemd_unit: Option<&str>,
    ) -> String {
        let normalized_path = exe_path.trim().to_ascii_lowercase().replace('\\', "/");
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        normalized_path.hash(&mut hasher);
        windows_service
            .map(|s| s.trim().to_ascii_lowercase())
            .hash(&mut hasher);
        systemd_unit
            .map(|s| s.trim().to_ascii_lowercase())
            .hash(&mut hasher);
        format!("app-{:016x}", hasher.finish())
    }

    /// The shared identity for processes whose image could not be read.
    pub fn unknown(seen_at: Timestamp) -> Self {
        let mut identity = Self::new(UNKNOWN_PROCESS_EXE, None, None, seen_at);
        identity.id = UNKNOWN_PROCESS_ID.to_string();
        identity
    }

    /// `true` for [`UNKNOWN_PROCESS_ID`].
    pub fn is_unknown_id(id: &str) -> bool {
        id == UNKNOWN_PROCESS_ID
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_id_is_deterministic() {
        let a = AppIdentity::derive_id(r"C:\Program Files\App\app.exe", None, None);
        let b = AppIdentity::derive_id(r"c:\program files\app\app.exe", None, None);
        assert_eq!(
            a, b,
            "path normalization should make casing/slashes irrelevant"
        );
    }

    #[test]
    fn derive_id_differs_by_service_name() {
        let a = AppIdentity::derive_id("/usr/bin/app", None, Some("app.service"));
        let b = AppIdentity::derive_id("/usr/bin/app", None, Some("other.service"));
        assert_ne!(a, b);
    }

    #[test]
    fn the_unknown_process_id_is_derived_from_its_exe_path() {
        assert_eq!(
            AppIdentity::derive_id(UNKNOWN_PROCESS_EXE, None, None),
            UNKNOWN_PROCESS_ID
        );
        let unknown = AppIdentity::unknown(crate::time::now());
        assert_eq!(unknown.id, UNKNOWN_PROCESS_ID);
        assert_eq!(unknown.exe_path, UNKNOWN_PROCESS_EXE);
        assert!(AppIdentity::is_unknown_id(&unknown.id));
    }

    #[test]
    fn new_sets_first_and_last_seen_equal() {
        let now = crate::time::now();
        let identity = AppIdentity::new("/usr/bin/app", None, None, now);
        assert_eq!(identity.first_seen, identity.last_seen);
    }
}
