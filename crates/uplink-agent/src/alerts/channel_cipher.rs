//! [`ChannelFieldCipher`]: the channel fields the settings API withholds at `Read`
//! tier (ntfy topic, ntfy/Gotify server URL, SMTP username) are encrypted at
//! rest in the settings store (review residual M1).
//!
//! - XChaCha20-Poly1305 (`chacha20poly1305`), a random 192-bit nonce per
//!   write, and the channel id plus field name as associated data, so a value
//!   cannot be moved to another channel or field.
//! - Envelope: `enc:v1:<base64(nonce || ciphertext || tag)>` in place of the
//!   plaintext, so the stored `ChannelConfig` keeps its shape. A non-empty
//!   value without the prefix was written by an older build: it is accepted
//!   once and re-encrypted straight away.
//! - Data key: 256 random bits generated on first use and held in the
//!   [`SecretStore`] under [`DATA_KEY_ENTRY`] (OS keyring on Windows/macOS,
//!   the `0600` secrets file on Linux). Never logged, never sent over IPC,
//!   zeroised on drop.
//! - Fail closed: a missing or corrupt key, a store error or a failed
//!   authentication leaves the channel unusable with the reason, and plaintext
//!   is never substituted. A key is only generated while no stored ciphertext
//!   would be orphaned by it.
//!
//! On Linux the key file shares the database's trust boundary: this protects
//! a copied database or backup, not a compromised service account.

use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chacha20poly1305::aead::{Aead, Generate, Payload};
use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305, XNonce};
use parking_lot::Mutex;
use thiserror::Error;
use uplink_proto::alerts::{ChannelConfig, ChannelKind};
use zeroize::{Zeroize, Zeroizing};

use super::secrets::{ReservedIds, SecretStore};

/// The [`SecretStore`] entry holding the data key; one of [`ReservedIds`].
pub const DATA_KEY_ENTRY: &str = "arcane-uplink.channel-fields.key";

const ENVELOPE_PREFIX: &str = "enc:v1:";
const AAD_DOMAIN: &[u8] = b"arcane-uplink/alerts/channel-field/v1";
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;

/// Why a channel cannot be used, or its encrypted fields cannot be read or
/// written. Carries no field value.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FieldCipherError {
    #[error("the channel field key is missing but encrypted fields are stored")]
    KeyMissing,
    #[error("the channel field key is corrupt")]
    KeyCorrupt,
    #[error("the channel field key is unavailable: {0}")]
    KeyUnavailable(String),
    #[error("storing a new channel field key failed: {0}")]
    KeyNotStored(String),
    #[error("the stored {0} is not a valid encrypted value")]
    Malformed(&'static str),
    #[error("the stored {0} failed authentication (another key, channel or field)")]
    Tampered(&'static str),
    #[error("encrypting the {0} failed")]
    Encrypt(&'static str),
    #[error("its id is reserved for the agent; delete this channel and add it again")]
    ReservedId,
}

/// A stored channel that cannot be used. `sealed` is kept verbatim
/// on every save, so no ciphertext is lost or re-keyed behind the user's back.
/// No `Debug`: a legacy `sealed` value can still be plaintext.
#[derive(Clone)]
pub struct UnreadableChannel {
    pub sealed: ChannelConfig,
    pub error: FieldCipherError,
}

impl UnreadableChannel {
    /// Whether a new data key would orphan this channel's ciphertext. One with
    /// a reserved id is never opened again, so it holds up no other channel.
    fn needs_current_key(&self) -> bool {
        self.error != FieldCipherError::ReservedId
    }
}

/// The stored channel list after [`ChannelFieldCipher::open_all`].
pub struct OpenedChannels {
    pub open: Vec<ChannelConfig>,
    pub unreadable: Vec<UnreadableChannel>,
    /// Plaintext from an older build was opened and the key is ready, so the
    /// list should be saved again now.
    pub needs_reseal: bool,
}

enum DataKey {
    Ready(XChaCha20Poly1305),
    Absent,
    Unusable(FieldCipherError),
}

/// Encrypts and decrypts the sensitive channel fields at the settings-store
/// boundary.
pub struct ChannelFieldCipher {
    secrets: Arc<dyn SecretStore>,
    key: Mutex<DataKey>,
}

impl ChannelFieldCipher {
    /// Reads the data key from `secrets`; it is created later, on first use.
    pub fn load(secrets: Arc<dyn SecretStore>) -> Self {
        let key = match secrets.get(DATA_KEY_ENTRY) {
            Ok(Some(encoded)) => {
                let encoded = Zeroizing::new(encoded);
                let bytes = Zeroizing::new(STANDARD.decode(encoded.as_bytes()).unwrap_or_default());
                XChaCha20Poly1305::new_from_slice(&bytes).map_or(
                    DataKey::Unusable(FieldCipherError::KeyCorrupt),
                    DataKey::Ready,
                )
            }
            Ok(None) => DataKey::Absent,
            Err(err) => DataKey::Unusable(FieldCipherError::KeyUnavailable(err.to_string())),
        };
        Self {
            secrets,
            key: Mutex::new(key),
        }
    }

    /// Opens every stored channel except those with a reserved id. A legacy
    /// plaintext channel that cannot be re-encrypted is unreadable too.
    pub fn open_all(&self, stored: Vec<ChannelConfig>) -> OpenedChannels {
        let results: Vec<_> = stored
            .into_iter()
            .map(|config| {
                let result = match ReservedIds::contains(&config.id) {
                    true => Err(FieldCipherError::ReservedId),
                    false => self.open(&config),
                };
                (config, result)
            })
            .collect();
        let has_legacy = results
            .iter()
            .any(|(_, result)| matches!(result, Ok((_, true))));
        let has_unreadable = results.iter().any(
            |(_, result)| matches!(result, Err(error) if *error != FieldCipherError::ReservedId),
        );
        let reseal = match has_legacy {
            true => self.ensure_key(!has_unreadable),
            false => Ok(()),
        };
        let (mut open, mut unreadable) = (Vec::new(), Vec::new());
        for (sealed, result) in results {
            let error = match (result, &reseal) {
                (Ok((_, true)), Err(error)) => error.clone(),
                (Err(error), _) => error,
                (Ok((opened, _)), _) => {
                    open.push(opened);
                    continue;
                }
            };
            unreadable.push(UnreadableChannel { sealed, error });
        }
        OpenedChannels {
            open,
            unreadable,
            needs_reseal: has_legacy && reseal.is_ok(),
        }
    }

    /// The list to persist: `open` encrypted, then `unreadable` verbatim. A
    /// missing key is generated only when no unreadable channel needs it.
    pub fn seal_all(
        &self,
        open: &[ChannelConfig],
        unreadable: &[UnreadableChannel],
    ) -> Result<Vec<ChannelConfig>, FieldCipherError> {
        let may_generate = !unreadable.iter().any(UnreadableChannel::needs_current_key);
        open.iter()
            .map(|config| self.seal(config, may_generate))
            .chain(unreadable.iter().map(|channel| Ok(channel.sealed.clone())))
            .collect()
    }

    /// `config` with every sensitive field decrypted, and whether any was
    /// legacy plaintext.
    fn open(&self, config: &ChannelConfig) -> Result<(ChannelConfig, bool), FieldCipherError> {
        let mut opened = config.clone();
        let mut legacy = false;
        SensitiveFields::visit(&mut opened.kind, |field, value| {
            match value.strip_prefix(ENVELOPE_PREFIX) {
                Some(envelope) => *value = self.decrypt(&config.id, field, envelope)?,
                None => legacy = true,
            }
            Ok(())
        })?;
        Ok((opened, legacy))
    }

    fn seal(
        &self,
        config: &ChannelConfig,
        may_generate: bool,
    ) -> Result<ChannelConfig, FieldCipherError> {
        let mut sealed = config.clone();
        SensitiveFields::visit(&mut sealed.kind, |field, value| {
            self.ensure_key(may_generate)?;
            *value = self.encrypt(&config.id, field, value)?;
            Ok(())
        })?;
        Ok(sealed)
    }

    /// Creates and stores the data key if there is none and `may_generate`.
    fn ensure_key(&self, may_generate: bool) -> Result<(), FieldCipherError> {
        let mut state = self.key.lock();
        match &*state {
            DataKey::Ready(_) => Ok(()),
            DataKey::Unusable(error) => Err(error.clone()),
            DataKey::Absent if !may_generate => Err(FieldCipherError::KeyMissing),
            DataKey::Absent => {
                let mut key = Key::generate();
                let encoded = Zeroizing::new(STANDARD.encode(key.as_slice()));
                let cipher = XChaCha20Poly1305::new(&key);
                key.as_mut_slice().zeroize();
                self.secrets
                    .set(DATA_KEY_ENTRY, &encoded)
                    .map_err(|err| FieldCipherError::KeyNotStored(err.to_string()))?;
                *state = DataKey::Ready(cipher);
                Ok(())
            }
        }
    }

    fn encrypt(
        &self,
        channel_id: &str,
        field: &'static str,
        value: &str,
    ) -> Result<String, FieldCipherError> {
        let state = self.key.lock();
        let DataKey::Ready(cipher) = &*state else {
            return Err(FieldCipherError::KeyMissing);
        };
        let nonce = XNonce::generate();
        let aad = Self::associated_data(channel_id, field);
        let sealed = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: value.as_bytes(),
                    aad: &aad,
                },
            )
            .map_err(|_| FieldCipherError::Encrypt(field))?;
        let mut envelope = nonce.to_vec();
        envelope.extend_from_slice(&sealed);
        Ok(format!("{ENVELOPE_PREFIX}{}", STANDARD.encode(envelope)))
    }

    fn decrypt(
        &self,
        channel_id: &str,
        field: &'static str,
        envelope: &str,
    ) -> Result<String, FieldCipherError> {
        let state = self.key.lock();
        let cipher = match &*state {
            DataKey::Ready(cipher) => cipher,
            DataKey::Absent => return Err(FieldCipherError::KeyMissing),
            DataKey::Unusable(error) => return Err(error.clone()),
        };
        let bytes = STANDARD
            .decode(envelope)
            .map_err(|_| FieldCipherError::Malformed(field))?;
        if bytes.len() < NONCE_LEN + TAG_LEN {
            return Err(FieldCipherError::Malformed(field));
        }
        let (nonce, sealed) = bytes.split_at(NONCE_LEN);
        let nonce = XNonce::try_from(nonce).map_err(|_| FieldCipherError::Malformed(field))?;
        let aad = Self::associated_data(channel_id, field);
        let plain = cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: sealed,
                    aad: &aad,
                },
            )
            .map_err(|_| FieldCipherError::Tampered(field))?;
        String::from_utf8(plain).map_err(|_| FieldCipherError::Malformed(field))
    }

    /// Domain, length-prefixed channel id, field name: unambiguous for any id.
    fn associated_data(channel_id: &str, field: &str) -> Vec<u8> {
        let mut aad = AAD_DOMAIN.to_vec();
        aad.extend_from_slice(&(channel_id.len() as u64).to_le_bytes());
        aad.extend_from_slice(channel_id.as_bytes());
        aad.extend_from_slice(field.as_bytes());
        aad
    }
}

/// The fields classified as granting access.
struct SensitiveFields;

impl SensitiveFields {
    /// Calls `apply` with each non-empty sensitive field and its name.
    fn visit(
        kind: &mut ChannelKind,
        mut apply: impl FnMut(&'static str, &mut String) -> Result<(), FieldCipherError>,
    ) -> Result<(), FieldCipherError> {
        let fields: Vec<(&'static str, &mut String)> = match kind {
            ChannelKind::Ntfy {
                server_url, topic, ..
            } => vec![("ntfy server URL", server_url), ("ntfy topic", topic)],
            ChannelKind::Gotify { server_url, .. } => vec![("Gotify server URL", server_url)],
            ChannelKind::Smtp { username, .. } => username
                .iter_mut()
                .map(|name| ("SMTP username", name))
                .collect(),
            ChannelKind::DesktopToast
            | ChannelKind::Webhook
            | ChannelKind::Discord
            | ChannelKind::Slack => Vec::new(),
        };
        fields
            .into_iter()
            .filter(|(_, value)| !value.is_empty())
            .try_for_each(|(field, value)| apply(field, value))
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::alerts::SmtpTls;

    use super::*;
    use crate::alerts::secrets::FileSecretStore;

    const URL: &str = "https://ntfy.example.com/XXPATHXX";
    const TOPIC: &str = "XXTOPICXX";
    const USERNAME: &str = "XXUSERXX";

    fn ntfy(id: &str) -> ChannelConfig {
        ChannelConfig {
            id: id.into(),
            name: id.into(),
            enabled: true,
            kind: ChannelKind::Ntfy {
                server_url: URL.into(),
                server_url_set: false,
                topic: TOPIC.into(),
                topic_set: false,
            },
        }
    }

    fn smtp(id: &str) -> ChannelConfig {
        ChannelConfig {
            id: id.into(),
            name: id.into(),
            enabled: true,
            kind: ChannelKind::Smtp {
                host: "smtp.example.com".into(),
                port: 587,
                tls: SmtpTls::StartTls,
                username: Some(USERNAME.into()),
                username_set: false,
                from: "a@example.com".into(),
                to: vec!["b@example.com".into()],
                allow_private_networks: false,
            },
        }
    }

    struct Keys {
        _dir: tempfile::TempDir,
        store: Arc<FileSecretStore>,
    }

    impl Keys {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
            Self { _dir: dir, store }
        }

        fn cipher(&self) -> ChannelFieldCipher {
            ChannelFieldCipher::load(self.store.clone())
        }

        fn key(&self) -> Option<String> {
            self.store.get(DATA_KEY_ENTRY).unwrap()
        }
    }

    fn errors(opened: &OpenedChannels) -> Vec<FieldCipherError> {
        opened
            .unreadable
            .iter()
            .map(|channel| channel.error.clone())
            .collect()
    }

    #[test]
    fn sealed_fields_hold_no_plaintext_and_open_back_exactly() {
        let keys = Keys::new();
        let channels = vec![ntfy("push"), smtp("mail")];
        let sealed = keys.cipher().seal_all(&channels, &[]).unwrap();
        assert!(keys.key().is_some(), "the key is generated on first use");

        let raw = format!("{sealed:?}");
        for plaintext in [URL, "XXPATHXX", TOPIC, USERNAME] {
            assert!(!raw.contains(plaintext), "`{plaintext}` stored: {raw}");
        }
        assert_eq!(raw.matches(ENVELOPE_PREFIX).count(), 3);
        assert_ne!(
            sealed,
            keys.cipher().seal_all(&channels, &[]).unwrap(),
            "a fresh nonce per write"
        );

        let opened = keys.cipher().open_all(sealed);
        assert_eq!(opened.open, channels);
        assert!(opened.unreadable.is_empty() && !opened.needs_reseal);
    }

    #[test]
    fn ciphertext_moved_to_another_channel_or_field_fails_authentication() {
        let keys = Keys::new();
        let mut sealed = keys
            .cipher()
            .seal_all(&[ntfy("a"), ntfy("b")], &[])
            .unwrap();
        let ChannelKind::Ntfy {
            server_url, topic, ..
        } = sealed[0].kind.clone()
        else {
            unreachable!()
        };
        // a's topic into b's topic, and a's URL into a's topic.
        if let ChannelKind::Ntfy { topic: b_topic, .. } = &mut sealed[1].kind {
            *b_topic = topic;
        }
        if let ChannelKind::Ntfy { topic: a_topic, .. } = &mut sealed[0].kind {
            *a_topic = server_url;
        }
        let opened = keys.cipher().open_all(sealed);
        assert!(opened.open.is_empty());
        assert_eq!(
            errors(&opened),
            vec![FieldCipherError::Tampered("ntfy topic"); 2]
        );
    }

    #[test]
    fn plaintext_from_an_older_build_opens_and_asks_to_be_resealed() {
        let keys = Keys::new();
        let opened = keys.cipher().open_all(vec![ntfy("push")]);
        assert_eq!(opened.open, vec![ntfy("push")]);
        assert!(opened.needs_reseal);
        assert!(keys.key().is_some(), "the key exists before the reseal");
    }

    #[test]
    fn a_missing_key_fails_closed_and_is_never_regenerated_over_ciphertext() {
        let keys = Keys::new();
        let sealed = keys.cipher().seal_all(&[ntfy("push")], &[]).unwrap();
        keys.store.delete(DATA_KEY_ENTRY).unwrap();

        let cipher = keys.cipher();
        let mut stored = sealed.clone();
        stored.push(smtp("legacy"));
        let opened = cipher.open_all(stored);
        assert!(opened.open.is_empty(), "no plaintext fallback");
        assert_eq!(errors(&opened), vec![FieldCipherError::KeyMissing; 2]);
        assert!(!opened.needs_reseal);
        assert_eq!(
            cipher.seal_all(&[smtp("new")], &opened.unreadable),
            Err(FieldCipherError::KeyMissing)
        );
        assert_eq!(keys.key(), None, "no key was generated");
        assert_eq!(
            cipher.seal_all(&[], &opened.unreadable).unwrap()[0],
            sealed[0],
            "unreadable ciphertext is kept verbatim"
        );
    }

    #[test]
    fn a_wrong_or_corrupt_key_fails_closed() {
        let keys = Keys::new();
        let sealed = keys.cipher().seal_all(&[smtp("mail")], &[]).unwrap();

        keys.store.delete(DATA_KEY_ENTRY).unwrap();
        keys.cipher().seal_all(&[smtp("other")], &[]).unwrap();
        let wrong = keys.cipher().open_all(sealed.clone());
        assert_eq!(
            errors(&wrong),
            vec![FieldCipherError::Tampered("SMTP username")]
        );

        keys.store.set(DATA_KEY_ENTRY, "not-a-key").unwrap();
        let cipher = keys.cipher();
        assert_eq!(
            errors(&cipher.open_all(sealed)),
            vec![FieldCipherError::KeyCorrupt]
        );
        assert_eq!(
            cipher.seal_all(&[smtp("new")], &[]),
            Err(FieldCipherError::KeyCorrupt)
        );
        assert_eq!(keys.key().as_deref(), Some("not-a-key"), "never replaced");
    }
}
