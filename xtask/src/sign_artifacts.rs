//! `cargo xtask sign-artifacts` - signs every installer and the standalone
//! agent tarball in a directory with the in-process minisign signer
//! ([`crate::minisign_sign`]), writing the `.sig` format the agent's updater
//! verifies. `packaging/updater/README.md` documents key custody.
//!
//! Split the same way `version.rs` is: [`ArtifactDiscovery`] and
//! [`ensure_signing_key_present`] are pure (no I/O, directly
//! fixture/unit-testable); [`Signer`] is the one seam that writes signatures
//! (the real minisign signer, or a fake in tests).

use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

use crate::minisign_sign::MinisignSigner;

/// Env vars holding the base64-wrapped minisign secret key and its password.
/// The `TAURI_` names are the legacy spelling, read only when the
/// `UPDATER_` variable is unset or empty; no Tauri tooling is involved. Only
/// the key is a refusal condition here; the password may legitimately be empty.
const SIGNING_KEY_ENV: &str = "UPDATER_SIGNING_KEY";
const SIGNING_PASSWORD_ENV: &str = "UPDATER_SIGNING_KEY_PASSWORD";
const LEGACY_SIGNING_KEY_ENV: &str = "TAURI_SIGNING_PRIVATE_KEY";
const LEGACY_SIGNING_PASSWORD_ENV: &str = "TAURI_SIGNING_PRIVATE_KEY_PASSWORD";

/// Reads `primary`, falling back to `legacy` when it is unset or empty.
fn env_with_fallback(primary: &str, legacy: &str) -> Option<String> {
    [primary, legacy]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
}

/// Finds release artifacts to sign - pure filename matching, no I/O beyond
/// the one directory listing.
pub struct ArtifactDiscovery;

impl ArtifactDiscovery {
    /// Whether a bare file name matches one of the release asset patterns:
    /// `*-setup.exe`,
    /// `*.deb`, `*.rpm`, `*.AppImage`, `*.flatpak`. Case-sensitive suffix match - these are
    /// the exact extensions/suffixes the release job produces, not a
    /// case-insensitive glob.
    pub fn is_installer_name(name: &str) -> bool {
        name.ends_with("-setup.exe")
            || name.ends_with(".deb")
            || name.ends_with(".rpm")
            || name.ends_with(".AppImage")
            || name.ends_with(".flatpak")
    }

    /// The standalone agent tarball
    /// (`arcane-uplink-agent-<V>-linux-x86_64.tar.gz`). Not an updater
    /// asset, but users run its `install.sh` as root, so it is signed too.
    pub fn is_agent_tarball_name(name: &str) -> bool {
        name.starts_with("arcane-uplink-agent-") && name.ends_with("-linux-x86_64.tar.gz")
    }

    /// Whether `sign-artifacts` signs a file with this bare name.
    pub fn is_signed_name(name: &str) -> bool {
        Self::is_installer_name(name)
            || Self::is_agent_tarball_name(name)
            || Self::is_sbom_name(name)
    }

    /// A per-OS CycloneDX SBOM archive (`*.sbom.tar.gz`). Signed so the SBOM
    /// is verifiable like the binaries; it is not an updater asset.
    pub fn is_sbom_name(name: &str) -> bool {
        name.ends_with(".sbom.tar.gz")
    }

    /// Every artifact to sign directly inside `dir` (non-recursive, per the
    /// contract), sorted for deterministic output.
    pub fn find_artifacts(dir: &Path) -> Result<Vec<PathBuf>> {
        if !dir.is_dir() {
            bail!("sign-artifacts: '{}' is not a directory", dir.display());
        }
        let mut found = Vec::new();
        for entry in
            fs::read_dir(dir).with_context(|| format!("reading directory '{}'", dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(Self::is_signed_name)
            {
                found.push(path);
            }
        }
        found.sort();
        Ok(found)
    }
}

/// Fails if `key` (the raw `UPDATER_SIGNING_KEY` value, if any) is
/// unset or empty/whitespace-only. Takes the value directly rather than
/// reading the env itself, so tests never touch real process-global env
/// state; the one real read happens once, at the edge, in [`run`]. Never
/// logs `key` - the caller must not either.
fn ensure_signing_key_present(key: Option<&str>) -> Result<()> {
    let has_key = key
        .map(str::trim)
        .is_some_and(|trimmed| !trimmed.is_empty());
    if has_key {
        Ok(())
    } else {
        bail!(
            "sign-artifacts: {SIGNING_KEY_ENV} is unset or empty - refusing to sign (see \
             packaging/updater/README.md)"
        );
    }
}

/// The `.sig` path written next to an artifact -
/// appended to the whole file name (`foo-setup.exe.sig`), not
/// `Path::with_extension` (which would replace `.exe`, not extend it).
fn sig_path_for(installer: &Path) -> PathBuf {
    let mut sig = installer.as_os_str().to_os_string();
    sig.push(".sig");
    PathBuf::from(sig)
}

/// One installer signed - abstracted so unit tests can inject a fake.
pub trait Signer {
    fn sign(&self, installer: &Path) -> Result<()>;
}

/// The real signer: decrypts the key once and writes `<installer>.sig`. Never
/// prints the key or password.
struct MinisignFileSigner {
    signer: MinisignSigner,
}

impl Signer for MinisignFileSigner {
    fn sign(&self, installer: &Path) -> Result<()> {
        let signature = self.signer.sign_file(installer)?;
        let sig_path = sig_path_for(installer);
        fs::write(&sig_path, signature).with_context(|| format!("writing '{}'", sig_path.display()))
    }
}

/// Signs every artifact with `signer`, failing if any signer call errors or
/// does not leave a `.sig` file behind. The shared logic between the real
/// `run` and unit tests using a fake [`Signer`].
fn sign_all(installers: &[PathBuf], signer: &impl Signer) -> Result<()> {
    for installer in installers {
        signer.sign(installer)?;
        let sig_path = sig_path_for(installer);
        if !sig_path.is_file() {
            bail!(
                "sign-artifacts: signing '{}' did not produce '{}'",
                installer.display(),
                sig_path.display()
            );
        }
    }
    Ok(())
}

const USAGE: &str = "usage: cargo xtask sign-artifacts <dir>";

/// Entry point called from `main.rs`'s `Some("sign-artifacts") => ...` arm.
pub fn run(_repo_root: &Path, args: &[String]) -> Result<i32> {
    let dir = args.first().context(USAGE)?;
    let dir = PathBuf::from(dir);

    let key = env_with_fallback(SIGNING_KEY_ENV, LEGACY_SIGNING_KEY_ENV);
    ensure_signing_key_present(key.as_deref())?;

    let artifacts = ArtifactDiscovery::find_artifacts(&dir)?;
    if artifacts.is_empty() {
        bail!(
            "sign-artifacts: no release artifacts (*-setup.exe, *.deb, *.rpm, *.AppImage, *.flatpak, \
             arcane-uplink-agent-*-linux-x86_64.tar.gz, *.sbom.tar.gz) found in '{}'",
            dir.display()
        );
    }

    let password =
        env_with_fallback(SIGNING_PASSWORD_ENV, LEGACY_SIGNING_PASSWORD_ENV).unwrap_or_default();
    let signer = MinisignFileSigner {
        signer: MinisignSigner::from_wrapped(key.as_deref().unwrap_or_default(), &password)?,
    };
    sign_all(&artifacts, &signer)?;
    eprintln!(
        "sign-artifacts: signed {} artifact(s) in '{}'",
        artifacts.len(),
        dir.display()
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // -- ensure_signing_key_present: pure, no env races ---------------------

    #[test]
    fn refuses_when_key_is_absent_or_blank() {
        assert!(ensure_signing_key_present(None).is_err());
        assert!(ensure_signing_key_present(Some("")).is_err());
        assert!(ensure_signing_key_present(Some("   \t")).is_err());
    }

    #[test]
    fn accepts_a_non_blank_key() {
        assert!(ensure_signing_key_present(Some("untrusted comment: ...")).is_ok());
    }

    // -- ArtifactDiscovery ---------------------------------------------------

    #[test]
    fn is_installer_name_matches_every_contract_pattern() {
        for name in [
            "arcane-uplink_1.2.3_windows_x86_64-setup.exe",
            "arcane-uplink_1.2.3_linux_amd64.deb",
            "arcane-uplink_1.2.3_linux_x86_64.rpm",
            "arcane-uplink_1.2.3_linux_x86_64.AppImage",
            "arcane-uplink_1.2.3_linux_x86_64.flatpak",
        ] {
            assert!(
                ArtifactDiscovery::is_installer_name(name),
                "expected '{name}' to match"
            );
        }
        for name in [
            "arcane-uplink-agent-1.2.3-linux-x86_64.tar.gz",
            "latest.json",
            "arcane-uplink_1.2.3_windows_x86_64-setup.exe.sig",
            "arcane-uplink_1.2.3_windows_x86_64-setup.exe.sha256",
            "README.md",
        ] {
            assert!(
                !ArtifactDiscovery::is_installer_name(name),
                "expected '{name}' to not match"
            );
        }
    }

    #[test]
    fn signed_names_add_the_agent_tarball_and_sboms() {
        for name in [
            "arcane-uplink_1.2.3_windows_x86_64-setup.exe",
            "arcane-uplink_1.2.3_linux_x86_64.rpm",
            "arcane-uplink-agent-1.2.3-linux-x86_64.tar.gz",
            "arcane-uplink_1.2.3_windows_x86_64.sbom.tar.gz",
            "arcane-uplink_1.2.3_linux_x86_64.sbom.tar.gz",
        ] {
            assert!(
                ArtifactDiscovery::is_signed_name(name),
                "expected '{name}' to be signed"
            );
        }
        for name in [
            "arcane-uplink-agent-1.2.3-linux-x86_64.tar.gz.sha256",
            "arcane-uplink-agent-1.2.3-linux-x86_64.tar.gz.sig",
            "arcane-uplink-agent-1.2.3-linux-aarch64.tar.gz",
            "other-1.2.3-linux-x86_64.tar.gz",
            "arcane-uplink_1.2.3_linux_x86_64.sbom.tar.gz.sha256",
            "arcane-uplink_1.2.3_linux_x86_64.sbom.tar.gz.sig",
            "latest.json",
        ] {
            assert!(
                !ArtifactDiscovery::is_signed_name(name),
                "expected '{name}' to not be signed"
            );
        }
    }

    #[test]
    fn find_artifacts_is_non_recursive_and_sorted() {
        let dir = tempfile::tempdir().unwrap();
        let tarball = "arcane-uplink-agent-1.2.3-linux-x86_64.tar.gz";
        fs::write(dir.path().join("z-setup.exe"), b"").unwrap();
        fs::write(dir.path().join("a_linux_amd64.deb"), b"").unwrap();
        fs::write(dir.path().join(tarball), b"").unwrap();
        fs::write(dir.path().join("not-an-installer.txt"), b"").unwrap();
        let nested = dir.path().join("nested");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("also-setup.exe"), b"").unwrap();

        let found = ArtifactDiscovery::find_artifacts(dir.path()).unwrap();
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["a_linux_amd64.deb", tarball, "z-setup.exe"]);
    }

    #[test]
    fn find_artifacts_rejects_a_non_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-dir");
        fs::write(&file, b"").unwrap();
        assert!(ArtifactDiscovery::find_artifacts(&file).is_err());
    }

    // -- sign_all with a fake Signer (no key needed) ---------------------

    /// Writes a `.sig` file next to whatever it is asked to sign, counting
    /// calls - proves `sign_all` calls the signer once per installer without
    /// ever spawning a real process.
    struct FakeSigner {
        calls: AtomicUsize,
    }

    impl Signer for FakeSigner {
        fn sign(&self, installer: &Path) -> Result<()> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            fs::write(sig_path_for(installer), b"fake-signature")?;
            Ok(())
        }
    }

    #[test]
    fn sign_all_signs_every_installer_and_leaves_sig_files() {
        let dir = tempfile::tempdir().unwrap();
        let installers = vec![dir.path().join("a-setup.exe"), dir.path().join("b.deb")];
        for installer in &installers {
            fs::write(installer, b"installer bytes").unwrap();
        }
        let signer = FakeSigner {
            calls: AtomicUsize::new(0),
        };

        sign_all(&installers, &signer).unwrap();

        assert_eq!(signer.calls.load(Ordering::SeqCst), 2);
        for installer in &installers {
            assert!(sig_path_for(installer).is_file());
        }
    }

    /// A signer that "succeeds" (returns `Ok`) but never writes the `.sig`
    /// file - the case `sign_all` must still catch and fail on.
    struct SilentSigner;

    impl Signer for SilentSigner {
        fn sign(&self, _installer: &Path) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn sign_all_fails_when_no_sig_file_is_produced() {
        let dir = tempfile::tempdir().unwrap();
        let installer = dir.path().join("a-setup.exe");
        fs::write(&installer, b"installer bytes").unwrap();

        let err = sign_all(&[installer], &SilentSigner).unwrap_err();
        assert!(err.to_string().contains("did not produce"));
    }
}
