//! Minisign signing and verification for release artifacts.
//!
//! The `.sig` layout is the one `crates/uplink-agent/src/updates/verify.rs`
//! verifies: single-line base64 around the minisign signature text, a
//! prehashed Ed25519 signature (`ED`) whose trusted comment is
//! `timestamp:<unix seconds>\tfile:<asset name>`. Keys keep the format already
//! in use: the secret key is the base64-wrapped, password-encrypted minisign
//! secret key file, the public key is a base64-wrapped minisign `.pub` file.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;

const SECRET_KEY_HEADER: &str = "untrusted comment:";
const READ_CHUNK: usize = 64 * 1024;

fn decode_wrapped(wrapped: &str) -> Result<String> {
    let compact: String = wrapped.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = STANDARD
        .decode(compact)
        .map_err(|err| anyhow!("not base64: {err}"))?;
    String::from_utf8(bytes).map_err(|_| anyhow!("not UTF-8 text"))
}

/// `file:` value of a trusted comment (`timestamp:<n>\tfile:<name>`).
fn signed_file_name(trusted_comment: &str) -> Option<&str> {
    trusted_comment
        .split('\t')
        .find_map(|field| field.trim().strip_prefix("file:"))
}

/// Signs files with a decrypted minisign secret key. The key and password are
/// never printed or included in error messages.
pub struct MinisignSigner {
    secret_key: minisign::SecretKey,
}

impl MinisignSigner {
    /// `key` is the base64-wrapped secret key file (or the bare minisign key
    /// text); `password` decrypts it.
    pub fn from_wrapped(key: &str, password: &str) -> Result<Self> {
        let trimmed = key.trim();
        let text = if trimmed.starts_with(SECRET_KEY_HEADER) {
            trimmed.to_string()
        } else {
            decode_wrapped(trimmed).context("signing key is not base64-wrapped minisign text")?
        };
        let secret_key = minisign::SecretKeyBox::from_string(&text)
            .and_then(|boxed| boxed.into_secret_key(Some(password.to_string())))
            .map_err(|_| anyhow!("signing key could not be decoded (wrong password or format)"))?;
        Ok(Self { secret_key })
    }

    /// Signs `reader`, naming `file_name` in the trusted comment, and returns
    /// the `.sig` file content.
    pub fn sign_reader(&self, reader: impl Read, file_name: &str) -> Result<String> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .context(
                "system clock is before the Unix epoch; refusing to sign with a bogus timestamp",
            )?;
        let trusted = format!("timestamp:{timestamp}\tfile:{file_name}");
        let signature = minisign::sign(None, &self.secret_key, reader, Some(&trusted), None)
            .map_err(|err| anyhow!("signing '{file_name}' failed: {err}"))?;
        Ok(STANDARD.encode(signature.to_string()))
    }

    pub fn sign_file(&self, path: &Path) -> Result<String> {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .with_context(|| format!("'{}' has no UTF-8 file name", path.display()))?;
        let file = File::open(path).with_context(|| format!("opening '{}'", path.display()))?;
        self.sign_reader(file, file_name)
    }
}

/// Verifies `.sig` content the way the agent's `UpdateVerifier` does: the
/// trusted comment must name the asset and both signatures must check.
pub struct SignatureVerifier {
    key: minisign_verify::PublicKey,
}

impl SignatureVerifier {
    /// `contents` is a base64-wrapped minisign `.pub` file.
    pub fn from_public_key_file(contents: &str) -> Result<Self> {
        let text = decode_wrapped(contents).context("public key")?;
        let key = minisign_verify::PublicKey::decode(&text)
            .map_err(|err| anyhow!("public key is invalid: {err}"))?;
        Ok(Self { key })
    }

    pub fn verify_reader(
        &self,
        mut reader: impl Read,
        signature_file: &str,
        file_name: &str,
    ) -> Result<()> {
        let text = decode_wrapped(signature_file).context("signature")?;
        let signature = minisign_verify::Signature::decode(&text)
            .map_err(|err| anyhow!("signature is not a valid minisign signature: {err}"))?;
        let signed = signed_file_name(signature.trusted_comment()).unwrap_or_default();
        if signed != file_name {
            bail!("signature is for '{signed}', expected '{file_name}'");
        }
        let mut stream = self
            .key
            .verify_stream(&signature)
            .map_err(|err| anyhow!("signature does not match the public key: {err}"))?;
        let mut buf = vec![0u8; READ_CHUNK];
        loop {
            let read = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => read,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            };
            stream.update(&buf[..read]);
        }
        stream
            .finalize()
            .map_err(|_| anyhow!("package signature does not verify against the public key"))
    }
}

const VERIFY_USAGE: &str =
    "usage: cargo xtask verify-signature <file> [--sig <path>] [--public-key <path>]";

/// `cargo xtask verify-signature <file> [--sig <path>] [--public-key <path>]`:
/// checks `<file>` against its `.sig` (default `<file>.sig`) and the public
/// key (default `packaging/updater/updater.pub`).
pub fn run_verify(repo_root: &Path, args: &[String]) -> Result<i32> {
    let mut file = None;
    let mut sig = None;
    let mut public_key = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--sig" => sig = Some(PathBuf::from(iter.next().context(VERIFY_USAGE)?)),
            "--public-key" => {
                public_key = Some(PathBuf::from(iter.next().context(VERIFY_USAGE)?));
            }
            other if file.is_none() && !other.starts_with("--") => {
                file = Some(PathBuf::from(other))
            }
            _ => bail!("{VERIFY_USAGE}"),
        }
    }
    let file = file.context(VERIFY_USAGE)?;
    let sig_path = sig.unwrap_or_else(|| {
        let mut path = file.as_os_str().to_os_string();
        path.push(".sig");
        PathBuf::from(path)
    });
    let public_key_path =
        public_key.unwrap_or_else(|| repo_root.join("packaging/updater/updater.pub"));
    let file_name = file
        .file_name()
        .and_then(|name| name.to_str())
        .context("file has no UTF-8 name")?;

    let verifier = SignatureVerifier::from_public_key_file(
        &std::fs::read_to_string(&public_key_path)
            .with_context(|| format!("reading '{}'", public_key_path.display()))?,
    )?;
    let signature = std::fs::read_to_string(&sig_path)
        .with_context(|| format!("reading '{}'", sig_path.display()))?;
    let reader = File::open(&file).with_context(|| format!("opening '{}'", file.display()))?;
    verifier.verify_reader(reader, &signature, file_name)?;
    eprintln!(
        "verify-signature: '{file_name}' verifies against '{}'",
        public_key_path.display()
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_agent::updates::verify::{sha256_hex, ExpectedPackage, UpdateVerifier};

    const PASSWORD: &str = "throwaway-test-password";
    const FILE_NAME: &str = "arcane-uplink_9.9.9_windows_x86_64-setup.exe";
    const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/signing/installer.bin");

    /// Throwaway key pair generated per test: wrapped secret key and wrapped
    /// public key file. No real key material is involved.
    fn throwaway_keys() -> (String, String) {
        let pair = minisign::KeyPair::generate_encrypted_keypair(Some(PASSWORD.to_string()))
            .expect("generate key pair");
        let secret = pair.sk.to_box(None).expect("secret box").to_string();
        let public = pair.pk.to_box().expect("public box").into_string();
        (STANDARD.encode(secret), STANDARD.encode(public))
    }

    fn sign_fixture(secret: &str, name: &str) -> String {
        MinisignSigner::from_wrapped(secret, PASSWORD)
            .expect("decrypt key")
            .sign_reader(FIXTURE, name)
            .expect("sign")
    }

    #[test]
    fn output_verifies_with_the_agent_verifier() {
        let (secret, public) = throwaway_keys();
        let signature = sign_fixture(&secret, FILE_NAME);

        let agent = UpdateVerifier::from_public_key_file(&public).expect("agent key");
        let expected = ExpectedPackage {
            file_name: FILE_NAME.to_string(),
            sha256_hex: sha256_hex(FIXTURE),
            signature: signature.clone(),
        };
        agent.precheck(&expected).expect("precheck");
        agent
            .verify_bytes(FIXTURE, &expected)
            .expect("agent verify");

        SignatureVerifier::from_public_key_file(&public)
            .unwrap()
            .verify_reader(FIXTURE, &signature, FILE_NAME)
            .expect("xtask verify");
    }

    #[test]
    fn trusted_comment_names_the_file() {
        let (secret, _) = throwaway_keys();
        let signature = sign_fixture(&secret, FILE_NAME);
        let text = decode_wrapped(&signature).unwrap();
        let parsed = minisign_verify::Signature::decode(&text).unwrap();
        let comment = parsed.trusted_comment();
        assert!(comment.starts_with("timestamp:"), "{comment}");
        assert_eq!(signed_file_name(comment), Some(FILE_NAME));
        assert!(comment.contains('\t'));
        assert!(!signature.contains('\n'));
    }

    #[test]
    fn tampered_file_or_wrong_name_or_wrong_key_fails() {
        let (secret, public) = throwaway_keys();
        let (_, other_public) = throwaway_keys();
        let signature = sign_fixture(&secret, FILE_NAME);
        let verifier = SignatureVerifier::from_public_key_file(&public).unwrap();

        let mut tampered = FIXTURE.to_vec();
        tampered[0] ^= 0x01;
        assert!(verifier
            .verify_reader(tampered.as_slice(), &signature, FILE_NAME)
            .is_err());
        assert!(verifier
            .verify_reader(FIXTURE, &signature, "other-setup.exe")
            .is_err());
        assert!(SignatureVerifier::from_public_key_file(&other_public)
            .unwrap()
            .verify_reader(FIXTURE, &signature, FILE_NAME)
            .is_err());

        let agent = UpdateVerifier::from_public_key_file(&public).unwrap();
        let expected = ExpectedPackage {
            file_name: FILE_NAME.to_string(),
            sha256_hex: sha256_hex(&tampered),
            signature,
        };
        assert!(agent.verify_bytes(&tampered, &expected).is_err());
    }

    #[test]
    fn wrong_password_is_refused() {
        let (secret, _) = throwaway_keys();
        assert!(MinisignSigner::from_wrapped(&secret, "not-the-password").is_err());
    }

    #[test]
    fn the_release_public_key_decodes_in_both_verifiers() {
        let public = include_str!("../../packaging/updater/updater.pub");
        SignatureVerifier::from_public_key_file(public).expect("release public key");
        UpdateVerifier::from_public_key_file(public).expect("agent decodes release public key");
    }
}
