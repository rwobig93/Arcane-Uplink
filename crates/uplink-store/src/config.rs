//! Database location resolution and tunables. Callers pick a [`StoreMode`]
//! (agent vs degraded) and get back a [`StoreConfig`] pointing at the
//! correct on-disk location for that mode - the crate never hardcodes one
//! root.

use std::path::PathBuf;
use std::time::Duration;

use uplink_core::build_identity::BuildIdentity;

use crate::error::StoreError;

/// Whether the store is being opened by the privileged agent (which owns a
/// shared, machine-wide location) or by the unprivileged degraded-mode UI
/// (which gets its own per-user location instead).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreMode {
    /// `ProgramData\ArcaneUplink` on Windows, `/var/lib/arcane-uplink` on
    /// Linux; a development build has folders of its own, see
    /// [`BuildIdentity`]. Requires the caller to already have write access to
    /// that location (the agent runs elevated/as a service).
    Agent,
    /// An OS-appropriate per-user data directory (via the `directories`
    /// crate), used when no agent is reachable.
    Degraded,
}

/// Resolved configuration for [`crate::Store::open`]: where the database
/// file lives, retention windows, the size cap, and reader pool sizing.
///
/// Defaults are the retention windows: 24h
/// raw samples, 30d 1-minute rollups, 1y 1-hour rollups.
#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub db_path: PathBuf,
    pub raw_retention: Duration,
    pub rollup_1m_retention: Duration,
    pub rollup_1h_retention: Duration,
    /// Cap on live data (pages in use) enforced by the retention job after
    /// normal time-based retention runs. Default 4 GiB.
    pub max_db_size_bytes: u64,
    /// Number of pooled read-only reader connections.
    pub reader_pool_size: u32,
    /// Writer batching policy (max rows per transaction / max latency
    /// before a partial batch is flushed). Default:
    /// 500 rows or 1 second, whichever comes first.
    pub writer_batch: crate::writer::BatchConfig,
}

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

impl StoreConfig {
    /// Resolves the database path for `mode`, filling in every other field
    /// with the documented defaults. Callers that need non-default
    /// retention/size/pool settings can adjust the returned struct's fields
    /// directly (they are all `pub`).
    /// Resolving a documented location also secures it: see
    /// [`Self::ensure_data_directory`].
    pub fn resolve(mode: StoreMode) -> Result<Self, StoreError> {
        let db_path = match mode {
            StoreMode::Agent => Self::agent_root()?.join("store.db"),
            StoreMode::Degraded => Self::degraded_root()?.join("store.db"),
        };
        let config = Self {
            db_path,
            raw_retention: Duration::from_secs(DAY),
            rollup_1m_retention: Duration::from_secs(30 * DAY),
            rollup_1h_retention: Duration::from_secs(365 * DAY),
            max_db_size_bytes: 4 * 1024 * 1024 * 1024,
            reader_pool_size: 4,
            writer_batch: crate::writer::BatchConfig::default(),
        };
        config.ensure_data_directory()?;
        Ok(config)
    }

    /// Builds a config rooted at an arbitrary path (used by tests and by
    /// callers embedding the store somewhere other than the two documented
    /// system locations, e.g. a temp directory in integration tests).
    pub fn at_path(db_path: impl Into<PathBuf>) -> Self {
        Self {
            db_path: db_path.into(),
            raw_retention: Duration::from_secs(DAY),
            rollup_1m_retention: Duration::from_secs(30 * DAY),
            rollup_1h_retention: Duration::from_secs(365 * DAY),
            max_db_size_bytes: 4 * 1024 * 1024 * 1024,
            reader_pool_size: 4,
            writer_batch: crate::writer::BatchConfig::default(),
        }
    }

    /// Creates the database's parent directory, readable only by its owner.
    ///
    /// Unix: mode `0700`, and an existing directory with looser bits is
    /// tightened (review finding M1/F5 - `/var/lib/arcane-uplink` was `0750`,
    /// so every member of group `arcane-uplink`, i.e. every UI user, could
    /// read the database file directly and bypass the IPC tier check). The
    /// packaged systemd unit must match with `UMask=0077`.
    ///
    /// Windows: intentionally a no-op. The agent secures `ProgramData` through
    /// `uplink_agent::secure_dir::ensure_secure_directory`, which owns owner,
    /// reparse-point and protected-DACL handling; creating the directory here
    /// first would hand it an untrusted, caller-owned directory to quarantine.
    pub fn ensure_data_directory(&self) -> Result<(), StoreError> {
        let Some(parent) = self.db_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Ok(());
        };
        Self::create_owner_only(parent)
    }

    #[cfg(unix)]
    fn create_owner_only(parent: &std::path::Path) -> Result<(), StoreError> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        const OWNER_ONLY: u32 = 0o700;
        if !parent.exists() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(OWNER_ONLY)
                .create(parent)?;
        }
        // One descriptor for the check and the change, so both see the same
        // directory. A link is followed: the data directory may be relocated.
        let dir = std::fs::File::open(parent)?;
        let mut permissions = dir.metadata()?.permissions();
        if permissions.mode() & 0o777 != OWNER_ONLY {
            permissions.set_mode(OWNER_ONLY);
            dir.set_permissions(permissions)?;
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn create_owner_only(_parent: &std::path::Path) -> Result<(), StoreError> {
        Ok(())
    }

    #[cfg(target_os = "windows")]
    fn agent_root() -> Result<PathBuf, StoreError> {
        let program_data =
            std::env::var_os("ProgramData").ok_or(StoreError::MissingEnv("ProgramData"))?;
        Ok(PathBuf::from(program_data).join(BuildIdentity::current().data_folder))
    }

    #[cfg(not(target_os = "windows"))]
    fn agent_root() -> Result<PathBuf, StoreError> {
        Ok(PathBuf::from(BuildIdentity::current().linux_data_dir))
    }

    fn degraded_root() -> Result<PathBuf, StoreError> {
        Self::user_root(BuildIdentity::current())
    }

    fn user_root(identity: &BuildIdentity) -> Result<PathBuf, StoreError> {
        let dirs = directories::ProjectDirs::from("dev", "ArcaneUplink", identity.data_folder)
            .ok_or(StoreError::NoUserDataDirectory)?;
        Ok(dirs.data_dir().to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degraded_mode_resolves_to_a_per_user_directory() {
        let config = StoreConfig::resolve(StoreMode::Degraded).expect("resolve degraded config");
        assert!(config.db_path.ends_with("store.db"));
        // Per-user directories always live under the current user's home /
        // profile, never under the shared agent roots.
        assert!(!config.db_path.starts_with("/var/lib/arcane-uplink"));
    }

    #[test]
    fn only_an_installed_build_uses_the_installed_data_folders() {
        let installed = BuildIdentity::INSTALLED;
        let agent = StoreConfig::agent_root().expect("machine-wide folder");
        let installed_agent = if cfg!(windows) {
            agent.with_file_name(installed.data_folder)
        } else {
            PathBuf::from(installed.linux_data_dir)
        };
        let user = StoreConfig::degraded_root().expect("per-user folder");
        let installed_user = StoreConfig::user_root(&installed).expect("per-user folder");

        let is_dev = BuildIdentity::current().is_dev();
        assert_eq!(agent != installed_agent, is_dev, "{}", agent.display());
        assert_eq!(user != installed_user, is_dev, "{}", user.display());
    }

    /// Unix only: on Windows the directory ACL - not a mode - is the control,
    /// and `uplink_agent::secure_dir` owns it (see `ensure_data_directory`).
    #[cfg(unix)]
    #[test]
    fn the_data_directory_is_created_owner_only_and_a_loose_one_is_tightened() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("agent-root");
        let config = StoreConfig::at_path(root.join("store.db"));

        config
            .ensure_data_directory()
            .expect("create data directory");
        let mode = |path: &std::path::Path| {
            std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&root), 0o700, "a fresh data directory is owner-only");

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o750))
            .expect("loosen permissions");
        config.ensure_data_directory().expect("re-secure");
        assert_eq!(
            mode(&root),
            0o700,
            "group-readable permissions must be tightened: group members could otherwise read \
             the database directly and bypass the IPC tier check"
        );
    }

    #[test]
    fn defaults_match_documented_retention_windows() {
        let config = StoreConfig::at_path("unused.db");
        assert_eq!(config.raw_retention, Duration::from_secs(DAY));
        assert_eq!(config.rollup_1m_retention, Duration::from_secs(30 * DAY));
        assert_eq!(config.rollup_1h_retention, Duration::from_secs(365 * DAY));
    }
}
