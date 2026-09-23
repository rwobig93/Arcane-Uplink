//! `cargo xtask sign-artifacts` - runs `pnpm --dir ui exec tauri signer sign
//! <file>` over every installer in a directory (item 11-6). See
//! `temp/todo/11-9-contracts.md` "cargo xtask sign-artifacts /
//! updater-manifest" for the binding CLI contract this module implements
//! exactly; `packaging/updater/README.md` documents key custody.
//!
//! Split the same way `version.rs` is: [`ArtifactDiscovery`] and
//! [`ensure_signing_key_present`] are pure (no I/O, directly
//! fixture/unit-testable); [`Signer`] is the one seam that talks to the
//! outside world (a real `pnpm exec tauri signer sign` subprocess, or a fake
//! in tests) so a unit test never has to actually invoke `pnpm`/`tauri`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

/// The env var `sign_all`/`ensure_signing_key_present` refuse to sign
/// without. `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` is also required by the
/// `tauri signer sign` subprocess itself (it errors on its own if missing),
/// but only this one is the binding contract's own refusal condition - see
/// `temp/todo/11-9-contracts.md`.
const SIGNING_KEY_ENV: &str = "TAURI_SIGNING_PRIVATE_KEY";

/// Finds installer artifacts to sign - pure filename matching, no I/O beyond
/// the one directory listing.
pub struct ArtifactDiscovery;

impl ArtifactDiscovery {
    /// Whether a bare file name matches one of the release asset patterns
    /// (`temp/todo/11-9-contracts.md` "Release asset names"): `*-setup.exe`,
    /// `*.deb`, `*.rpm`, `*.AppImage`. Case-sensitive suffix match - these are
    /// the exact extensions/suffixes the release job produces, not a
    /// case-insensitive glob.
    pub fn is_installer_name(name: &str) -> bool {
        name.ends_with("-setup.exe")
            || name.ends_with(".deb")
            || name.ends_with(".rpm")
            || name.ends_with(".AppImage")
    }

    /// Every installer directly inside `dir` (non-recursive, per the
    /// contract), sorted for deterministic output.
    pub fn find_installers(dir: &Path) -> Result<Vec<PathBuf>> {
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
                    .is_some_and(Self::is_installer_name)
            {
                found.push(path);
            }
        }
        found.sort();
        Ok(found)
    }
}

/// Fails if `key` (the raw `TAURI_SIGNING_PRIVATE_KEY` value, if any) is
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

/// The `.sig` path `tauri signer sign` writes next to an installer -
/// appended to the whole file name (`foo-setup.exe.sig`), not
/// `Path::with_extension` (which would replace `.exe`, not extend it).
fn sig_path_for(installer: &Path) -> PathBuf {
    let mut sig = installer.as_os_str().to_os_string();
    sig.push(".sig");
    PathBuf::from(sig)
}

/// One installer signed via `pnpm --dir ui exec tauri signer sign <file>` -
/// abstracted so unit tests can inject a fake that never spawns a real
/// process.
pub trait Signer {
    fn sign(&self, installer: &Path) -> Result<()>;
}

/// The real signer: `pnpm --dir ui exec tauri signer sign <installer>`,
/// relying on `TAURI_SIGNING_PRIVATE_KEY`/`_PASSWORD` already being set in
/// the environment (the subprocess reads them itself; this never passes or
/// prints the key).
struct PnpmSigner<'a> {
    repo_root: &'a Path,
}

impl Signer for PnpmSigner<'_> {
    fn sign(&self, installer: &Path) -> Result<()> {
        let ui_dir = self.repo_root.join("ui");
        // Same PATHEXT workaround as `Xtask::pnpm` in `main.rs`: on Windows
        // `Command::new("pnpm")` does not consult PATHEXT, so the plain name
        // fails to spawn against pnpm's `.cmd` shim.
        let program = if cfg!(target_os = "windows") {
            "pnpm.cmd"
        } else {
            "pnpm"
        };
        let installer_arg = installer.to_string_lossy().to_string();
        let args = ["exec", "tauri", "signer", "sign", installer_arg.as_str()];
        eprintln!("+ (cwd={}) {program} {}", ui_dir.display(), args.join(" "));
        let status = Command::new(program)
            .args(args)
            .current_dir(&ui_dir)
            .status()
            .with_context(|| format!("failed to spawn `{program} exec tauri signer sign`"))?;
        if !status.success() {
            bail!("`{program} exec tauri signer sign {installer_arg}` exited with {status}");
        }
        Ok(())
    }
}

/// Signs every installer with `signer`, failing if any signer call errors or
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
pub fn run(repo_root: &Path, args: &[String]) -> Result<i32> {
    let dir = args.first().context(USAGE)?;
    let dir = PathBuf::from(dir);

    let key = std::env::var(SIGNING_KEY_ENV).ok();
    ensure_signing_key_present(key.as_deref())?;

    let installers = ArtifactDiscovery::find_installers(&dir)?;
    if installers.is_empty() {
        bail!(
            "sign-artifacts: no installer artifacts (*-setup.exe, *.deb, *.rpm, *.AppImage) \
             found in '{}'",
            dir.display()
        );
    }

    sign_all(&installers, &PnpmSigner { repo_root })?;
    eprintln!(
        "sign-artifacts: signed {} installer(s) in '{}'",
        installers.len(),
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
    fn find_installers_is_non_recursive_and_sorted() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("z-setup.exe"), b"").unwrap();
        fs::write(dir.path().join("a_linux_amd64.deb"), b"").unwrap();
        fs::write(dir.path().join("not-an-installer.txt"), b"").unwrap();
        let nested = dir.path().join("nested");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("also-setup.exe"), b"").unwrap();

        let found = ArtifactDiscovery::find_installers(dir.path()).unwrap();
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["a_linux_amd64.deb", "z-setup.exe"]);
    }

    #[test]
    fn find_installers_rejects_a_non_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-dir");
        fs::write(&file, b"").unwrap();
        assert!(ArtifactDiscovery::find_installers(&file).is_err());
    }

    // -- sign_all with a fake Signer (never spawns pnpm) ---------------------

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
