//! [`UpdateVerifier`]: sha256 + minisign verification of an update package,
//! shared by every platform installer (and by the Linux root helper, which
//! re-verifies independently).
//!
//! Signature format (`temp/todo/11-9-contracts.md`): the manifest `signature`
//! and `packaging/updater/updater.pub` are each single-line base64 around
//! minisign text; signatures are prehashed Ed25519 (`RU`) from
//! `cargo xtask sign-artifacts` (minisign), whose trusted comment carries `file:<asset name>`.
//! Legacy (non-prehashed) signatures are refused.

use std::io::Read;
use std::path::Path;

use base64::Engine;
use minisign_verify::{PublicKey, Signature};
use sha2::{Digest, Sha256};

/// The release signing public key (key id `6C71D6EBF0FF83D3`).
pub const EMBEDDED_PUBLIC_KEY: &str = include_str!("../../../../packaging/updater/updater.pub");

const READ_CHUNK: usize = 64 * 1024;

/// What a package must match: the asset name its signature names, its
/// manifest sha256 and the raw `.sig` file content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedPackage {
    pub file_name: String,
    pub sha256_hex: String,
    pub signature: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VerifyError {
    #[error("The update could not be verified. Download the installer from the release page.")]
    InvalidPublicKey(String),
    #[error("The update could not be verified. Download the installer from the release page.")]
    InvalidSignature(String),
    #[error("expected sha256 is not 64 hex digits")]
    InvalidChecksum,
    #[error("signature is for '{signed}', expected '{expected}'")]
    WrongFileName { expected: String, signed: String },
    #[error("sha256 of the downloaded package does not match the release manifest")]
    ChecksumMismatch,
    #[error("package signature does not verify against the release key")]
    BadSignature,
    #[error("reading the package failed: {0}")]
    Io(String),
}

pub struct UpdateVerifier {
    key: PublicKey,
}

impl UpdateVerifier {
    /// Verifier for the embedded release key.
    pub fn embedded() -> Result<Self, VerifyError> {
        Self::from_public_key_file(EMBEDDED_PUBLIC_KEY)
    }

    /// `contents` is a minisign `.pub` file: base64 around minisign key text.
    pub fn from_public_key_file(contents: &str) -> Result<Self, VerifyError> {
        let text = decode_wrapped(contents).map_err(VerifyError::InvalidPublicKey)?;
        let key = PublicKey::decode(&text)
            .map_err(|err| VerifyError::InvalidPublicKey(err.to_string()))?;
        Ok(Self { key })
    }

    /// Checks everything that does not need the package bytes (signature
    /// encoding, algorithm, signed file name, checksum shape), so a bad
    /// manifest entry is refused before anything is downloaded.
    pub fn precheck(&self, expected: &ExpectedPackage) -> Result<(), VerifyError> {
        self.signature_for(expected).map(|_| ())
    }

    /// Verifies `bytes` against `expected`.
    pub fn verify_bytes(
        &self,
        bytes: &[u8],
        expected: &ExpectedPackage,
    ) -> Result<(), VerifyError> {
        self.verify_reader(bytes, expected)
    }

    /// Streams the file at `path` once, checking sha256 and the signature.
    /// Blocking; call from `spawn_blocking` in async code.
    pub fn verify_file(&self, path: &Path, expected: &ExpectedPackage) -> Result<(), VerifyError> {
        let file = std::fs::File::open(path).map_err(|err| VerifyError::Io(err.to_string()))?;
        self.verify_reader(file, expected)
    }

    fn verify_reader(
        &self,
        mut reader: impl Read,
        expected: &ExpectedPackage,
    ) -> Result<(), VerifyError> {
        let (signature, want_sha) = self.signature_for(expected)?;
        let mut stream = self
            .key
            .verify_stream(&signature)
            .map_err(|err| match err {
                // Signed by a different key: a verification failure, not a
                // malformed signature.
                minisign_verify::Error::UnexpectedKeyId => VerifyError::BadSignature,
                other => VerifyError::InvalidSignature(other.to_string()),
            })?;
        let mut sha = Sha256::new();
        let mut buf = vec![0u8; READ_CHUNK];
        loop {
            let read = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => read,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(VerifyError::Io(err.to_string())),
            };
            sha.update(&buf[..read]);
            stream.update(&buf[..read]);
        }
        if sha.finalize().as_slice() != want_sha.as_slice() {
            return Err(VerifyError::ChecksumMismatch);
        }
        // Also authenticates the trusted comment checked in `signature_for`.
        stream.finalize().map_err(|_| VerifyError::BadSignature)
    }

    fn signature_for(
        &self,
        expected: &ExpectedPackage,
    ) -> Result<(Signature, [u8; 32]), VerifyError> {
        let want_sha = parse_sha256(&expected.sha256_hex)?;
        let text = decode_wrapped(&expected.signature).map_err(VerifyError::InvalidSignature)?;
        let signature = Signature::decode(&text)
            .map_err(|err| VerifyError::InvalidSignature(err.to_string()))?;
        let signed = signed_file_name(signature.trusted_comment()).unwrap_or_default();
        if signed != expected.file_name {
            return Err(VerifyError::WrongFileName {
                expected: expected.file_name.clone(),
                signed: signed.to_string(),
            });
        }
        Ok((signature, want_sha))
    }
}

/// `file:` value of the trusted comment (`timestamp:<n>\tfile:<name>`).
pub fn signed_file_name(trusted_comment: &str) -> Option<&str> {
    trusted_comment
        .split('\t')
        .find_map(|field| field.trim().strip_prefix("file:"))
}

/// Lowercase hex of a sha256 digest.
pub fn sha256_hex(bytes: &[u8]) -> String {
    to_hex(Sha256::digest(bytes).as_slice())
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(64), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn parse_sha256(hex: &str) -> Result<[u8; 32], VerifyError> {
    let hex = hex.trim().as_bytes();
    if hex.len() != 64 {
        return Err(VerifyError::InvalidChecksum);
    }
    let mut out = [0u8; 32];
    for (i, pair) in hex.chunks_exact(2).enumerate() {
        let high = hex_digit(pair[0]).ok_or(VerifyError::InvalidChecksum)?;
        let low = hex_digit(pair[1]).ok_or(VerifyError::InvalidChecksum)?;
        out[i] = (high << 4) | low;
    }
    Ok(out)
}

fn hex_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn decode_wrapped(wrapped: &str) -> Result<String, String> {
    let compact: String = wrapped.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(compact)
        .map_err(|err| {
            tracing::debug!(%err, "signature or key text is not base64");
            "not base64".to_string()
        })?;
    String::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_string())
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Throwaway test-only key pair: only the public halves and signed
    //! fixtures are committed; the private key was deleted after signing.
    use super::ExpectedPackage;

    pub const PUBLIC_KEY: &str = include_str!("../../tests/fixtures/updates/test-only-updater.pub");
    pub const OTHER_PUBLIC_KEY: &str =
        include_str!("../../tests/fixtures/updates/test-only-other.pub");
    pub const NAME: &str = "arcane-uplink_9.9.9_windows_x86_64-setup.exe";
    pub const PACKAGE: &[u8] =
        include_bytes!("../../tests/fixtures/updates/arcane-uplink_9.9.9_windows_x86_64-setup.exe");
    pub const SIGNATURE: &str = include_str!(
        "../../tests/fixtures/updates/arcane-uplink_9.9.9_windows_x86_64-setup.exe.sig"
    );
    /// Valid signature by the same key over the same bytes, for another name.
    pub const OTHER_NAME_SIGNATURE: &str = include_str!(
        "../../tests/fixtures/updates/arcane-uplink_9.9.8_windows_x86_64-setup.exe.sig"
    );

    pub fn expected() -> ExpectedPackage {
        ExpectedPackage {
            file_name: NAME.into(),
            sha256_hex: super::sha256_hex(PACKAGE),
            signature: SIGNATURE.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    fn verifier() -> UpdateVerifier {
        UpdateVerifier::from_public_key_file(PUBLIC_KEY).unwrap()
    }

    #[test]
    fn the_embedded_release_key_decodes() {
        let text = decode_wrapped(EMBEDDED_PUBLIC_KEY).unwrap();
        assert!(text.contains("6C71D6EBF0FF83D3"), "{text}");
        UpdateVerifier::embedded().unwrap();
    }

    #[test]
    fn a_correctly_signed_package_verifies() {
        verifier().verify_bytes(PACKAGE, &expected()).unwrap();
    }

    #[test]
    fn a_file_on_disk_verifies_in_one_pass() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NAME);
        std::fs::write(&path, PACKAGE).unwrap();
        verifier().verify_file(&path, &expected()).unwrap();
    }

    #[test]
    fn a_tampered_package_fails_the_checksum_and_the_signature() {
        let mut tampered = PACKAGE.to_vec();
        tampered[0] ^= 0x01;
        assert_eq!(
            verifier().verify_bytes(&tampered, &expected()),
            Err(VerifyError::ChecksumMismatch)
        );
        // Even with a manifest checksum that matches the tampered bytes, the
        // signature still refuses them.
        let forged = ExpectedPackage {
            sha256_hex: sha256_hex(&tampered),
            ..expected()
        };
        assert_eq!(
            verifier().verify_bytes(&tampered, &forged),
            Err(VerifyError::BadSignature)
        );
    }

    #[test]
    fn a_signature_from_another_key_is_refused() {
        let other = UpdateVerifier::from_public_key_file(OTHER_PUBLIC_KEY).unwrap();
        assert_eq!(
            other.verify_bytes(PACKAGE, &expected()),
            Err(VerifyError::BadSignature)
        );
        assert_eq!(
            UpdateVerifier::embedded()
                .unwrap()
                .verify_bytes(PACKAGE, &expected()),
            Err(VerifyError::BadSignature)
        );
    }

    #[test]
    fn a_signature_naming_another_file_is_refused_before_download() {
        let wrong = ExpectedPackage {
            signature: OTHER_NAME_SIGNATURE.into(),
            ..expected()
        };
        let err = verifier().precheck(&wrong).unwrap_err();
        assert_eq!(
            err,
            VerifyError::WrongFileName {
                expected: NAME.into(),
                signed: "arcane-uplink_9.9.8_windows_x86_64-setup.exe".into(),
            }
        );
        assert_eq!(verifier().verify_bytes(PACKAGE, &wrong), Err(err));
    }

    #[test]
    fn malformed_inputs_are_refused() {
        let v = verifier();
        for sha in ["", "abc", &"g".repeat(64)] {
            let bad = ExpectedPackage {
                sha256_hex: sha.to_string(),
                ..expected()
            };
            assert_eq!(v.precheck(&bad), Err(VerifyError::InvalidChecksum));
        }
        for sig in ["", "not base64!", "aGVsbG8="] {
            let bad = ExpectedPackage {
                signature: sig.to_string(),
                ..expected()
            };
            assert!(matches!(
                v.precheck(&bad),
                Err(VerifyError::InvalidSignature(_))
            ));
        }
        assert!(UpdateVerifier::from_public_key_file("aGVsbG8=").is_err());
    }

    #[test]
    fn the_signed_file_name_is_read_from_the_trusted_comment() {
        assert_eq!(
            signed_file_name("timestamp:1\tfile:a_1.0.0.deb"),
            Some("a_1.0.0.deb")
        );
        assert_eq!(signed_file_name("timestamp:1"), None);
    }
}
