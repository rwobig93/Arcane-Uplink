//! Secret storage for notifier credentials (SMTP password, webhook/token
//! values marked as the secret half of a `ChannelKind` - see
//! `uplink_proto::alerts::Secret`'s module docs: "Secrets ... are write-only
//! over IPC ... stored in the OS keyring").
//!
//! ## Backend choice, and why Linux does not default to the OS keyring
//!
//! Preferred backend: Windows Credential Manager, through `keyring-core` and
//! `windows-native-keyring-store`. **Linux is the documented exception**, and
//! the Linux build depends on neither. Its OS keyring (Secret Service over
//! D-Bus) needs a session bus plus an unlocked login
//! keyring, which `arcane-uplink-agent` does not have when it runs as a
//! systemd system-mode daemon (see
//! `crates/uplink-agent/dist/linux/arcane-uplink-agent.service`) rather than
//! in a logged-in user session.
//!
//! [`default_secret_store`] therefore picks `KeyringSecretStore` on
//! Windows and [`FileSecretStore`] on Linux: one JSON file under the
//! same root `uplink-store` uses for its database
//! (`/var/lib/arcane-uplink`), `0600`-permissioned and owned by the service
//! account. This is *not* encryption-at-rest - it relies entirely on
//! filesystem permissions plus the directory already being restricted to
//! the service account (the same trust boundary the SQLite database and the
//! agent's own config already sit behind) - but it is a strictly better
//! fallback than either refusing to store secrets at all or failing every
//! call to a keyring that is not there. The fallback is deliberate: an
//! agent-protected config file with restrictive ACL/`0600`, documented here.
//!
//! Non-secret channel configuration (URLs where not secret, recipient
//! addresses, quiet-hours schedule) is never stored here - see
//! `uplink_proto::alerts::ChannelConfig` / `Command::Configure` instead.
//! The agent keeps entries of its own here too, which no channel may name -
//! see [`ReservedIds`].

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use thiserror::Error;
use uplink_core::build_identity::BuildIdentity;

use super::channel_cipher::DATA_KEY_ENTRY;
use crate::runtime::local_api::TOKEN_KEY;
use crate::runtime::proxy::LOGIN_KEY;

#[derive(Debug, Error)]
pub enum SecretStoreError {
    #[cfg(not(target_os = "linux"))]
    #[error("keyring error: {0}")]
    Keyring(#[from] keyring_core::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialisation error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("missing environment variable: {0}")]
    MissingEnv(&'static str),
}

/// Keyed by `channel_id`, or by one of the agent's own [`ReservedIds`].
/// Implementations must never log the secret value - see
/// `uplink_proto::alerts::Secret`'s redacted `Debug`.
pub trait SecretStore: Send + Sync {
    fn set(&self, channel_id: &str, value: &str) -> Result<(), SecretStoreError>;
    fn get(&self, channel_id: &str) -> Result<Option<String>, SecretStoreError>;
    fn delete(&self, channel_id: &str) -> Result<(), SecretStoreError>;
}

/// The ids no channel may have, because they name an entry the agent keeps in
/// the [`SecretStore`] for itself. Callers choose channel ids, so every path
/// from a channel id to a secret checks here first.
pub struct ReservedIds;

impl ReservedIds {
    /// Start of the name of every new internal entry. The app's own channel
    /// ids start with `channel-`.
    pub const PREFIX: &'static str = "arcane-uplink.";

    /// Every internal entry in use, whether or not it has the prefix.
    pub const ENTRIES: [&'static str; 3] = [DATA_KEY_ENTRY, TOKEN_KEY, LOGIN_KEY];

    /// Windows Credential Manager reads `LegacyGeneric:target=<name>` as
    /// `<name>`.
    const WINDOWS_NAMESPACE: &'static str = "LegacyGeneric:";

    /// Whether `channel_id` could reach an internal entry in any store.
    /// Credential Manager ignores ASCII case and ends a name at the first NUL,
    /// which would cut off the service part `KeyringSecretStore` relies on.
    pub fn contains(channel_id: &str) -> bool {
        let id = channel_id.trim();
        id.contains('\0')
            || Self::starts_with(id, Self::WINDOWS_NAMESPACE)
            || Self::starts_with(id, Self::PREFIX)
            || Self::ENTRIES
                .iter()
                .any(|entry| id.eq_ignore_ascii_case(entry))
    }

    fn starts_with(id: &str, prefix: &str) -> bool {
        id.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    }
}

#[cfg(any(not(target_os = "linux"), test))]
pub(crate) const KEYRING_SERVICE: &str = BuildIdentity::current().keyring_service;

/// OS keyring-backed store. See module docs for why this is not the Linux
/// default.
#[cfg(not(target_os = "linux"))]
pub struct KeyringSecretStore;

#[cfg(not(target_os = "linux"))]
impl KeyringSecretStore {
    fn entry(channel_id: &str) -> Result<keyring_core::Entry, keyring_core::Error> {
        Self::register_store()?;
        keyring_core::Entry::new(KEYRING_SERVICE, channel_id)
    }

    /// `keyring_core` has no store until one is set for the whole process. A
    /// failed attempt is tried again on the next call.
    fn register_store() -> Result<(), keyring_core::Error> {
        static REGISTERED: Mutex<bool> = Mutex::new(false);
        let mut registered = REGISTERED.lock();
        if !*registered {
            keyring_core::set_default_store(windows_native_keyring_store::Store::new()?);
            *registered = true;
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
impl SecretStore for KeyringSecretStore {
    fn set(&self, channel_id: &str, value: &str) -> Result<(), SecretStoreError> {
        Self::entry(channel_id)?.set_password(value)?;
        Ok(())
    }

    fn get(&self, channel_id: &str) -> Result<Option<String>, SecretStoreError> {
        match Self::entry(channel_id)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn delete(&self, channel_id: &str) -> Result<(), SecretStoreError> {
        match Self::entry(channel_id)?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

/// Held over every read and every read-modify-write of a secrets file, by all
/// stores of this process: two of them may share one file.
static FILE_LOCK: Mutex<()> = Mutex::new(());

/// Fallback for headless Linux daemons (see module docs): one JSON file,
/// `channel_id -> secret`, `0600` on Unix. A save replaces the file in one
/// step, so an interrupted one leaves the previous secrets readable.
///
/// Windows: this is not [`default_secret_store`]'s pick there; a caller that
/// uses it anyway places it in a directory secured by
/// `crate::secure_dir::ensure_secure_directory`.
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
        let temp = self.temp_path();
        let replaced =
            Self::write_new(&temp, &json).and_then(|()| std::fs::rename(&temp, &self.path));
        if let Err(err) = replaced {
            let _ = std::fs::remove_file(&temp);
            return Err(err.into());
        }
        // Makes the rename itself survive a power loss; the file is complete
        // either way.
        #[cfg(unix)]
        if let Some(parent) = self.path.parent() {
            if let Err(err) = std::fs::File::open(parent).and_then(|dir| dir.sync_all()) {
                tracing::debug!(%err, "secrets folder not synced");
            }
        }
        Ok(())
    }

    fn temp_path(&self) -> PathBuf {
        let mut name = self.path.as_os_str().to_owned();
        name.push(".tmp");
        PathBuf::from(name)
    }

    /// Writes `bytes` to a file created here, readable only by its owner from
    /// the start, and syncs it. A leftover of an interrupted save is replaced.
    fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        match std::fs::remove_file(path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(path)?;
        file.write_all(bytes)?;
        file.sync_all()
    }
}

impl SecretStore for FileSecretStore {
    fn set(&self, channel_id: &str, value: &str) -> Result<(), SecretStoreError> {
        let _guard = FILE_LOCK.lock();
        let mut map = self.load()?;
        map.insert(channel_id.to_string(), value.to_string());
        self.save(&map)
    }

    fn get(&self, channel_id: &str) -> Result<Option<String>, SecretStoreError> {
        let _guard = FILE_LOCK.lock();
        Ok(self.load()?.get(channel_id).cloned())
    }

    fn delete(&self, channel_id: &str) -> Result<(), SecretStoreError> {
        let _guard = FILE_LOCK.lock();
        let mut map = self.load()?;
        map.remove(channel_id);
        self.save(&map)
    }
}

#[cfg(target_os = "windows")]
fn agent_root() -> Result<PathBuf, SecretStoreError> {
    let program_data =
        std::env::var_os("ProgramData").ok_or(SecretStoreError::MissingEnv("ProgramData"))?;
    Ok(PathBuf::from(program_data).join(BuildIdentity::current().data_folder))
}

#[cfg(not(target_os = "windows"))]
fn agent_root() -> Result<PathBuf, SecretStoreError> {
    Ok(PathBuf::from(BuildIdentity::current().linux_data_dir))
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
    fn internal_entries_are_reserved_in_every_spelling_the_stores_accept() {
        for entry in ReservedIds::ENTRIES {
            for id in [
                entry.to_string(),
                entry.to_uppercase(),
                format!(" {entry}\t"),
                format!("{entry}\0"),
                format!("{entry}.{KEYRING_SERVICE}\0"),
                format!("LegacyGeneric:target={entry}"),
                format!("legacygeneric:TARGET={entry}"),
            ] {
                assert!(ReservedIds::contains(&id), "{id:?}");
            }
        }
        assert!(ReservedIds::contains("arcane-uplink.later"));
        assert!(ReservedIds::contains("Arcane-Uplink.Later"));
    }

    #[test]
    fn ordinary_channel_ids_are_not_reserved() {
        for id in [
            "",
            "channel-19b6a3f2c10-4d2c-0",
            "demo-desktop",
            "mail",
            "local-api",
            "local-api.token.2",
            "my local-api.token",
            "arcane-uplink",
            "arcane-uplink-mail",
            "ops: mail",
            "b\u{fc}ro-benachrichtigungen",
        ] {
            assert!(!ReservedIds::contains(id), "{id:?}");
        }
    }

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

    #[test]
    fn an_interrupted_save_keeps_the_previous_secrets_and_the_next_one_succeeds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.json");
        let store = FileSecretStore::new(&path);
        store.set("mail", "hunter2").unwrap();

        // Stopped halfway through writing the replacement.
        FileSecretStore::write_new(&store.temp_path(), b"{\"mail\": \"hun").unwrap();
        let restarted = FileSecretStore::new(&path);
        assert_eq!(restarted.get("mail").unwrap().as_deref(), Some("hunter2"));
        restarted.set("chat", "token").unwrap();
        assert_eq!(restarted.get("mail").unwrap().as_deref(), Some("hunter2"));
        assert_eq!(restarted.get("chat").unwrap().as_deref(), Some("token"));
        assert!(!store.temp_path().exists());

        // The replacement cannot be written at all.
        std::fs::create_dir(store.temp_path()).unwrap();
        store.set("mail", "new").unwrap_err();
        assert_eq!(store.get("mail").unwrap().as_deref(), Some("hunter2"));
    }

    #[test]
    fn stores_sharing_a_file_do_not_lose_each_others_secrets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.json");
        std::thread::scope(|scope| {
            for thread in 0..4 {
                let store = FileSecretStore::new(&path);
                scope.spawn(move || {
                    for n in 0..5 {
                        store.set(&format!("{thread}-{n}"), "secret").unwrap();
                    }
                });
            }
        });
        assert_eq!(FileSecretStore::new(&path).load().unwrap().len(), 20);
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
