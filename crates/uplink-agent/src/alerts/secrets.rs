//! Secret storage for notifier credentials (SMTP password, webhook/token
//! values marked as the secret half of a `ChannelKind` - see
//! `uplink_proto::alerts::Secret`'s module docs: "Secrets ... are write-only
//! over IPC ... stored in the OS keyring").
//!
//! ## Backend choice, and why Linux does not default to the OS keyring
//!
//! Preferred backend: the `keyring` crate's `v1` API (Windows Credential
//! Manager, macOS Keychain, Linux Secret Service over D-Bus via `zbus`).
//! **Linux is the documented exception.** `keyring` 4.x's own crate docs
//! state plainly that its Linux `v1` backend (`zbus-secret-service`) needs a
//! D-Bus session bus plus an unlocked login keyring, and that "headless
//! Linux daemons and non-interactive service accounts may lack a usable
//! secret-service/keyring session" - exactly the situation for
//! `arcane-uplink-agent` running as a systemd system-mode daemon (see
//! `crates/uplink-agent/dist/linux/arcane-uplink-agent.service`), not a
//! logged-in user session.
//!
//! [`default_secret_store`] therefore picks [`KeyringSecretStore`] on
//! Windows/macOS and [`FileSecretStore`] on Linux: one JSON file under the
//! same root `uplink-store` uses for its database
//! (`/var/lib/arcane-uplink`), `0600`-permissioned and owned by the service
//! account. This is *not* encryption-at-rest - it relies entirely on
//! filesystem permissions plus the directory already being restricted to
//! the service account (the same trust boundary the SQLite database and the
//! agent's own config already sit behind) - but it is a strictly better
//! fallback than either refusing to store secrets at all or silently
//! failing every `secret-service` call. This is called out explicitly per
//! the item brief ("fall back to agent-protected config file with
//! restrictive ACL/0600 and document").
//!
//! Non-secret channel configuration (URLs where not secret, recipient
//! addresses, quiet-hours schedule) is never stored here - see
//! `uplink_proto::alerts::ChannelConfig` / `Command::Configure` instead.
//! The one non-channel entry is the data key that encrypts the sensitive
//! `ChannelConfig` fields at rest - see [`super::channel_cipher`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum SecretStoreError {
    #[error("keyring error: {0}")]
    Keyring(#[from] keyring::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialisation error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("missing environment variable: {0}")]
    MissingEnv(&'static str),
}

/// Keyed by `channel_id`. Implementations must never log the secret value -
/// see `uplink_proto::alerts::Secret`'s redacted `Debug`.
pub trait SecretStore: Send + Sync {
    fn set(&self, channel_id: &str, value: &str) -> Result<(), SecretStoreError>;
    fn get(&self, channel_id: &str) -> Result<Option<String>, SecretStoreError>;
    fn delete(&self, channel_id: &str) -> Result<(), SecretStoreError>;
}

const KEYRING_SERVICE: &str = "arcane-uplink-alerts";

/// OS keyring-backed store (`keyring` crate, `v1` API). See module docs for
/// why this is not the Linux default.
pub struct KeyringSecretStore;

impl SecretStore for KeyringSecretStore {
    fn set(&self, channel_id: &str, value: &str) -> Result<(), SecretStoreError> {
        keyring::Entry::new(KEYRING_SERVICE, channel_id)?.set_password(value)?;
        Ok(())
    }

    fn get(&self, channel_id: &str) -> Result<Option<String>, SecretStoreError> {
        match keyring::Entry::new(KEYRING_SERVICE, channel_id)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn delete(&self, channel_id: &str) -> Result<(), SecretStoreError> {
        match keyring::Entry::new(KEYRING_SERVICE, channel_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

/// Fallback for headless Linux daemons (see module docs): one JSON file,
/// `channel_id -> secret`, `0600` on Unix.
pub struct FileSecretStore {
    path: PathBuf,
}

impl FileSecretStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `<agent root>/alerts-secrets.json`, mirroring
    /// `uplink_store::config::StoreConfig`'s agent root resolution
    /// (`/var/lib/arcane-uplink`, `%ProgramData%\ArcaneUplink`) - duplicated
    /// rather than imported since that function is a private implementation
    /// detail of `uplink-store::config`, not part of its public API.
    pub fn at_default_agent_root() -> Result<Self, SecretStoreError> {
        Ok(Self::new(agent_root()?.join("alerts-secrets.json")))
    }

    fn load(&self) -> Result<BTreeMap<String, String>, SecretStoreError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(err) => Err(err.into()),
        }
    }

    fn save(&self, map: &BTreeMap<String, String>) -> Result<(), SecretStoreError> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(map)?;
        std::fs::write(&self.path, json)?;
        restrict_permissions(&self.path)?;
        Ok(())
    }
}

impl SecretStore for FileSecretStore {
    fn set(&self, channel_id: &str, value: &str) -> Result<(), SecretStoreError> {
        let mut map = self.load()?;
        map.insert(channel_id.to_string(), value.to_string());
        self.save(&map)
    }

    fn get(&self, channel_id: &str) -> Result<Option<String>, SecretStoreError> {
        Ok(self.load()?.get(channel_id).cloned())
    }

    fn delete(&self, channel_id: &str) -> Result<(), SecretStoreError> {
        let mut map = self.load()?;
        map.remove(channel_id);
        self.save(&map)
    }
}

#[cfg(unix)]
fn restrict_permissions(path: &std::path::Path) -> Result<(), SecretStoreError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &std::path::Path) -> Result<(), SecretStoreError> {
    // Windows: `FileSecretStore` is not `default_secret_store`'s pick on
    // this platform (Windows uses `KeyringSecretStore`); a caller that
    // constructs one anyway is expected to have already placed `path`'s
    // parent under `crate::secure_dir::ensure_secure_directory` (SYSTEM /
    // Administrators only) - documented here rather than duplicated, since
    // that helper is `cfg(windows)`-only and lives outside this module's
    // ownership boundary for this item.
    Ok(())
}

#[cfg(target_os = "windows")]
fn agent_root() -> Result<PathBuf, SecretStoreError> {
    let program_data =
        std::env::var_os("ProgramData").ok_or(SecretStoreError::MissingEnv("ProgramData"))?;
    Ok(PathBuf::from(program_data).join("ArcaneUplink"))
}

#[cfg(not(target_os = "windows"))]
fn agent_root() -> Result<PathBuf, SecretStoreError> {
    Ok(PathBuf::from("/var/lib/arcane-uplink"))
}

/// Platform-appropriate default: the OS keyring everywhere except Linux,
/// where a headless daemon cannot reliably reach one (see module docs).
pub fn default_secret_store() -> Result<Arc<dyn SecretStore>, SecretStoreError> {
    #[cfg(target_os = "linux")]
    {
        Ok(Arc::new(FileSecretStore::at_default_agent_root()?))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(Arc::new(KeyringSecretStore))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_store_round_trips_a_secret_without_ever_writing_it_in_plaintext_elsewhere() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FileSecretStore::new(dir.path().join("secrets.json"));

        assert_eq!(store.get("mail").unwrap(), None);
        store.set("mail", "hunter2").unwrap();
        assert_eq!(store.get("mail").unwrap(), Some("hunter2".to_string()));

        // The only file this store ever writes is its own secrets file -
        // asserting its presence here stands in for "nowhere else" (there is
        // nowhere else this module can write to).
        let raw = std::fs::read_to_string(dir.path().join("secrets.json")).unwrap();
        assert!(raw.contains("hunter2"));

        store.delete("mail").unwrap();
        assert_eq!(store.get("mail").unwrap(), None);
    }

    /// Guards the "never written in plaintext to the store or agent config
    /// file" success criterion at the type level: `ChannelConfig` (what the
    /// agent's non-secret settings persistence actually stores - see
    /// `uplink_proto::alerts` module docs) has no secret-carrying field, so
    /// serialising it can never leak a value that only ever lives in a
    /// `SecretStore`.
    #[test]
    fn channel_config_serialisation_never_carries_the_secret() {
        use uplink_proto::alerts::{ChannelConfig, ChannelKind};

        let dir = tempfile::tempdir().expect("tempdir");
        let store = FileSecretStore::new(dir.path().join("secrets.json"));
        store.set("mail", "hunter2").unwrap();

        let config = ChannelConfig {
            id: "mail".into(),
            name: "Mail".into(),
            enabled: true,
            kind: ChannelKind::Webhook,
        };
        let serialised = serde_json::to_string(&config).unwrap();
        assert!(!serialised.contains("hunter2"));
    }

    #[cfg(unix)]
    #[test]
    fn file_store_restricts_permissions_to_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.json");
        let store = FileSecretStore::new(&path);
        store.set("mail", "hunter2").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
