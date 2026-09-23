//! `cargo xtask updater-manifest` - writes `latest.json` from a directory of
//! already-signed installers (item 11-6). See
//! `temp/todo/11-9-contracts.md` "`latest.json` schema" and "cargo xtask
//! sign-artifacts / updater-manifest" for the binding contract this module
//! implements exactly.
//!
//! Split the same way `version.rs` is: [`ManifestArgs::parse`],
//! [`expected_assets`], [`ManifestBuilder::build`] and the small parsing
//! helpers are pure (no I/O, directly fixture-testable); [`InstallerDir`]
//! does the actual file reads (installer bytes for sha256, `.sig` content,
//! the optional `.sha256` sidecar) and is the only piece a unit test has to
//! point at a temp directory instead of faking outright.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// The four platform keys `latest.json` carries, in the contract's own order.
pub const PLATFORM_KEYS: [&str; 4] = [
    "windows-x86_64-nsis",
    "linux-x86_64-deb",
    "linux-x86_64-rpm",
    "linux-x86_64-appimage",
];

/// One platform's expected installer file name for `version`, per
/// `temp/todo/11-9-contracts.md` "Release asset names". Pure string
/// formatting - the exact name is also what makes a version mismatch surface
/// as "missing installer" rather than silently picking up the wrong file.
fn expected_assets(version: &str) -> [(&'static str, String); 4] {
    [
        (
            "windows-x86_64-nsis",
            format!("arcane-uplink_{version}_windows_x86_64-setup.exe"),
        ),
        (
            "linux-x86_64-deb",
            format!("arcane-uplink_{version}_linux_amd64.deb"),
        ),
        (
            "linux-x86_64-rpm",
            format!("arcane-uplink_{version}_linux_x86_64.rpm"),
        ),
        (
            "linux-x86_64-appimage",
            format!("arcane-uplink_{version}_linux_x86_64.AppImage"),
        ),
    ]
}

/// `<file>.sig` - appended to the whole file name, mirroring
/// `sign_artifacts::sig_path_for`.
fn sig_file_name(file_name: &str) -> String {
    format!("{file_name}.sig")
}

/// `<file>.sha256` - the sidecar `cargo xtask checksums` writes.
fn sha256_sidecar_file_name(file_name: &str) -> String {
    format!("{file_name}.sha256")
}

/// Lowercase hex sha256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Pulls the 64-hex-digit checksum out of a `.sha256` sidecar, matching
/// either `Xtask::write_sha256` shape: `certutil`'s bare uppercase hex line
/// (Windows) or `sha256sum`'s `"<hex>  <filename>"` (Linux/macOS) - both
/// start with the hex digest as the first whitespace-separated token.
/// Case-insensitive; returns lowercase. `None` if the sidecar's first token
/// isn't a 64-hex-digit string.
fn parse_sha256_sidecar(contents: &str) -> Option<String> {
    let first_token = contents.split_whitespace().next()?;
    let is_hex64 = first_token.len() == 64 && first_token.bytes().all(|b| b.is_ascii_hexdigit());
    is_hex64.then(|| first_token.to_ascii_lowercase())
}

/// One resolved platform entry's data, before it is wrapped into the
/// manifest's `PlatformEntry` shape (which also needs the `url`, built from
/// `base_url` - kept separate here so [`ManifestBuilder::build`] stays pure
/// and directly testable with hand-built values, no filesystem involved).
#[derive(Debug, Clone)]
pub struct ResolvedAsset {
    pub sha256_hex: String,
    pub signature: String,
}

/// Reads installer/`.sig`/`.sha256` files out of one directory - the I/O
/// edge `updater-manifest` needs. Not `pub`: `run` and this module's own
/// tests are the only callers.
struct InstallerDir<'a> {
    dir: &'a Path,
}

impl InstallerDir<'_> {
    /// Resolves one expected installer file name into its sha256 + signature,
    /// failing per the contract on a missing installer, a missing `.sig`, or
    /// a `.sha256` sidecar that disagrees with the computed digest.
    fn resolve(&self, file_name: &str) -> Result<ResolvedAsset> {
        let installer_path = self.dir.join(file_name);
        if !installer_path.is_file() {
            bail!(
                "updater-manifest: missing installer '{}'",
                installer_path.display()
            );
        }
        let bytes = fs::read(&installer_path)
            .with_context(|| format!("reading '{}'", installer_path.display()))?;
        let sha256_hex = sha256_hex(&bytes);

        let sig_path = self.dir.join(sig_file_name(file_name));
        if !sig_path.is_file() {
            bail!(
                "updater-manifest: missing signature '{}'",
                sig_path.display()
            );
        }
        let signature = fs::read_to_string(&sig_path)
            .with_context(|| format!("reading '{}'", sig_path.display()))?
            .trim()
            .to_string();

        let sidecar_path = self.dir.join(sha256_sidecar_file_name(file_name));
        if sidecar_path.is_file() {
            let sidecar_contents = fs::read_to_string(&sidecar_path)
                .with_context(|| format!("reading '{}'", sidecar_path.display()))?;
            let sidecar_hex = parse_sha256_sidecar(&sidecar_contents).with_context(|| {
                format!(
                    "'{}' does not contain a 64-hex-digit sha256 digest",
                    sidecar_path.display()
                )
            })?;
            if sidecar_hex != sha256_hex {
                bail!(
                    "updater-manifest: sha256 mismatch for '{}' - computed {sha256_hex}, \
                     sidecar '{}' says {sidecar_hex}",
                    installer_path.display(),
                    sidecar_path.display()
                );
            }
        }

        Ok(ResolvedAsset {
            sha256_hex,
            signature,
        })
    }
}

/// One platform's `latest.json` entry (`temp/todo/11-9-contracts.md`
/// "`latest.json` schema").
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlatformEntry {
    pub url: String,
    pub signature: String,
    pub sha256: String,
}

/// The whole `latest.json` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Manifest {
    pub version: String,
    pub pub_date: String,
    pub notes: String,
    pub platforms: BTreeMap<String, PlatformEntry>,
}

/// Pure manifest assembly - given already-resolved per-platform data (no file
/// I/O here), builds the [`Manifest`] value the contract specifies.
pub struct ManifestBuilder;

impl ManifestBuilder {
    pub fn build(
        version: &str,
        pub_date: &str,
        notes: &str,
        base_url: &str,
        resolved: &[(&str, String, ResolvedAsset)],
    ) -> Manifest {
        let base_url = base_url.trim_end_matches('/');
        let mut platforms = BTreeMap::new();
        for (key, file_name, asset) in resolved {
            platforms.insert(
                (*key).to_string(),
                PlatformEntry {
                    url: format!("{base_url}/{file_name}"),
                    signature: asset.signature.clone(),
                    sha256: asset.sha256_hex.clone(),
                },
            );
        }
        Manifest {
            version: version.to_string(),
            pub_date: pub_date.to_string(),
            notes: notes.to_string(),
            platforms,
        }
    }
}

const USAGE: &str =
    "usage: cargo xtask updater-manifest --version <X.Y.Z> --dir <dir> --base-url <url> --out <file> [--notes <text>]";

struct ManifestArgs {
    version: String,
    dir: PathBuf,
    base_url: String,
    out: PathBuf,
    notes: Option<String>,
}

impl ManifestArgs {
    fn parse(args: &[String]) -> Result<Self> {
        let mut version = None;
        let mut dir = None;
        let mut base_url = None;
        let mut out = None;
        let mut notes = None;

        let mut iter = args.iter();
        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "--version" => {
                    version = Some(iter.next().context("--version needs a value")?.clone())
                }
                "--dir" => dir = Some(PathBuf::from(iter.next().context("--dir needs a value")?)),
                "--base-url" => {
                    base_url = Some(iter.next().context("--base-url needs a value")?.clone())
                }
                "--out" => out = Some(PathBuf::from(iter.next().context("--out needs a value")?)),
                "--notes" => notes = Some(iter.next().context("--notes needs a value")?.clone()),
                other => bail!("updater-manifest: unknown argument '{other}' ({USAGE})"),
            }
        }

        Ok(Self {
            version: version.with_context(|| USAGE.to_string())?,
            dir: dir.with_context(|| USAGE.to_string())?,
            base_url: base_url.with_context(|| USAGE.to_string())?,
            out: out.with_context(|| USAGE.to_string())?,
            notes,
        })
    }
}

/// RFC 3339 UTC "now" - the one real-time read, kept out of the pure
/// [`ManifestBuilder::build`] so tests supply a fixed `pub_date` instead.
fn now_rfc3339() -> Result<String> {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .context("formatting pub_date as RFC 3339")
}

/// Entry point called from `main.rs`'s `Some("updater-manifest") => ...`
/// arm. `repo_root` is accepted (unused) for signature parity with every
/// other xtask subcommand module (`version::run`) - `updater-manifest` takes
/// its installer directory and output path explicitly via `--dir`/`--out`
/// instead.
pub fn run(_repo_root: &Path, args: &[String]) -> Result<i32> {
    let opts = ManifestArgs::parse(args)?;
    let installer_dir = InstallerDir { dir: &opts.dir };

    let mut resolved = Vec::with_capacity(PLATFORM_KEYS.len());
    for (key, file_name) in expected_assets(&opts.version) {
        let asset = installer_dir.resolve(&file_name)?;
        resolved.push((key, file_name, asset));
    }

    let pub_date = now_rfc3339()?;
    let manifest = ManifestBuilder::build(
        &opts.version,
        &pub_date,
        opts.notes.as_deref().unwrap_or(""),
        &opts.base_url,
        &resolved,
    );

    let json = serde_json::to_string_pretty(&manifest).context("serializing latest.json")?;
    if let Some(parent) = opts.out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating '{}'", parent.display()))?;
        }
    }
    fs::write(&opts.out, format!("{json}\n"))
        .with_context(|| format!("writing '{}'", opts.out.display()))?;
    eprintln!(
        "updater-manifest: wrote '{}' for version {}",
        opts.out.display(),
        opts.version
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- expected_assets / sig / sidecar naming ------------------------------

    #[test]
    fn expected_assets_match_the_contract_names_and_keys() {
        let assets = expected_assets("1.2.3");
        assert_eq!(
            assets,
            [
                (
                    "windows-x86_64-nsis",
                    "arcane-uplink_1.2.3_windows_x86_64-setup.exe".to_string()
                ),
                (
                    "linux-x86_64-deb",
                    "arcane-uplink_1.2.3_linux_amd64.deb".to_string()
                ),
                (
                    "linux-x86_64-rpm",
                    "arcane-uplink_1.2.3_linux_x86_64.rpm".to_string()
                ),
                (
                    "linux-x86_64-appimage",
                    "arcane-uplink_1.2.3_linux_x86_64.AppImage".to_string()
                ),
            ]
        );
    }

    #[test]
    fn sig_and_sidecar_names_append_rather_than_replace_extension() {
        assert_eq!(
            sig_file_name("arcane-uplink_1.2.3_linux_amd64.deb"),
            "arcane-uplink_1.2.3_linux_amd64.deb.sig"
        );
        assert_eq!(
            sha256_sidecar_file_name("arcane-uplink_1.2.3_linux_amd64.deb"),
            "arcane-uplink_1.2.3_linux_amd64.deb.sha256"
        );
    }

    // -- sha256 -----------------------------------------------------------

    #[test]
    fn sha256_hex_matches_a_known_vector() {
        // sha256("") - the standard empty-input test vector.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn parse_sha256_sidecar_accepts_certutil_and_sha256sum_shapes() {
        let hex = "a".repeat(64);
        // certutil: bare hex line.
        assert_eq!(
            parse_sha256_sidecar(&format!("{}\n", hex.to_uppercase())),
            Some(hex.clone())
        );
        // sha256sum: "<hex>  <filename>".
        assert_eq!(
            parse_sha256_sidecar(&format!("{hex}  arcane-uplink_1.0.0_linux_amd64.deb\n")),
            Some(hex.clone())
        );
    }

    #[test]
    fn parse_sha256_sidecar_rejects_non_hex_or_wrong_length() {
        assert_eq!(parse_sha256_sidecar(""), None);
        assert_eq!(parse_sha256_sidecar("not-hex\n"), None);
        assert_eq!(parse_sha256_sidecar(&"a".repeat(63)), None);
    }

    // -- ManifestBuilder::build (pure) ---------------------------------------

    #[test]
    fn build_produces_exact_json_fields() {
        let resolved = vec![
            (
                "windows-x86_64-nsis",
                "arcane-uplink_1.0.0_windows_x86_64-setup.exe".to_string(),
                ResolvedAsset {
                    sha256_hex: "aa".repeat(32),
                    signature: "sig-windows".to_string(),
                },
            ),
            (
                "linux-x86_64-deb",
                "arcane-uplink_1.0.0_linux_amd64.deb".to_string(),
                ResolvedAsset {
                    sha256_hex: "bb".repeat(32),
                    signature: "sig-deb".to_string(),
                },
            ),
        ];
        let manifest = ManifestBuilder::build(
            "1.0.0",
            "2026-09-21T00:00:00Z",
            "release notes",
            "https://example.test/downloads/v1.0.0",
            &resolved,
        );

        assert_eq!(manifest.version, "1.0.0");
        assert_eq!(manifest.pub_date, "2026-09-21T00:00:00Z");
        assert_eq!(manifest.notes, "release notes");
        assert_eq!(manifest.platforms.len(), 2);

        let windows = &manifest.platforms["windows-x86_64-nsis"];
        assert_eq!(
            windows.url,
            "https://example.test/downloads/v1.0.0/arcane-uplink_1.0.0_windows_x86_64-setup.exe"
        );
        assert_eq!(windows.signature, "sig-windows");
        assert_eq!(windows.sha256, "aa".repeat(32));

        let json = serde_json::to_value(&manifest).unwrap();
        assert_eq!(json["version"], "1.0.0");
        assert_eq!(json["pub_date"], "2026-09-21T00:00:00Z");
        assert_eq!(json["notes"], "release notes");
        assert_eq!(
            json["platforms"]["linux-x86_64-deb"]["signature"],
            "sig-deb"
        );
    }

    #[test]
    fn build_trims_a_trailing_slash_on_base_url() {
        let resolved = vec![(
            "linux-x86_64-rpm",
            "arcane-uplink_1.0.0_linux_x86_64.rpm".to_string(),
            ResolvedAsset {
                sha256_hex: "cc".repeat(32),
                signature: "sig-rpm".to_string(),
            },
        )];
        let manifest = ManifestBuilder::build(
            "1.0.0",
            "2026-09-21T00:00:00Z",
            "",
            "https://example.test/",
            &resolved,
        );
        assert_eq!(
            manifest.platforms["linux-x86_64-rpm"].url,
            "https://example.test/arcane-uplink_1.0.0_linux_x86_64.rpm"
        );
    }

    // -- ManifestArgs::parse (pure) -------------------------------------------

    #[test]
    fn parse_reads_every_flag_including_optional_notes() {
        let args: Vec<String> = [
            "--version",
            "1.2.3",
            "--dir",
            "dist",
            "--base-url",
            "https://example.test",
            "--out",
            "latest.json",
            "--notes",
            "hello world",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = ManifestArgs::parse(&args).unwrap();
        assert_eq!(parsed.version, "1.2.3");
        assert_eq!(parsed.dir, PathBuf::from("dist"));
        assert_eq!(parsed.base_url, "https://example.test");
        assert_eq!(parsed.out, PathBuf::from("latest.json"));
        assert_eq!(parsed.notes.as_deref(), Some("hello world"));
    }

    #[test]
    fn parse_notes_is_optional() {
        let args: Vec<String> = [
            "--version",
            "1.2.3",
            "--dir",
            "dist",
            "--base-url",
            "https://example.test",
            "--out",
            "latest.json",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(ManifestArgs::parse(&args).unwrap().notes, None);
    }

    #[test]
    fn parse_fails_when_a_required_flag_is_missing() {
        let args: Vec<String> = ["--version", "1.2.3"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(ManifestArgs::parse(&args).is_err());
    }

    // -- InstallerDir::resolve (I/O edge, temp dir fixtures) ------------------

    fn write_fixture_installer(dir: &Path, file_name: &str, bytes: &[u8]) -> String {
        fs::write(dir.join(file_name), bytes).unwrap();
        sha256_hex(bytes)
    }

    #[test]
    fn resolve_reads_sha256_and_trims_the_signature() {
        let dir = tempfile::tempdir().unwrap();
        let file_name = "arcane-uplink_1.0.0_linux_amd64.deb";
        let want_sha = write_fixture_installer(dir.path(), file_name, b"installer bytes");
        fs::write(dir.path().join(sig_file_name(file_name)), "sig-text\n").unwrap();

        let installer_dir = InstallerDir { dir: dir.path() };
        let resolved = installer_dir.resolve(file_name).unwrap();
        assert_eq!(resolved.sha256_hex, want_sha);
        assert_eq!(resolved.signature, "sig-text");
    }

    #[test]
    fn resolve_fails_on_a_missing_installer() {
        let dir = tempfile::tempdir().unwrap();
        let installer_dir = InstallerDir { dir: dir.path() };
        let err = installer_dir
            .resolve("arcane-uplink_1.0.0_linux_amd64.deb")
            .unwrap_err();
        assert!(err.to_string().contains("missing installer"));
    }

    #[test]
    fn resolve_fails_on_a_missing_signature() {
        let dir = tempfile::tempdir().unwrap();
        let file_name = "arcane-uplink_1.0.0_linux_amd64.deb";
        write_fixture_installer(dir.path(), file_name, b"installer bytes");

        let installer_dir = InstallerDir { dir: dir.path() };
        let err = installer_dir.resolve(file_name).unwrap_err();
        assert!(err.to_string().contains("missing signature"));
    }

    #[test]
    fn resolve_fails_when_the_sha256_sidecar_disagrees() {
        let dir = tempfile::tempdir().unwrap();
        let file_name = "arcane-uplink_1.0.0_linux_amd64.deb";
        write_fixture_installer(dir.path(), file_name, b"installer bytes");
        fs::write(dir.path().join(sig_file_name(file_name)), "sig-text").unwrap();
        fs::write(
            dir.path().join(sha256_sidecar_file_name(file_name)),
            format!("{}  {file_name}\n", "0".repeat(64)),
        )
        .unwrap();

        let installer_dir = InstallerDir { dir: dir.path() };
        let err = installer_dir.resolve(file_name).unwrap_err();
        assert!(err.to_string().contains("sha256 mismatch"));
    }

    #[test]
    fn resolve_accepts_a_matching_sha256_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let file_name = "arcane-uplink_1.0.0_linux_amd64.deb";
        let want_sha = write_fixture_installer(dir.path(), file_name, b"installer bytes");
        fs::write(dir.path().join(sig_file_name(file_name)), "sig-text").unwrap();
        fs::write(
            dir.path().join(sha256_sidecar_file_name(file_name)),
            format!("{}  {file_name}\n", want_sha.to_uppercase()),
        )
        .unwrap();

        let installer_dir = InstallerDir { dir: dir.path() };
        let resolved = installer_dir.resolve(file_name).unwrap();
        assert_eq!(resolved.sha256_hex, want_sha);
    }

    // -- run: wrong-version names surface as "missing installer" -------------

    #[test]
    fn run_fails_with_missing_installer_when_names_are_for_a_different_version() {
        let dir = tempfile::tempdir().unwrap();
        // Only a 0.9.0-named installer exists; asking for 1.0.0 must miss it.
        fs::write(
            dir.path().join("arcane-uplink_0.9.0_linux_amd64.deb"),
            b"installer bytes",
        )
        .unwrap();
        let out = dir.path().join("latest.json");
        let args: Vec<String> = [
            "--version",
            "1.0.0",
            "--dir",
            dir.path().to_str().unwrap(),
            "--base-url",
            "https://example.test",
            "--out",
            out.to_str().unwrap(),
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let err = run(Path::new("."), &args).unwrap_err();
        assert!(err.to_string().contains("missing installer"));
        assert!(!out.exists());
    }

    // -- run: full happy path against a temp dir with all four fixtures ------

    #[test]
    fn run_writes_a_manifest_with_all_four_platforms_present() {
        let dir = tempfile::tempdir().unwrap();
        // Expected sha256 per platform key, computed alongside the fixture
        // bytes so the assertions below never re-derive the file name logic
        // themselves.
        let mut expected_sha: BTreeMap<&str, String> = BTreeMap::new();
        for (key, file_name) in expected_assets("2.0.0") {
            let bytes = format!("bytes for {file_name}").into_bytes();
            expected_sha.insert(key, sha256_hex(&bytes));
            fs::write(dir.path().join(&file_name), &bytes).unwrap();
            fs::write(
                dir.path().join(sig_file_name(&file_name)),
                format!("sig-for-{file_name}"),
            )
            .unwrap();
        }
        let out = dir.path().join("latest.json");
        let args: Vec<String> = [
            "--version",
            "2.0.0",
            "--dir",
            dir.path().to_str().unwrap(),
            "--base-url",
            "https://example.test/downloads/v2.0.0",
            "--out",
            out.to_str().unwrap(),
            "--notes",
            "release notes",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let code = run(Path::new("."), &args).unwrap();
        assert_eq!(code, 0);

        let written = fs::read_to_string(&out).unwrap();
        let value: serde_json::Value = serde_json::from_str(&written).unwrap();
        assert_eq!(value["version"], "2.0.0");
        assert_eq!(value["notes"], "release notes");
        assert!(value["pub_date"].as_str().unwrap().ends_with('Z'));
        for key in PLATFORM_KEYS {
            assert!(
                value["platforms"][key]["url"].is_string(),
                "missing platform '{key}'"
            );
            assert_eq!(
                value["platforms"][key]["sha256"].as_str().unwrap(),
                expected_sha[key],
                "sha256 mismatch for platform '{key}'"
            );
        }
    }
}
