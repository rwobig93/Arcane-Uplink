//! Linux deb/rpm install path: the unprivileged agent stages a
//! verified package and asks systemd to run the root helper; the helper
//! trusts nothing the agent wrote.
//!
//! Agent side ([`LinuxPackageInstaller`], runs as `arcane-uplink` under
//! `ProtectSystem=strict`):
//! - a running unit is never ended and has no deadline: past
//!   [`OVERDUE_AFTER`] the status only says that it still runs, and an agent
//!   that restarts meanwhile goes on following it;
//! - the package format comes from the package DB ([`detect_format`]:
//!   `dpkg -S` / `rpm -qf` on the agent binary, owner must be exactly the
//!   `arcane-uplink` package); AppImage / tarball installs and any agent not
//!   running as the service account stay notify-only;
//! - [`super::download::PackageDownloader`] verifies into [`STAGING_DIR`];
//!   the installer writes [`REQUEST_FILE`] next to the package and starts
//!   [`UPDATE_UNIT`] over the systemd D-Bus API ([`SystemdUnitStarter`]).
//!   polkit (`dist/linux/50-arcane-uplink.rules`) lets the service account
//!   `start` exactly that unit and nothing else.
//!
//! Root side ([`UpdateHelper`], `uplink-agent update-helper`, run only by
//! `arcane-uplink-update.service`):
//! - opens the fixed request directory with `O_NOFOLLOW` at every agent-owned
//!   level and checks every file with `fstat` on the opened descriptor
//!   (regular file, owned by the service account, single link, not group /
//!   world writable, size cap) - no path is re-resolved after the check;
//! - validates the request strictly ([`InstallRequest::validate`]: canonical
//!   semver, deb/rpm key only, the exact contract asset name, 64 hex sha256,
//!   bounded base64 signature, unknown fields refused);
//! - detects the installed format itself and requires a strictly newer
//!   version than its own (the helper is the installed binary);
//! - copies the package into a root-owned work dir and re-verifies the copy
//!   (sha256 + minisign against the embedded key) - the agent can no longer
//!   change the bytes that get installed;
//! - installs with `apt-get` / `dnf` (`rpm -U` if dnf is absent), always
//!   starts the agent unit again (deb `prerm` and rpm `%preun` stop it on
//!   upgrade and nothing else starts it), and deletes the request, the
//!   staged package and its copy on every exit path.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use nix::errno::Errno;
use nix::fcntl::{open, openat, OFlag};
use nix::sys::stat::Mode;
use nix::unistd::{geteuid, unlinkat, Uid, UnlinkatFlags, User};
use serde::{Deserialize, Serialize};
use uplink_proto::transport::policy::AGENT_SERVICE_ACCOUNT;
use zbus::{DBusError, OwnedObjectPath, OwnedVariant};

use super::checker::{asset_file_name, ReleaseChecker};
use super::download::{VerifiedPackage, MAX_PACKAGE_BYTES};
use super::installer::{InstallError, PlatformInstaller};
use super::verify::{ExpectedPackage, UpdateVerifier, VerifyError};
use crate::instance_lock::{InstanceLock, LockError};

/// The root oneshot the agent starts (`dist/linux/arcane-uplink-update.service`).
pub const UPDATE_UNIT: &str = "arcane-uplink-update.service";
/// The agent's own unit, started again by the helper after installing.
pub const AGENT_UNIT: &str = "arcane-uplink-agent.service";
/// Package name of the deb and rpm (`packageName` / `name` in the
/// `uplink-app` crate's packager and generate-rpm metadata).
pub const PACKAGE_NAME: &str = "arcane-uplink";
/// The agent's `StateDirectory=` (owned by the service account, 0700).
pub const STATE_DIR: &str = "/var/lib/arcane-uplink";
/// Sub-directory of [`STATE_DIR`] the agent stages packages in.
pub const REQUEST_SUBDIR: &str = "updates";
/// `STATE_DIR/REQUEST_SUBDIR`.
pub const STAGING_DIR: &str = "/var/lib/arcane-uplink/updates";
/// The request the agent writes and the helper reads.
pub const REQUEST_FILE: &str = "install-request.json";
/// Root-only (root-writable, 0755) copy target: the unit's `CacheDirectory=`.
pub const WORK_DIR: &str = "/var/cache/arcane-uplink-update";
/// Largest request file the helper reads.
pub const MAX_REQUEST_BYTES: u64 = 16 * 1024;
/// Longest accepted signature (a minisign `.sig` is ~430 base64 characters).
pub const MAX_SIGNATURE_CHARS: usize = 4096;
/// When a helper that still runs is reported as overdue. Beyond the 5 minutes
/// apt waits for the package manager lock ([`install_command`]).
pub const OVERDUE_AFTER: Duration = Duration::from_secs(10 * 60);

/// Held by each root helper while it installs packages, so an app update and a
/// disk health setup never do at the same time. Only root can open it.
const PACKAGE_LOCK: &str = "/run/arcane-uplink-packages.lock";

const REQUEST_TMP: &str = ".install-request.json.tmp";
const TOOL_DIRS: &[&str] = &["/usr/bin", "/usr/sbin", "/bin", "/sbin"];

// ---------------------------------------------------------------------------
// Package format + detection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageFormat {
    Deb,
    Rpm,
}

impl PackageFormat {
    /// The `latest.json` `platforms` key (11-9 contract).
    pub fn manifest_key(self) -> &'static str {
        match self {
            Self::Deb => "linux-x86_64-deb",
            Self::Rpm => "linux-x86_64-rpm",
        }
    }

    /// Only deb and rpm are installable; AppImage / Windows keys are not.
    pub fn from_manifest_key(key: &str) -> Option<Self> {
        [Self::Deb, Self::Rpm]
            .into_iter()
            .find(|format| format.manifest_key() == key)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandOutput {
    /// Exit code; `None` when killed by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// External commands (package DB queries, installers, systemctl), injectable
/// for tests. Programs are resolved from fixed system directories only.
pub trait CommandRunner: Send + Sync + 'static {
    /// Absolute path of `name` in the system tool directories, if present.
    fn locate(&self, name: &str) -> Option<PathBuf>;

    /// Runs and captures output (queries).
    fn capture(&self, program: &Path, args: &[&str]) -> std::io::Result<CommandOutput>;

    /// Runs with stdout/stderr inherited, so a helper's installer output
    /// streams straight into the journal. Returns the exit code.
    fn stream(&self, program: &Path, args: &[&str]) -> std::io::Result<Option<i32>>;
}

/// Real processes: stdin closed, `LC_ALL=C` (stable output to parse),
/// `DEBIAN_FRONTEND=noninteractive` (never a debconf prompt).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandRunner;

impl SystemCommandRunner {
    fn command(program: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .env("LC_ALL", "C")
            .env("DEBIAN_FRONTEND", "noninteractive");
        command
    }
}

impl CommandRunner for SystemCommandRunner {
    fn locate(&self, name: &str) -> Option<PathBuf> {
        TOOL_DIRS
            .iter()
            .map(|dir| Path::new(dir).join(name))
            .find(|path| path.is_file())
    }

    fn capture(&self, program: &Path, args: &[&str]) -> std::io::Result<CommandOutput> {
        let output = Self::command(program, args).output()?;
        Ok(CommandOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn stream(&self, program: &Path, args: &[&str]) -> std::io::Result<Option<i32>> {
        Ok(Self::command(program, args).status()?.code())
    }
}

/// `true` when `dpkg -S <binary>` output says exactly [`PACKAGE_NAME`] owns
/// `binary` (`arcane-uplink: /usr/bin/uplink-agent`, arch qualifier allowed).
/// Diversion lines are ignored; a path shared by several packages is not ours.
pub fn dpkg_owner_is_ours(stdout: &str, binary: &str) -> bool {
    let mut owners = stdout
        .lines()
        .filter(|line| !line.starts_with("diversion by "))
        .filter_map(|line| line.rsplit_once(": "))
        .filter(|(_, path)| path.trim_end() == binary)
        .map(|(packages, _)| packages);
    let (Some(packages), None) = (owners.next(), owners.next()) else {
        return false;
    };
    let mut names = packages.split(", ").map(str::trim);
    match (names.next(), names.next()) {
        (Some(name), None) => name.split(':').next() == Some(PACKAGE_NAME),
        _ => false,
    }
}

/// `true` when `rpm -qf --queryformat '%{NAME}\n' <binary>` named
/// [`PACKAGE_NAME`] and no other package. The name repeats while the database
/// lists two versions of it, as it does when an upgrade or reinstall restarts
/// the agent.
pub fn rpm_owner_is_ours(stdout: &str) -> bool {
    let mut names = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .peekable();
    names.peek().is_some() && names.all(|name| name == PACKAGE_NAME)
}

/// Package format that installed `binary`, from the package DB. `None` =
/// not package-managed by us (AppImage, tarball, dev build) or not x86_64
/// (the manifest only carries x86_64 packages): notify-only.
pub fn detect_format(runner: &dyn CommandRunner, binary: &Path) -> Option<PackageFormat> {
    if !cfg!(target_arch = "x86_64") {
        return None;
    }
    let binary = binary.to_str()?;
    if let Some(dpkg) = runner.locate("dpkg") {
        if let Ok(out) = runner.capture(&dpkg, &["-S", binary]) {
            if out.success() && dpkg_owner_is_ours(&out.stdout, binary) {
                return Some(PackageFormat::Deb);
            }
        }
    }
    if let Some(rpm) = runner.locate("rpm") {
        if let Ok(out) = runner.capture(&rpm, &["-qf", "--queryformat", "%{NAME}\\n", binary]) {
            if out.success() && rpm_owner_is_ours(&out.stdout) {
                return Some(PackageFormat::Rpm);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Request file
// ---------------------------------------------------------------------------

/// `install-request.json`, written by the agent, validated by the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallRequest {
    pub version: String,
    pub platform_key: String,
    pub file_name: String,
    pub sha256: String,
    pub signature: String,
}

/// A request that passed [`InstallRequest::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedRequest {
    pub version: semver::Version,
    pub format: PackageFormat,
    pub expected: ExpectedPackage,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    #[error("install request is not valid JSON of the expected shape: {0}")]
    Malformed(String),
    #[error("install request version '{0}' is not a canonical semver version")]
    Version(String),
    #[error("install request platform '{0}' is not an installable Linux package")]
    Platform(String),
    #[error("install request file name '{got}' is not the release asset '{want}'")]
    FileName { got: String, want: String },
    #[error("install request sha256 is not 64 lowercase hex digits")]
    Sha256,
    #[error("install request signature is empty, too long or not base64")]
    Signature,
}

impl InstallRequest {
    /// The request for a package the agent already verified.
    pub fn for_package(package: &VerifiedPackage) -> Self {
        Self {
            version: package.version().to_string(),
            platform_key: package.platform_key().to_string(),
            file_name: package.file_name().to_string(),
            sha256: package.sha256_hex().to_ascii_lowercase(),
            signature: package.signature().split_whitespace().collect(),
        }
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, RequestError> {
        serde_json::from_slice(bytes).map_err(|err| RequestError::Malformed(err.to_string()))
    }

    /// Strict validation; the file name must be exactly the contract asset
    /// name for this platform key and version (so it is a plain file name).
    pub fn validate(&self) -> Result<ValidatedRequest, RequestError> {
        let version = semver::Version::parse(&self.version)
            .ok()
            .filter(|v| v.to_string() == self.version)
            .ok_or_else(|| RequestError::Version(self.version.clone()))?;
        let format = PackageFormat::from_manifest_key(&self.platform_key)
            .ok_or_else(|| RequestError::Platform(self.platform_key.clone()))?;
        let want = asset_file_name(format.manifest_key(), &version)
            .ok_or_else(|| RequestError::Platform(self.platform_key.clone()))?;
        if self.file_name != want {
            return Err(RequestError::FileName {
                got: self.file_name.clone(),
                want,
            });
        }
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(RequestError::Sha256);
        }
        if self.signature.is_empty()
            || self.signature.len() > MAX_SIGNATURE_CHARS
            || !self
                .signature
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            return Err(RequestError::Signature);
        }
        Ok(ValidatedRequest {
            version,
            format,
            expected: ExpectedPackage {
                file_name: self.file_name.clone(),
                sha256_hex: self.sha256.clone(),
                signature: self.signature.clone(),
            },
        })
    }
}

// ---------------------------------------------------------------------------
// Agent side
// ---------------------------------------------------------------------------

/// Where a oneshot unit stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnitState {
    /// Waiting to start, running or being stopped.
    Active,
    /// Not running; the systemd `Result` of its last run (`success` when there
    /// was none since boot) and the exit status of its main process.
    Ended { result: String, status: i32 },
}

impl UnitState {
    /// A unit that waits for its dependencies is `inactive` with a job.
    fn new(active_state: &str, has_job: bool, result: String, status: i32) -> Self {
        if has_job || !matches!(active_state, "inactive" | "failed") {
            Self::Active
        } else {
            Self::Ended { result, status }
        }
    }
}

/// How a unit is installed and whether it runs, in systemd's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitFile {
    /// `LoadState`.
    pub load: String,
    /// `ActiveState`.
    pub active: String,
    /// `UnitFileState`; empty without a unit file.
    pub file: String,
}

impl UnitFile {
    pub fn is_installed(&self) -> bool {
        self.load != "not-found"
    }

    pub fn is_masked(&self) -> bool {
        self.load == "masked" || self.file.starts_with("masked")
    }

    /// Runs now and after the next start of the computer.
    pub fn is_turned_on(&self) -> bool {
        self.active == "active" && self.file.starts_with("enabled")
    }
}

/// Starts a unit and tells where it stands.
#[async_trait]
pub trait UnitStarter: Send + Sync + 'static {
    /// Queues the start and returns; [`InstallError::NotAllowed`] when the
    /// system refused it.
    async fn start_unit(&self, unit: &str) -> Result<(), InstallError>;

    async fn unit_state(&self, unit: &str) -> Result<UnitState, InstallError>;

    async fn unit_file(&self, unit: &str) -> Result<UnitFile, InstallError>;
}

const SYSTEMD_BUS_NAME: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";
const SYSTEMD_UNIT: &str = "org.freedesktop.systemd1.Unit";
const SYSTEMD_SERVICE: &str = "org.freedesktop.systemd1.Service";
/// Longest wait for one answer about a unit; systemd is silent while it reloads.
const STATE_TIMEOUT: Duration = Duration::from_secs(10);
/// What systemd answers when polkit does not allow a call. The second one
/// means an administrator could allow it interactively, which a service
/// cannot do.
const AUTHORIZATION_ERRORS: [&str; 2] = [
    "org.freedesktop.DBus.Error.AccessDenied",
    "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired",
];

/// The error for a `StartUnit` call that failed with the D-Bus error `name`
/// (`None` = no answer from systemd).
/// The D-Bus name of an error reply. zbus reports the standard names, such as
/// `AccessDenied`, as `FDO` and only the others as `MethodError`.
fn error_name(err: &zbus::Error) -> Option<String> {
    match err {
        zbus::Error::MethodError(name, _, _) => Some(name.to_string()),
        zbus::Error::FDO(standard) => Some(standard.name().to_string()),
        _ => None,
    }
}

fn start_error(unit: &str, name: Option<&str>, detail: &str) -> InstallError {
    if name.is_some_and(|name| AUTHORIZATION_ERRORS.contains(&name)) {
        InstallError::NotAllowed(format!(
            "starting {unit} was refused: {detail} (needs the polkit rule in \
             /usr/share/polkit-1/rules.d/50-arcane-uplink.rules; polkit 0.105, \
             e.g. on Ubuntu 22.04, ignores .rules files and refuses this - \
             install the package in {STAGING_DIR} manually \
             with `sudo apt install` or `sudo dnf install` instead)"
        ))
    } else {
        failed(format!("starting {unit} failed: {detail}"))
    }
}

/// systemd over the system bus (`zbus`, as `polkit.rs`).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemdUnitStarter;

async fn system_bus() -> Result<zbus::Connection, InstallError> {
    zbus::Connection::system()
        .await
        .map_err(|err| failed(format!("system bus unavailable: {err}")))
}

async fn get_property<T>(
    connection: &zbus::Connection,
    path: &str,
    interface: &str,
    name: &str,
) -> zbus::Result<T>
where
    T: TryFrom<OwnedVariant>,
    T::Error: Into<zbus::Error>,
{
    let value: OwnedVariant = connection
        .call_method(
            Some(SYSTEMD_BUS_NAME),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(interface, name),
        )
        .await?
        .body()
        .deserialize()?;
    T::try_from(value).map_err(Into::into)
}

/// The object path of `unit`. LoadUnit, not GetUnit: an inactive, successful
/// oneshot may already be garbage-collected (failed units are kept), and a
/// freshly loaded unit reports `success`.
async fn load_unit(connection: &zbus::Connection, unit: &str) -> zbus::Result<OwnedObjectPath> {
    connection
        .call_method(
            Some(SYSTEMD_BUS_NAME),
            SYSTEMD_PATH,
            Some(SYSTEMD_MANAGER),
            "LoadUnit",
            &(unit,),
        )
        .await?
        .body()
        .deserialize()
}

impl SystemdUnitStarter {
    async fn read_state(unit: &str) -> Result<UnitState, InstallError> {
        let connection = system_bus().await?;
        let read = async {
            let path = load_unit(&connection, unit).await?;
            let path = path.as_str();
            // ActiveState first: a start in between then shows as a job.
            let active: String =
                get_property(&connection, path, SYSTEMD_UNIT, "ActiveState").await?;
            let (job, _): (u32, OwnedObjectPath) =
                get_property(&connection, path, SYSTEMD_UNIT, "Job").await?;
            let result: String = get_property(&connection, path, SYSTEMD_SERVICE, "Result").await?;
            let status: i32 =
                get_property(&connection, path, SYSTEMD_SERVICE, "ExecMainStatus").await?;
            Ok::<_, zbus::Error>(UnitState::new(&active, job != 0, result, status))
        };
        read.await
            .map_err(|err| failed(format!("reading {unit} failed: {err}")))
    }

    async fn read_file(unit: &str) -> Result<UnitFile, InstallError> {
        let connection = system_bus().await?;
        let read = async {
            let path = load_unit(&connection, unit).await?;
            let property = |name| get_property(&connection, path.as_str(), SYSTEMD_UNIT, name);
            Ok::<_, zbus::Error>(UnitFile {
                load: property("LoadState").await?,
                active: property("ActiveState").await?,
                file: property("UnitFileState").await?,
            })
        };
        read.await
            .map_err(|err| failed(format!("reading {unit} failed: {err}")))
    }
}

#[async_trait]
impl UnitStarter for SystemdUnitStarter {
    async fn start_unit(&self, unit: &str) -> Result<(), InstallError> {
        system_bus()
            .await?
            .call_method(
                Some(SYSTEMD_BUS_NAME),
                SYSTEMD_PATH,
                Some(SYSTEMD_MANAGER),
                "StartUnit",
                &(unit, "replace"),
            )
            .await
            .map(drop)
            .map_err(|err| start_error(unit, error_name(&err).as_deref(), &err.to_string()))
    }

    async fn unit_state(&self, unit: &str) -> Result<UnitState, InstallError> {
        tokio::time::timeout(STATE_TIMEOUT, Self::read_state(unit))
            .await
            .map_err(|_| failed(format!("reading {unit} timed out")))?
    }

    async fn unit_file(&self, unit: &str) -> Result<UnitFile, InstallError> {
        tokio::time::timeout(STATE_TIMEOUT, Self::read_file(unit))
            .await
            .map_err(|_| failed(format!("reading {unit} timed out")))?
    }
}

/// `true` when this process runs as the agent service account - only the
/// systemd service can use the root helper (polkit is scoped to that user).
pub fn runs_as_service_account(user_name: Option<&str>) -> bool {
    user_name == Some(AGENT_SERVICE_ACCOUNT)
}

/// The Linux installer for this process, or `None` (notify-only).
pub fn platform_installer() -> Option<Arc<dyn PlatformInstaller>> {
    let user = User::from_uid(geteuid())
        .ok()
        .flatten()
        .map(|user| user.name);
    if !runs_as_service_account(user.as_deref()) {
        return None;
    }
    let binary = std::env::current_exe().ok()?;
    let Some(format) = detect_format(&SystemCommandRunner, &binary) else {
        tracing::info!(
            binary = %binary.display(),
            "agent is not installed from the arcane-uplink deb/rpm; updates are notify-only"
        );
        return None;
    };
    tracing::info!(
        package = format.manifest_key(),
        "update installs use {UPDATE_UNIT}"
    );
    Some(Arc::new(LinuxPackageInstaller::new(
        format,
        PathBuf::from(STAGING_DIR),
        Arc::new(SystemdUnitStarter),
    )))
}

pub struct LinuxPackageInstaller {
    format: PackageFormat,
    staging: PathBuf,
    starter: Arc<dyn UnitStarter>,
}

impl LinuxPackageInstaller {
    pub fn new(format: PackageFormat, staging: PathBuf, starter: Arc<dyn UnitStarter>) -> Self {
        Self {
            format,
            staging,
            starter,
        }
    }

    fn write_request(dir: &Path, request: &InstallRequest) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(request).map_err(std::io::Error::other)?;
        let tmp = dir.join(REQUEST_TMP);
        let _ = std::fs::remove_file(&tmp);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, dir.join(REQUEST_FILE))
    }
}

fn failed(message: impl std::fmt::Display) -> InstallError {
    InstallError::Failed(message.to_string())
}

#[async_trait]
impl PlatformInstaller for LinuxPackageInstaller {
    fn manifest_key(&self) -> Option<&'static str> {
        Some(self.format.manifest_key())
    }

    /// Creates the staging dir 0700; refuses a symlink, a non-directory, a
    /// foreign owner or group/other access.
    fn staging_dir(&self) -> Result<PathBuf, InstallError> {
        match std::fs::DirBuilder::new().mode(0o700).create(&self.staging) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(failed(format!(
                    "creating {} failed: {err}",
                    self.staging.display()
                )))
            }
        }
        let meta = std::fs::symlink_metadata(&self.staging).map_err(failed)?;
        let facts = FileFacts::of(&meta);
        let label = self.staging.display().to_string();
        check_dir(&label, &facts, geteuid().as_raw(), geteuid().as_raw()).map_err(failed)?;
        if facts.mode & 0o077 != 0 {
            return Err(failed(format!("{label} must not be accessible to others")));
        }
        Ok(self.staging.clone())
    }

    async fn install(&self, package: VerifiedPackage) -> Result<(), InstallError> {
        if package.platform_key() != self.format.manifest_key() {
            return Err(failed(format!(
                "package {} is for {}, this install is {}",
                package.file_name(),
                package.platform_key(),
                self.format.manifest_key()
            )));
        }
        if package.path().parent() != Some(self.staging.as_path()) {
            return Err(failed("package is not in the staging directory"));
        }
        let request = InstallRequest::for_package(&package);
        request.validate().map_err(failed)?;
        let dir = self.staging.clone();
        let write = request.clone();
        tokio::task::spawn_blocking(move || Self::write_request(&dir, &write))
            .await
            .map_err(failed)?
            .map_err(|err| failed(format!("writing the install request failed: {err}")))?;
        tracing::info!(version = %package.version(), "starting {UPDATE_UNIT}");
        let mut end = self.starter.start_unit(UPDATE_UNIT).await;
        // A start without an answer can still have started the unit.
        if end.is_ok()
            || matches!(
                self.starter.unit_state(UPDATE_UNIT).await,
                Ok(UnitState::Active)
            )
        {
            // On success the package upgrade stops this agent before (or while)
            // this returns; the helper starts the new version.
            end = self.wait_end().await;
        }
        if end.is_err() {
            let _ = std::fs::remove_file(self.staging.join(REQUEST_FILE));
        }
        end
    }

    async fn ended(&self) -> Option<Result<(), InstallError>> {
        match self.starter.unit_state(UPDATE_UNIT).await {
            Ok(UnitState::Active) => None,
            Ok(UnitState::Ended { result, .. }) if result == "success" => Some(Ok(())),
            Ok(UnitState::Ended { result, .. }) => Some(Err(failed(format!(
                "the update helper failed ({result}); see `journalctl -u {UPDATE_UNIT}`"
            )))),
            Err(err) => {
                tracing::debug!(%err, "the state of {UPDATE_UNIT} is unknown; asking again");
                None
            }
        }
    }

    fn overdue_after(&self) -> Option<Duration> {
        Some(OVERDUE_AFTER)
    }
}

// ---------------------------------------------------------------------------
// Root helper
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum HelperError {
    #[error("the update helper must run as root (arcane-uplink-update.service)")]
    NotRoot,
    #[error("service account '{0}' not found")]
    NoServiceAccount(String),
    #[error("{0} is a symlink")]
    Symlink(String),
    #[error("{0} is not a directory")]
    NotADirectory(String),
    #[error("{0} is not a regular file")]
    NotARegularFile(String),
    #[error("{path} is owned by uid {uid}, expected {expected}")]
    WrongOwner {
        path: String,
        uid: u32,
        expected: u32,
    },
    #[error("{0} is group- or world-writable")]
    Writable(String),
    #[error("{0} has more than one hard link")]
    HardLinked(String),
    #[error("{path} exceeds {max} bytes")]
    TooLarge { path: String, max: u64 },
    #[error("{path}: {message}")]
    Io { path: String, message: String },
    #[error(transparent)]
    Request(#[from] RequestError),
    #[error("this agent is not installed from the {PACKAGE_NAME} deb/rpm")]
    NotPackageManaged,
    #[error("request is for {requested}, but the installed package is {installed}")]
    FormatMismatch {
        requested: &'static str,
        installed: &'static str,
    },
    #[error("{requested} is not newer than the installed {installed}")]
    NotNewer {
        requested: String,
        installed: String,
    },
    #[error(transparent)]
    Verify(#[from] VerifyError),
    #[error("no installer found ({0})")]
    InstallerMissing(&'static str),
    #[error("{program} failed (exit {code:?})")]
    InstallFailed { program: String, code: Option<i32> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Regular,
    Directory,
    Symlink,
    Other,
}

/// The `fstat` facts the helper decides on (injectable for tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFacts {
    pub kind: FileKind,
    pub uid: u32,
    pub mode: u32,
    pub nlink: u64,
    pub len: u64,
}

impl FileFacts {
    pub fn of(meta: &std::fs::Metadata) -> Self {
        let file_type = meta.file_type();
        let kind = if file_type.is_symlink() {
            FileKind::Symlink
        } else if file_type.is_dir() {
            FileKind::Directory
        } else if file_type.is_file() {
            FileKind::Regular
        } else {
            FileKind::Other
        };
        Self {
            kind,
            uid: meta.uid(),
            mode: meta.mode() & 0o7777,
            nlink: meta.nlink(),
            len: meta.len(),
        }
    }
}

/// A directory owned by `owner` (or root), not group/world writable.
pub fn check_dir(path: &str, facts: &FileFacts, owner: u32, root: u32) -> Result<(), HelperError> {
    match facts.kind {
        FileKind::Directory => {}
        FileKind::Symlink => return Err(HelperError::Symlink(path.into())),
        _ => return Err(HelperError::NotADirectory(path.into())),
    }
    if facts.uid != owner && facts.uid != root {
        return Err(HelperError::WrongOwner {
            path: path.into(),
            uid: facts.uid,
            expected: owner,
        });
    }
    if facts.mode & 0o022 != 0 {
        return Err(HelperError::Writable(path.into()));
    }
    Ok(())
}

/// A regular file owned by exactly `owner`, one link, not group/world
/// writable, at most `max` bytes.
pub fn check_file(path: &str, facts: &FileFacts, owner: u32, max: u64) -> Result<(), HelperError> {
    match facts.kind {
        FileKind::Regular => {}
        FileKind::Symlink => return Err(HelperError::Symlink(path.into())),
        _ => return Err(HelperError::NotARegularFile(path.into())),
    }
    if facts.uid != owner {
        return Err(HelperError::WrongOwner {
            path: path.into(),
            uid: facts.uid,
            expected: owner,
        });
    }
    if facts.mode & 0o022 != 0 {
        return Err(HelperError::Writable(path.into()));
    }
    if facts.nlink != 1 {
        return Err(HelperError::HardLinked(path.into()));
    }
    if facts.len > max {
        return Err(HelperError::TooLarge {
            path: path.into(),
            max,
        });
    }
    Ok(())
}

fn open_error(path: &Path, errno: Errno) -> HelperError {
    let label = path.display().to_string();
    match errno {
        Errno::ELOOP => HelperError::Symlink(label),
        // `O_DIRECTORY | O_NOFOLLOW` on a symlink is ENOTDIR on Linux; the
        // lstat only picks the message, the open already refused it.
        Errno::ENOTDIR
            if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) =>
        {
            HelperError::Symlink(label)
        }
        Errno::ENOTDIR => HelperError::NotADirectory(label),
        other => HelperError::Io {
            path: label,
            message: std::io::Error::from(other).to_string(),
        },
    }
}

fn io_error(path: &Path, err: impl std::fmt::Display) -> HelperError {
    HelperError::Io {
        path: path.display().to_string(),
        message: err.to_string(),
    }
}

const DIR_FLAGS: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_DIRECTORY)
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_CLOEXEC);

/// An open directory checked by `fstat`; children are opened relative to it
/// with `O_NOFOLLOW`, so nothing is re-resolved by path after the check.
struct TrustedDir {
    dir: File,
    path: PathBuf,
}

impl TrustedDir {
    fn open(path: &Path, owner: u32, root: u32) -> Result<Self, HelperError> {
        let fd = open(path, DIR_FLAGS, Mode::empty()).map_err(|e| open_error(path, e))?;
        Self::checked(File::from(fd), path.to_path_buf(), owner, root)
    }

    fn child_dir(&self, name: &str, owner: u32, root: u32) -> Result<Self, HelperError> {
        let path = self.path.join(name);
        let fd =
            openat(&self.dir, name, DIR_FLAGS, Mode::empty()).map_err(|e| open_error(&path, e))?;
        Self::checked(File::from(fd), path, owner, root)
    }

    fn checked(dir: File, path: PathBuf, owner: u32, root: u32) -> Result<Self, HelperError> {
        let meta = dir.metadata().map_err(|e| io_error(&path, e))?;
        check_dir(
            &path.display().to_string(),
            &FileFacts::of(&meta),
            owner,
            root,
        )?;
        Ok(Self { dir, path })
    }

    /// Opens a child file without following symlinks or blocking on a FIFO,
    /// then checks the opened descriptor.
    fn open_file(&self, name: &str, owner: u32, max: u64) -> Result<File, HelperError> {
        let path = self.path.join(name);
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
        let fd = openat(&self.dir, name, flags, Mode::empty()).map_err(|e| open_error(&path, e))?;
        let file = File::from(fd);
        let meta = file.metadata().map_err(|e| io_error(&path, e))?;
        check_file(
            &path.display().to_string(),
            &FileFacts::of(&meta),
            owner,
            max,
        )?;
        Ok(file)
    }

    fn create_file(&self, name: &str) -> Result<File, HelperError> {
        let path = self.path.join(name);
        let flags =
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let mode = Mode::from_bits_truncate(0o644);
        let fd = openat(&self.dir, name, flags, mode).map_err(|e| open_error(&path, e))?;
        Ok(File::from(fd))
    }

    /// Unlinks a child entry (never follows; missing is fine).
    fn remove(&self, name: &str) {
        match unlinkat(&self.dir, name, UnlinkatFlags::NoRemoveDir) {
            Ok(()) | Err(Errno::ENOENT) => {}
            Err(err) => {
                tracing::warn!(path = %self.path.join(name).display(), %err, "cleanup failed")
            }
        }
    }
}

/// Where the helper looks and whom it trusts (fixed in production,
/// temporary directories and the test uid in tests).
#[derive(Debug, Clone)]
pub struct HelperConfig {
    /// [`STATE_DIR`].
    pub state_root: PathBuf,
    /// [`WORK_DIR`].
    pub work_dir: PathBuf,
    /// The service account's uid: the only accepted owner of staged files.
    pub agent_uid: u32,
    /// Accepted owner of the work dir (and of agent dirs, besides the agent).
    pub root_uid: u32,
    /// The installed version (the helper is the installed binary).
    pub installed: semver::Version,
    /// Binary whose owning package decides the format.
    pub binary: PathBuf,
}

/// What a successful run installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperOutcome {
    pub version: semver::Version,
    pub format: PackageFormat,
}

pub struct UpdateHelper {
    config: HelperConfig,
    verifier: UpdateVerifier,
    runner: Arc<dyn CommandRunner>,
}

impl UpdateHelper {
    pub fn new(
        config: HelperConfig,
        verifier: UpdateVerifier,
        runner: Arc<dyn CommandRunner>,
    ) -> Self {
        Self {
            config,
            verifier,
            runner,
        }
    }

    /// Production wiring: must be root; fixed paths; embedded release key.
    pub fn production() -> anyhow::Result<Self> {
        if !geteuid().is_root() {
            return Err(HelperError::NotRoot.into());
        }
        let agent = User::from_name(AGENT_SERVICE_ACCOUNT)
            .ok()
            .flatten()
            .ok_or_else(|| HelperError::NoServiceAccount(AGENT_SERVICE_ACCOUNT.into()))?;
        Ok(Self::new(
            HelperConfig {
                state_root: PathBuf::from(STATE_DIR),
                work_dir: PathBuf::from(WORK_DIR),
                agent_uid: agent.uid.as_raw(),
                root_uid: Uid::effective().as_raw(),
                installed: ReleaseChecker::agent_version(),
                binary: std::env::current_exe().context("resolving the helper binary")?,
            },
            UpdateVerifier::embedded()?,
            Arc::new(SystemCommandRunner),
        ))
    }

    /// Validates, copies, re-verifies and installs the staged request. The
    /// request and staged package are removed on every exit path.
    pub fn run(&self) -> Result<HelperOutcome, HelperError> {
        let c = &self.config;
        let state = TrustedDir::open(&c.state_root, c.agent_uid, c.root_uid)?;
        let staging = state.child_dir(REQUEST_SUBDIR, c.agent_uid, c.root_uid)?;
        let mut staged = vec![REQUEST_FILE.to_string()];
        let result = self.run_staged(&staging, &mut staged);
        for name in &staged {
            staging.remove(name);
        }
        result
    }

    fn run_staged(
        &self,
        staging: &TrustedDir,
        staged: &mut Vec<String>,
    ) -> Result<HelperOutcome, HelperError> {
        let c = &self.config;
        let mut bytes = Vec::new();
        staging
            .open_file(REQUEST_FILE, c.agent_uid, MAX_REQUEST_BYTES)?
            .take(MAX_REQUEST_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| io_error(&staging.path.join(REQUEST_FILE), e))?;
        if bytes.len() as u64 > MAX_REQUEST_BYTES {
            return Err(HelperError::TooLarge {
                path: staging.path.join(REQUEST_FILE).display().to_string(),
                max: MAX_REQUEST_BYTES,
            });
        }
        let request = InstallRequest::parse(&bytes)?.validate()?;
        staged.push(request.expected.file_name.clone());

        let installed_format =
            detect_format(self.runner.as_ref(), &c.binary).ok_or(HelperError::NotPackageManaged)?;
        if request.format != installed_format {
            return Err(HelperError::FormatMismatch {
                requested: request.format.manifest_key(),
                installed: installed_format.manifest_key(),
            });
        }
        if request.version <= c.installed {
            return Err(HelperError::NotNewer {
                requested: request.version.to_string(),
                installed: c.installed.to_string(),
            });
        }
        tracing::info!(version = %request.version, package = %request.expected.file_name, "update request accepted; copying");

        let work = self.work_dir()?;
        let name = request.expected.file_name.as_str();
        work.remove(name);
        let result = self.copy_verify_install(staging, &work, &request);
        work.remove(name);
        result
    }

    fn work_dir(&self) -> Result<TrustedDir, HelperError> {
        let c = &self.config;
        match std::fs::DirBuilder::new().mode(0o755).create(&c.work_dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(io_error(&c.work_dir, err)),
        }
        // Root-owned only: the agent must not be able to touch the copy.
        TrustedDir::open(&c.work_dir, c.root_uid, c.root_uid)
    }

    fn copy_verify_install(
        &self,
        staging: &TrustedDir,
        work: &TrustedDir,
        request: &ValidatedRequest,
    ) -> Result<HelperOutcome, HelperError> {
        let name = request.expected.file_name.as_str();
        let source = staging.open_file(name, self.config.agent_uid, MAX_PACKAGE_BYTES)?;
        let copy_path = work.path.join(name);
        let mut copy = work.create_file(name)?;
        let copied = std::io::copy(&mut source.take(MAX_PACKAGE_BYTES + 1), &mut copy)
            .map_err(|e| io_error(&copy_path, e))?;
        if copied > MAX_PACKAGE_BYTES {
            return Err(HelperError::TooLarge {
                path: copy_path.display().to_string(),
                max: MAX_PACKAGE_BYTES,
            });
        }
        copy.sync_all().map_err(|e| io_error(&copy_path, e))?;
        drop(copy);
        // The copy is what gets installed, so the copy is what is verified.
        self.verifier.verify_file(&copy_path, &request.expected)?;
        tracing::info!(package = %copy_path.display(), "package re-verified (sha256 + signature); installing");
        let installed = self.install(request.format, &copy_path);
        self.start_agent();
        installed.map(|()| HelperOutcome {
            version: request.version.clone(),
            format: request.format,
        })
    }

    fn install(&self, format: PackageFormat, package: &Path) -> Result<(), HelperError> {
        let (program, args) = install_command(self.runner.as_ref(), format, package)?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let code = self
            .runner
            .stream(&program, &args)
            .map_err(|e| io_error(&program, e))?;
        if code == Some(0) {
            Ok(())
        } else {
            Err(HelperError::InstallFailed {
                program: program.display().to_string(),
                code,
            })
        }
    }

    /// Package upgrades stop the agent (deb `prerm upgrade`, rpm `%preun`)
    /// and nothing starts it again; after a failed install dpkg/rpm roll
    /// back to the old files, so starting is right in both cases.
    fn start_agent(&self) {
        let Some(systemctl) = self.runner.locate("systemctl") else {
            tracing::warn!("systemctl not found; start {AGENT_UNIT} manually");
            return;
        };
        match self
            .runner
            .stream(&systemctl, &["start", "--no-block", AGENT_UNIT])
        {
            Ok(Some(0)) => tracing::info!("{AGENT_UNIT} start requested"),
            other => tracing::warn!(?other, "starting {AGENT_UNIT} failed"),
        }
    }
}

/// The install command for `package` (an absolute path in the work dir).
pub fn install_command(
    runner: &dyn CommandRunner,
    format: PackageFormat,
    package: &Path,
) -> Result<(PathBuf, Vec<String>), HelperError> {
    let package = package.display().to_string();
    let args = |list: &[&str]| -> Vec<String> {
        list.iter()
            .map(|s| s.to_string())
            .chain(std::iter::once(package.clone()))
            .collect()
    };
    match format {
        PackageFormat::Deb => {
            let apt = runner
                .locate("apt-get")
                .ok_or(HelperError::InstallerMissing("apt-get"))?;
            Ok((
                apt,
                args(&[
                    "install",
                    "-y",
                    "--no-install-recommends",
                    "-o",
                    "Dpkg::Options::=--force-confdef",
                    "-o",
                    "Dpkg::Options::=--force-confold",
                    "-o",
                    "DPkg::Lock::Timeout=300",
                ]),
            ))
        }
        PackageFormat::Rpm => {
            if let Some(dnf) = runner.locate("dnf") {
                // Like apt above: a package that is only recommended must not
                // have to be downloaded for an update.
                Ok((
                    dnf,
                    args(&["install", "-y", "--setopt=install_weak_deps=False"]),
                ))
            } else {
                let rpm = runner
                    .locate("rpm")
                    .ok_or(HelperError::InstallerMissing("dnf or rpm"))?;
                Ok((rpm, args(&["-U", "-v"])))
            }
        }
    }
}

/// Waits until no other root helper installs packages. Without a lock file the
/// package manager's own lock still keeps the two apart.
pub(crate) fn wait_for_package_lock() -> Option<InstanceLock> {
    loop {
        match InstanceLock::acquire(Path::new(PACKAGE_LOCK)) {
            Ok(lock) => return Some(lock),
            Err(LockError::Held(_)) => std::thread::sleep(Duration::from_secs(1)),
            Err(err) => {
                tracing::warn!(%err, "installing without the package lock");
                return None;
            }
        }
    }
}

/// `uplink-agent update-helper`: logs to stdout (the journal) and runs once.
pub fn run_helper_main() -> anyhow::Result<()> {
    let (_guard, _control) = crate::logging::init(&crate::logging::LoggingConfig {
        stdout: true,
        log_dir: None,
        level: uplink_proto::agent::LogLevel::Info,
    })?;
    let helper = UpdateHelper::production()?;
    let _lock = wait_for_package_lock();
    match helper.run() {
        Ok(outcome) => {
            tracing::info!(version = %outcome.version, package = outcome.format.manifest_key(), "update installed");
            Ok(())
        }
        Err(err) => {
            tracing::error!(%err, "update refused or failed");
            Err(err.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updates::checker::PackageSource;
    use crate::updates::download::PackageDownloader;
    use crate::updates::verify::sha256_hex;
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;

    const LINUX_KEY: &str = include_str!("../../tests/fixtures/updates/test-only-linux.pub");
    const OTHER_KEY: &str = include_str!("../../tests/fixtures/updates/test-only-other.pub");
    const DEB: &str = "arcane-uplink_9.9.9_linux_amd64.deb";
    const DEB_BYTES: &[u8] =
        include_bytes!("../../tests/fixtures/updates/arcane-uplink_9.9.9_linux_amd64.deb");
    const DEB_SIG: &str =
        include_str!("../../tests/fixtures/updates/arcane-uplink_9.9.9_linux_amd64.deb.sig");
    const RPM: &str = "arcane-uplink_9.9.9_linux_x86_64.rpm";
    const RPM_BYTES: &[u8] =
        include_bytes!("../../tests/fixtures/updates/arcane-uplink_9.9.9_linux_x86_64.rpm");
    const RPM_SIG: &str =
        include_str!("../../tests/fixtures/updates/arcane-uplink_9.9.9_linux_x86_64.rpm.sig");
    const BINARY: &str = "/usr/bin/uplink-agent";

    fn me() -> u32 {
        geteuid().as_raw()
    }

    fn deb_request() -> InstallRequest {
        InstallRequest {
            version: "9.9.9".into(),
            platform_key: "linux-x86_64-deb".into(),
            file_name: DEB.into(),
            sha256: sha256_hex(DEB_BYTES),
            signature: DEB_SIG.trim().into(),
        }
    }

    fn rpm_request() -> InstallRequest {
        InstallRequest {
            version: "9.9.9".into(),
            platform_key: "linux-x86_64-rpm".into(),
            file_name: RPM.into(),
            sha256: sha256_hex(RPM_BYTES),
            signature: RPM_SIG.trim().into(),
        }
    }

    // --- fake commands ---------------------------------------------------

    #[derive(Default)]
    struct FakeRunner {
        tools: Vec<&'static str>,
        captures: HashMap<String, CommandOutput>,
        install_code: Option<i32>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeRunner {
        fn with_tools(tools: &[&'static str]) -> Self {
            Self {
                tools: tools.to_vec(),
                install_code: Some(0),
                ..Self::default()
            }
        }

        fn answer(mut self, command: &str, code: i32, stdout: &str) -> Self {
            self.captures.insert(
                command.into(),
                CommandOutput {
                    code: Some(code),
                    stdout: stdout.into(),
                    stderr: String::new(),
                },
            );
            self
        }

        fn deb_host() -> Self {
            Self::with_tools(&["dpkg", "apt-get", "systemctl"]).answer(
                &format!("dpkg -S {BINARY}"),
                0,
                &format!("arcane-uplink: {BINARY}\n"),
            )
        }

        fn rpm_host(with_dnf: bool) -> Self {
            let tools: &[&'static str] = if with_dnf {
                &["rpm", "dnf", "systemctl"]
            } else {
                &["rpm", "systemctl"]
            };
            Self::with_tools(tools).answer(
                &format!("rpm -qf --queryformat %{{NAME}}\\n {BINARY}"),
                0,
                "arcane-uplink\n",
            )
        }

        fn line(program: &Path, args: &[&str]) -> String {
            let name = program.file_name().unwrap().to_string_lossy();
            std::iter::once(name.as_ref())
                .chain(args.iter().copied())
                .collect::<Vec<_>>()
                .join(" ")
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().clone()
        }

        fn installs(&self) -> Vec<String> {
            self.calls()
                .into_iter()
                .filter(|c| !c.starts_with("dpkg -S") && !c.starts_with("rpm -qf"))
                .collect()
        }
    }

    impl CommandRunner for FakeRunner {
        fn locate(&self, name: &str) -> Option<PathBuf> {
            self.tools
                .contains(&name)
                .then(|| Path::new("/usr/bin").join(name))
        }

        fn capture(&self, program: &Path, args: &[&str]) -> std::io::Result<CommandOutput> {
            let line = Self::line(program, args);
            self.calls.lock().push(line.clone());
            Ok(self.captures.get(&line).cloned().unwrap_or(CommandOutput {
                code: Some(1),
                ..CommandOutput::default()
            }))
        }

        fn stream(&self, program: &Path, args: &[&str]) -> std::io::Result<Option<i32>> {
            let line = Self::line(program, args);
            self.calls.lock().push(line.clone());
            Ok(if line.starts_with("systemctl") {
                Some(0)
            } else {
                self.install_code
            })
        }
    }

    // --- helper fixture --------------------------------------------------

    struct Staged {
        _tmp: tempfile::TempDir,
        state: PathBuf,
        staging: PathBuf,
        work: PathBuf,
    }

    impl Staged {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let state = tmp.path().join("state");
            let staging = state.join(REQUEST_SUBDIR);
            std::fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&staging)
                .unwrap();
            std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
            let work = tmp.path().join("work");
            Self {
                _tmp: tmp,
                state,
                staging,
                work,
            }
        }

        fn with(request: &InstallRequest, name: &str, bytes: &[u8]) -> Self {
            let staged = Self::new();
            staged.write_request(&serde_json::to_vec(request).unwrap());
            staged.write(name, bytes);
            staged
        }

        fn write(&self, name: &str, bytes: &[u8]) {
            let path = self.staging.join(name);
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        fn write_request(&self, bytes: &[u8]) {
            self.write(REQUEST_FILE, bytes);
        }

        fn helper(&self, runner: Arc<FakeRunner>) -> UpdateHelper {
            self.helper_with(runner, me(), "9.9.8", LINUX_KEY)
        }

        fn helper_with(
            &self,
            runner: Arc<FakeRunner>,
            agent_uid: u32,
            installed: &str,
            key: &str,
        ) -> UpdateHelper {
            UpdateHelper::new(
                HelperConfig {
                    state_root: self.state.clone(),
                    work_dir: self.work.clone(),
                    agent_uid,
                    root_uid: me(),
                    installed: semver::Version::parse(installed).unwrap(),
                    binary: PathBuf::from(BINARY),
                },
                UpdateVerifier::from_public_key_file(key).unwrap(),
                runner,
            )
        }

        fn staging_entries(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(&self.staging)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }

        fn work_entries(&self) -> Vec<String> {
            std::fs::read_dir(&self.work)
                .map(|dir| {
                    dir.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default()
        }
    }

    fn apt_line(work: &Path) -> String {
        format!(
            "apt-get install -y --no-install-recommends -o Dpkg::Options::=--force-confdef \
             -o Dpkg::Options::=--force-confold -o DPkg::Lock::Timeout=300 {}",
            work.join(DEB).display()
        )
    }

    const START_AGENT: &str = "systemctl start --no-block arcane-uplink-agent.service";

    // --- request validation ---------------------------------------------

    #[test]
    fn a_well_formed_request_validates_to_the_expected_package() {
        let validated = deb_request().validate().unwrap();
        assert_eq!(validated.version, semver::Version::new(9, 9, 9));
        assert_eq!(validated.format, PackageFormat::Deb);
        assert_eq!(validated.expected.file_name, DEB);
        let json = serde_json::to_vec(&rpm_request()).unwrap();
        assert_eq!(
            InstallRequest::parse(&json)
                .unwrap()
                .validate()
                .unwrap()
                .format,
            PackageFormat::Rpm
        );
    }

    #[test]
    fn malformed_requests_are_refused() {
        let with = |edit: fn(&mut InstallRequest)| {
            let mut request = deb_request();
            edit(&mut request);
            request.validate().unwrap_err()
        };
        for version in [" 9.9.9", "9.9", "v9.9.9", "09.9.9", "9.9.9 ", ""] {
            let mut request = deb_request();
            request.version = version.into();
            assert!(
                matches!(request.validate(), Err(RequestError::Version(_))),
                "{version:?}"
            );
        }
        for key in [
            "linux-x86_64-appimage",
            "windows-x86_64-nsis",
            "linux-x86_64-DEB",
            "",
        ] {
            let mut request = deb_request();
            request.platform_key = key.into();
            assert!(
                matches!(request.validate(), Err(RequestError::Platform(_))),
                "{key:?}"
            );
        }
        for name in [
            "../arcane-uplink_9.9.9_linux_amd64.deb",
            "arcane-uplink_9.9.8_linux_amd64.deb",
            "arcane-uplink_9.9.9_linux_x86_64.rpm",
            "/etc/shadow",
            "",
        ] {
            let mut request = deb_request();
            request.file_name = name.into();
            assert!(
                matches!(request.validate(), Err(RequestError::FileName { .. })),
                "{name:?}"
            );
        }
        assert_eq!(with(|r| r.sha256.truncate(63)), RequestError::Sha256);
        assert_eq!(
            with(|r| r.sha256 = r.sha256.to_uppercase()),
            RequestError::Sha256
        );
        assert_eq!(with(|r| r.sha256 = "g".repeat(64)), RequestError::Sha256);
        assert_eq!(with(|r| r.signature.clear()), RequestError::Signature);
        assert_eq!(with(|r| r.signature.push('\n')), RequestError::Signature);
        assert_eq!(
            with(|r| r.signature = "A".repeat(MAX_SIGNATURE_CHARS + 1)),
            RequestError::Signature
        );
        let extra = br#"{"version":"9.9.9","platform_key":"linux-x86_64-deb","file_name":"x","sha256":"x","signature":"x","path":"/etc"}"#;
        assert!(matches!(
            InstallRequest::parse(extra),
            Err(RequestError::Malformed(_))
        ));
        assert!(matches!(
            InstallRequest::parse(b"[]"),
            Err(RequestError::Malformed(_))
        ));
    }

    // --- format detection -------------------------------------------------

    #[test]
    fn dpkg_search_output_must_name_exactly_our_package() {
        assert!(dpkg_owner_is_ours(
            "arcane-uplink: /usr/bin/uplink-agent\n",
            BINARY
        ));
        assert!(dpkg_owner_is_ours(
            "arcane-uplink:amd64: /usr/bin/uplink-agent\n",
            BINARY
        ));
        assert!(dpkg_owner_is_ours(
            "diversion by foo from: /usr/bin/uplink-agent\ndiversion by foo to: /usr/bin/uplink-agent.real\narcane-uplink: /usr/bin/uplink-agent\n",
            BINARY
        ));
        for other in [
            "",
            "dpkg-query: no path found matching pattern /usr/bin/uplink-agent\n",
            "arcane-uplink-fork: /usr/bin/uplink-agent\n",
            "arcane-uplink, other: /usr/bin/uplink-agent\n",
            "arcane-uplink: /usr/bin/uplink-agent-old\n",
            "arcane-uplink: /usr/bin/uplink-agent\nother: /usr/bin/uplink-agent\n",
        ] {
            assert!(!dpkg_owner_is_ours(other, BINARY), "{other:?}");
        }
    }

    #[test]
    fn rpm_query_output_must_name_exactly_our_package() {
        assert!(rpm_owner_is_ours("arcane-uplink\n"));
        assert!(rpm_owner_is_ours("arcane-uplink\narcane-uplink\n"));
        for other in [
            "",
            "\n",
            "file /usr/bin/uplink-agent is not owned by any package\n",
            "arcane-uplink-0.1.0-1.x86_64\n",
            "arcane-uplink\nother\n",
            "other\narcane-uplink\n",
        ] {
            assert!(!rpm_owner_is_ours(other), "{other:?}");
        }
    }

    #[test]
    fn the_package_db_decides_the_format_dpkg_first() {
        let binary = Path::new(BINARY);
        assert_eq!(
            detect_format(&FakeRunner::deb_host(), binary),
            Some(PackageFormat::Deb)
        );
        assert_eq!(
            detect_format(&FakeRunner::rpm_host(true), binary),
            Some(PackageFormat::Rpm)
        );
        // dpkg present but not owning it (rpm tooling on a Debian box, or
        // the reverse): the other DB is still asked.
        let mut both = FakeRunner::rpm_host(true).answer(
            &format!("dpkg -S {BINARY}"),
            1,
            "dpkg-query: no path found matching pattern\n",
        );
        both.tools.push("dpkg");
        assert_eq!(detect_format(&both, binary), Some(PackageFormat::Rpm));
        // A zero-exit answer naming someone else, or no tools at all.
        let foreign = FakeRunner::with_tools(&["dpkg"]).answer(
            &format!("dpkg -S {BINARY}"),
            0,
            &format!("someone-else: {BINARY}\n"),
        );
        assert_eq!(detect_format(&foreign, binary), None);
        assert_eq!(detect_format(&FakeRunner::with_tools(&[]), binary), None);
    }

    #[test]
    fn only_the_service_account_gets_an_installer() {
        assert!(runs_as_service_account(Some("arcane-uplink")));
        assert!(!runs_as_service_account(Some("root")));
        assert!(!runs_as_service_account(Some("alice")));
        assert!(!runs_as_service_account(None));
        // The test process is never the service account: notify-only.
        assert!(platform_installer().is_none());
    }

    #[test]
    fn install_commands_per_format() {
        let pkg = Path::new("/var/cache/arcane-uplink-update/p.deb");
        let (program, args) =
            install_command(&FakeRunner::deb_host(), PackageFormat::Deb, pkg).unwrap();
        assert_eq!(program, Path::new("/usr/bin/apt-get"));
        assert_eq!(args.first().map(String::as_str), Some("install"));
        assert!(args.contains(&"--no-install-recommends".to_string()));
        assert_eq!(
            args.last().map(String::as_str),
            Some("/var/cache/arcane-uplink-update/p.deb")
        );
        let (program, args) =
            install_command(&FakeRunner::rpm_host(true), PackageFormat::Rpm, pkg).unwrap();
        assert_eq!(
            (program.as_path(), args[..2].to_vec()),
            (
                Path::new("/usr/bin/dnf"),
                vec!["install".to_string(), "-y".to_string()]
            )
        );
        let (program, args) =
            install_command(&FakeRunner::rpm_host(false), PackageFormat::Rpm, pkg).unwrap();
        assert_eq!(
            (program.as_path(), args[0].as_str()),
            (Path::new("/usr/bin/rpm"), "-U")
        );
        assert_eq!(
            install_command(&FakeRunner::with_tools(&[]), PackageFormat::Deb, pkg),
            Err(HelperError::InstallerMissing("apt-get"))
        );
    }

    // --- helper: fs checks with injected facts --------------------------

    fn facts(kind: FileKind, uid: u32, mode: u32) -> FileFacts {
        FileFacts {
            kind,
            uid,
            mode,
            nlink: 1,
            len: 10,
        }
    }

    #[test]
    fn file_and_dir_checks_refuse_every_unsafe_shape() {
        use FileKind::*;
        assert_eq!(check_file("f", &facts(Regular, 7, 0o600), 7, 10), Ok(()));
        assert_eq!(
            check_file("f", &facts(Symlink, 7, 0o777), 7, 10),
            Err(HelperError::Symlink("f".into()))
        );
        assert_eq!(
            check_file("f", &facts(Directory, 7, 0o700), 7, 10),
            Err(HelperError::NotARegularFile("f".into()))
        );
        assert_eq!(
            check_file("f", &facts(Other, 7, 0o600), 7, 10),
            Err(HelperError::NotARegularFile("f".into()))
        );
        // Root-owned files are not the agent's: refused too.
        assert!(matches!(
            check_file("f", &facts(Regular, 0, 0o600), 7, 10),
            Err(HelperError::WrongOwner { uid: 0, .. })
        ));
        assert_eq!(
            check_file("f", &facts(Regular, 7, 0o620), 7, 10),
            Err(HelperError::Writable("f".into()))
        );
        assert_eq!(
            check_file("f", &facts(Regular, 7, 0o602), 7, 10),
            Err(HelperError::Writable("f".into()))
        );
        let linked = FileFacts {
            nlink: 2,
            ..facts(Regular, 7, 0o600)
        };
        assert_eq!(
            check_file("f", &linked, 7, 10),
            Err(HelperError::HardLinked("f".into()))
        );
        let big = FileFacts {
            len: 11,
            ..facts(Regular, 7, 0o600)
        };
        assert!(matches!(
            check_file("f", &big, 7, 10),
            Err(HelperError::TooLarge { .. })
        ));

        assert_eq!(check_dir("d", &facts(Directory, 7, 0o700), 7, 0), Ok(()));
        assert_eq!(check_dir("d", &facts(Directory, 0, 0o755), 7, 0), Ok(()));
        assert!(matches!(
            check_dir("d", &facts(Directory, 8, 0o700), 7, 0),
            Err(HelperError::WrongOwner { uid: 8, .. })
        ));
        assert_eq!(
            check_dir("d", &facts(Directory, 7, 0o770), 7, 0),
            Err(HelperError::Writable("d".into()))
        );
        assert_eq!(
            check_dir("d", &facts(Symlink, 7, 0o777), 7, 0),
            Err(HelperError::Symlink("d".into()))
        );
        assert_eq!(
            check_dir("d", &facts(Regular, 7, 0o700), 7, 0),
            Err(HelperError::NotADirectory("d".into()))
        );
    }

    // --- helper: end to end on a real filesystem -------------------------

    #[test]
    fn a_valid_request_is_copied_reverified_installed_and_cleaned_up() {
        let staged = Staged::with(&deb_request(), DEB, DEB_BYTES);
        let runner = Arc::new(FakeRunner::deb_host());
        let outcome = staged.helper(runner.clone()).run().unwrap();
        assert_eq!(
            outcome,
            HelperOutcome {
                version: semver::Version::new(9, 9, 9),
                format: PackageFormat::Deb
            }
        );
        assert_eq!(
            runner.installs(),
            vec![apt_line(&staged.work), START_AGENT.to_string()]
        );
        assert!(
            staged.staging_entries().is_empty(),
            "{:?}",
            staged.staging_entries()
        );
        assert!(staged.work_entries().is_empty());
    }

    #[test]
    fn rpm_requests_use_dnf_or_fall_back_to_rpm() {
        for (with_dnf, program) in [
            (true, "dnf install -y --setopt=install_weak_deps=False"),
            (false, "rpm -U -v"),
        ] {
            let staged = Staged::with(&rpm_request(), RPM, RPM_BYTES);
            let runner = Arc::new(FakeRunner::rpm_host(with_dnf));
            staged.helper(runner.clone()).run().unwrap();
            assert_eq!(
                runner.installs(),
                vec![
                    format!("{program} {}", staged.work.join(RPM).display()),
                    START_AGENT.to_string()
                ]
            );
        }
    }

    fn refused(staged: &Staged, helper: UpdateHelper, runner: &FakeRunner) -> HelperError {
        let err = helper.run().unwrap_err();
        assert!(
            runner.installs().is_empty(),
            "{err}: ran {:?}",
            runner.installs()
        );
        assert!(
            !staged.staging_entries().contains(&REQUEST_FILE.to_string()),
            "{err}: request left behind"
        );
        err
    }

    #[test]
    fn a_tampered_package_is_refused() {
        let mut tampered = DEB_BYTES.to_vec();
        tampered[0] ^= 1;
        let staged = Staged::with(&deb_request(), DEB, &tampered);
        let runner = Arc::new(FakeRunner::deb_host());
        let err = refused(&staged, staged.helper(runner.clone()), &runner);
        assert_eq!(err, HelperError::Verify(VerifyError::ChecksumMismatch));
        // Checksum forged to match: the signature still refuses it.
        let forged = InstallRequest {
            sha256: sha256_hex(&tampered),
            ..deb_request()
        };
        let staged = Staged::with(&forged, DEB, &tampered);
        let err = refused(&staged, staged.helper(runner.clone()), &runner);
        assert_eq!(err, HelperError::Verify(VerifyError::BadSignature));
        assert!(staged.work_entries().is_empty());
    }

    #[test]
    fn a_signature_from_another_key_is_refused() {
        let staged = Staged::with(&deb_request(), DEB, DEB_BYTES);
        let runner = Arc::new(FakeRunner::deb_host());
        let helper = staged.helper_with(runner.clone(), me(), "9.9.8", OTHER_KEY);
        assert_eq!(
            refused(&staged, helper, &runner),
            HelperError::Verify(VerifyError::BadSignature)
        );
    }

    #[test]
    fn a_version_not_newer_than_installed_is_refused() {
        for installed in ["9.9.9", "10.0.0"] {
            let staged = Staged::with(&deb_request(), DEB, DEB_BYTES);
            let runner = Arc::new(FakeRunner::deb_host());
            let helper = staged.helper_with(runner.clone(), me(), installed, LINUX_KEY);
            assert!(
                matches!(
                    refused(&staged, helper, &runner),
                    HelperError::NotNewer { .. }
                ),
                "{installed}"
            );
        }
    }

    #[test]
    fn a_request_for_another_format_or_an_unmanaged_install_is_refused() {
        let staged = Staged::with(&rpm_request(), RPM, RPM_BYTES);
        let runner = Arc::new(FakeRunner::deb_host());
        assert!(matches!(
            refused(&staged, staged.helper(runner.clone()), &runner),
            HelperError::FormatMismatch { .. }
        ));
        let staged = Staged::with(&deb_request(), DEB, DEB_BYTES);
        let runner = Arc::new(FakeRunner::with_tools(&["dpkg", "apt-get"]));
        assert_eq!(
            refused(&staged, staged.helper(runner.clone()), &runner),
            HelperError::NotPackageManaged
        );
    }

    #[test]
    fn symlinks_are_never_followed() {
        let runner = Arc::new(FakeRunner::deb_host());
        // Request file is a symlink to a well-formed request elsewhere.
        let staged = Staged::new();
        let elsewhere = staged.state.join("elsewhere.json");
        std::fs::write(&elsewhere, serde_json::to_vec(&deb_request()).unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, staged.staging.join(REQUEST_FILE)).unwrap();
        staged.write(DEB, DEB_BYTES);
        assert!(matches!(
            refused(&staged, staged.helper(runner.clone()), &runner),
            HelperError::Symlink(_)
        ));

        // Package is a symlink.
        let staged = Staged::new();
        staged.write_request(&serde_json::to_vec(&deb_request()).unwrap());
        let real = staged.state.join("real.deb");
        std::fs::write(&real, DEB_BYTES).unwrap();
        std::os::unix::fs::symlink(&real, staged.staging.join(DEB)).unwrap();
        assert!(matches!(
            refused(&staged, staged.helper(runner.clone()), &runner),
            HelperError::Symlink(_)
        ));

        // The staging directory itself is a symlink.
        let staged = Staged::new();
        let other = staged.state.join("other");
        std::fs::rename(&staged.staging, &other).unwrap();
        std::os::unix::fs::symlink(&other, &staged.staging).unwrap();
        let err = staged.helper(runner.clone()).run().unwrap_err();
        assert!(matches!(err, HelperError::Symlink(_)), "{err}");
        assert!(runner.installs().is_empty());
    }

    #[test]
    fn files_not_owned_by_the_service_account_are_refused() {
        let staged = Staged::with(&deb_request(), DEB, DEB_BYTES);
        let runner = Arc::new(FakeRunner::deb_host());
        // Files (and dirs) owned by the test uid, but the "agent" is another
        // uid and "root" is the test uid: the dirs pass (root-owned is
        // trusted), the request file does not.
        let helper = staged.helper_with(runner.clone(), me().wrapping_add(1), "9.9.8", LINUX_KEY);
        let err = helper.run().unwrap_err();
        assert!(matches!(err, HelperError::WrongOwner { .. }), "{err}");
        assert!(runner.installs().is_empty());
    }

    #[test]
    fn hard_links_fifos_group_writable_and_oversized_requests_are_refused() {
        let runner = Arc::new(FakeRunner::deb_host());
        let request = serde_json::to_vec(&deb_request()).unwrap();

        let staged = Staged::with(&deb_request(), DEB, DEB_BYTES);
        std::fs::hard_link(staged.staging.join(REQUEST_FILE), staged.state.join("link")).unwrap();
        assert!(matches!(
            refused(&staged, staged.helper(runner.clone()), &runner),
            HelperError::HardLinked(_)
        ));

        let staged = Staged::new();
        nix::unistd::mkfifo(
            &staged.staging.join(REQUEST_FILE),
            Mode::from_bits_truncate(0o600),
        )
        .unwrap();
        assert!(matches!(
            refused(&staged, staged.helper(runner.clone()), &runner),
            HelperError::NotARegularFile(_)
        ));

        let staged = Staged::with(&deb_request(), DEB, DEB_BYTES);
        std::fs::set_permissions(
            staged.staging.join(REQUEST_FILE),
            std::fs::Permissions::from_mode(0o620),
        )
        .unwrap();
        assert!(matches!(
            refused(&staged, staged.helper(runner.clone()), &runner),
            HelperError::Writable(_)
        ));

        let staged = Staged::new();
        let mut padded = request.clone();
        padded.resize(MAX_REQUEST_BYTES as usize + 1, b' ');
        staged.write_request(&padded);
        assert!(matches!(
            refused(&staged, staged.helper(runner.clone()), &runner),
            HelperError::TooLarge { .. }
        ));

        let staged = Staged::new();
        staged.write_request(b"{\"version\":\"9.9.9\"}");
        assert!(matches!(
            refused(&staged, staged.helper(runner.clone()), &runner),
            HelperError::Request(RequestError::Malformed(_))
        ));
    }

    #[test]
    fn a_failed_install_still_restarts_the_agent_and_cleans_up() {
        let staged = Staged::with(&deb_request(), DEB, DEB_BYTES);
        let runner = Arc::new(FakeRunner {
            install_code: Some(100),
            ..FakeRunner::deb_host()
        });
        let err = staged.helper(runner.clone()).run().unwrap_err();
        assert!(
            matches!(
                err,
                HelperError::InstallFailed {
                    code: Some(100),
                    ..
                }
            ),
            "{err}"
        );
        assert_eq!(
            runner.installs(),
            vec![apt_line(&staged.work), START_AGENT.to_string()]
        );
        assert!(staged.staging_entries().is_empty());
        assert!(staged.work_entries().is_empty());
    }

    #[test]
    fn a_work_dir_others_can_write_is_refused() {
        let staged = Staged::with(&deb_request(), DEB, DEB_BYTES);
        std::fs::create_dir(&staged.work).unwrap();
        std::fs::set_permissions(&staged.work, std::fs::Permissions::from_mode(0o777)).unwrap();
        let runner = Arc::new(FakeRunner::deb_host());
        assert!(matches!(
            refused(&staged, staged.helper(runner.clone()), &runner),
            HelperError::Writable(_)
        ));
    }

    // --- agent side --------------------------------------------------------

    struct FakeStarter {
        start: Result<(), InstallError>,
        /// Answers in order; the last one stays.
        states: Mutex<Vec<Result<UnitState, InstallError>>>,
        /// Whether the request was there each time the state was asked for.
        request_kept: Mutex<Vec<bool>>,
        started: Mutex<Vec<(String, Option<InstallRequest>)>>,
        staging: PathBuf,
    }

    fn unit_ended(result: &str) -> Result<UnitState, InstallError> {
        Ok(UnitState::Ended {
            result: result.into(),
            status: 0,
        })
    }

    #[async_trait]
    impl UnitStarter for FakeStarter {
        async fn start_unit(&self, unit: &str) -> Result<(), InstallError> {
            let request = std::fs::read(self.staging.join(REQUEST_FILE))
                .ok()
                .map(|bytes| InstallRequest::parse(&bytes).unwrap());
            self.started.lock().push((unit.to_string(), request));
            self.start.clone()
        }

        async fn unit_state(&self, unit: &str) -> Result<UnitState, InstallError> {
            assert_eq!(unit, UPDATE_UNIT);
            let kept = self.staging.join(REQUEST_FILE).exists();
            self.request_kept.lock().push(kept);
            let mut states = self.states.lock();
            if states.len() > 1 {
                states.remove(0)
            } else {
                states[0].clone()
            }
        }

        async fn unit_file(&self, unit: &str) -> Result<UnitFile, InstallError> {
            panic!("{unit}")
        }
    }

    async fn downloaded(staging: &Path) -> (wiremock::MockServer, VerifiedPackage) {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/{DEB}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(DEB_BYTES.to_vec()))
            .mount(&server)
            .await;
        let verifier = UpdateVerifier::from_public_key_file(LINUX_KEY).unwrap();
        let source = PackageSource {
            platform_key: "linux-x86_64-deb",
            url: format!("{}/{DEB}", server.uri()),
            expected: ExpectedPackage {
                file_name: DEB.into(),
                sha256_hex: sha256_hex(DEB_BYTES),
                signature: DEB_SIG.into(),
            },
        };
        let package = PackageDownloader::new(Arc::new(verifier), false)
            .download(&source, &semver::Version::new(9, 9, 9), staging)
            .await
            .unwrap();
        (server, package)
    }

    fn installer(
        staging: &Path,
        start: Result<(), InstallError>,
        states: Vec<Result<UnitState, InstallError>>,
    ) -> (LinuxPackageInstaller, Arc<FakeStarter>) {
        let starter = Arc::new(FakeStarter {
            start,
            states: Mutex::new(states),
            request_kept: Mutex::new(Vec::new()),
            started: Mutex::new(Vec::new()),
            staging: staging.to_path_buf(),
        });
        (
            LinuxPackageInstaller::new(PackageFormat::Deb, staging.to_path_buf(), starter.clone()),
            starter,
        )
    }

    #[tokio::test]
    async fn the_agent_stages_a_request_the_helper_accepts_and_starts_the_unit() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("updates");
        let (installer, starter) = installer(&staging, Ok(()), vec![unit_ended("success")]);
        assert_eq!(installer.manifest_key(), Some("linux-x86_64-deb"));
        assert_eq!(installer.staging_dir().unwrap(), staging);
        let mode = std::fs::metadata(&staging).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let (_server, package) = downloaded(&staging).await;
        installer.install(package).await.unwrap();

        let started = starter.started.lock().clone();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].0, UPDATE_UNIT);
        let request = started[0]
            .1
            .clone()
            .expect("request written before the unit starts");
        assert_eq!(request, deb_request());
        let meta = std::fs::symlink_metadata(staging.join(REQUEST_FILE)).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert!(!staging.join(REQUEST_TMP).exists());
    }

    #[tokio::test]
    async fn a_failed_helper_run_is_reported_and_the_request_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("updates");
        let refused = InstallError::NotAllowed("starting the helper was refused".into());
        for (start, state) in [
            (Ok(()), unit_ended("exit-code")),
            (Err(refused.clone()), unit_ended("success")),
            (Err(refused.clone()), Err(failed("no system bus"))),
        ] {
            let (installer, _starter) = installer(&staging, start.clone(), vec![state]);
            installer.staging_dir().unwrap();
            let (_server, package) = downloaded(&staging).await;
            let error = installer.install(package).await.unwrap_err();
            match start {
                Ok(()) => assert!(error.to_string().contains("(exit-code)"), "{error}"),
                Err(refused) => assert_eq!(error, refused),
            }
            assert!(!staging.join(REQUEST_FILE).exists());
        }
    }

    #[tokio::test]
    async fn an_active_helper_is_followed_to_its_end_and_keeps_its_request() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("updates");
        // A start without an answer counts as long as the unit runs.
        for start in [Ok(()), Err(failed("no reply"))] {
            let states = vec![
                Ok(UnitState::Active),
                Err(failed("systemd is reloading")),
                Ok(UnitState::Active),
                unit_ended("exit-code"),
            ];
            let (installer, starter) = installer(&staging, start, states);
            installer.staging_dir().unwrap();
            let (_server, package) = downloaded(&staging).await;
            assert_eq!(installer.overdue_after(), Some(OVERDUE_AFTER));
            tokio::time::pause();
            let error = installer.install(package).await.unwrap_err();
            tokio::time::resume();
            assert!(error.to_string().contains("(exit-code)"), "{error}");
            assert!(staging.join(DEB).exists(), "only the helper deletes it");
            assert_eq!(*starter.request_kept.lock(), vec![true; 4]);
            assert!(!staging.join(REQUEST_FILE).exists());
        }
    }

    #[test]
    fn a_unit_with_a_job_or_a_running_process_is_active() {
        let state = |active, job| UnitState::new(active, job, "success".into(), 0);
        assert_eq!(state("inactive", true), UnitState::Active, "queued");
        for active in ["activating", "deactivating", "active", "reloading"] {
            assert_eq!(state(active, false), UnitState::Active, "{active}");
        }
        for ended in ["inactive", "failed"] {
            assert!(matches!(state(ended, false), UnitState::Ended { .. }));
        }
    }

    #[test]
    fn a_standard_refusal_keeps_its_name() {
        use zbus::fdo::Error::{AccessDenied, InteractiveAuthorizationRequired};
        for refusal in [
            AccessDenied("no".into()),
            InteractiveAuthorizationRequired("no".into()),
        ] {
            let name = error_name(&refusal.into());
            assert!(AUTHORIZATION_ERRORS.contains(&name.as_deref().unwrap()));
        }
    }

    #[test]
    fn only_an_authorization_error_counts_as_refused_by_the_system() {
        for name in AUTHORIZATION_ERRORS {
            let error = start_error(UPDATE_UNIT, Some(name), "denied");
            assert!(matches!(error, InstallError::NotAllowed(_)), "{name}");
        }
        for name in [Some("org.freedesktop.systemd1.NoSuchUnit"), None] {
            let error = start_error(UPDATE_UNIT, name, "gone");
            assert!(matches!(error, InstallError::Failed(_)), "{name:?}");
        }
    }

    #[tokio::test]
    async fn a_package_for_another_format_is_not_handed_to_the_helper() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("updates");
        let (_, starter) = installer(&staging, Ok(()), vec![unit_ended("success")]);
        let installer =
            LinuxPackageInstaller::new(PackageFormat::Rpm, staging.clone(), starter.clone());
        installer.staging_dir().unwrap();
        let (_server, package) = downloaded(&staging).await;
        assert!(matches!(
            installer.install(package).await,
            Err(InstallError::Failed(_))
        ));
        assert!(starter.started.lock().is_empty());
    }

    #[test]
    fn a_symlinked_or_shared_staging_dir_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("updates");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (shared, _) = installer(&link, Ok(()), Vec::new());
        assert!(shared.staging_dir().is_err());
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o750)).unwrap();
        let (shared, _) = installer(&real, Ok(()), Vec::new());
        assert!(shared.staging_dir().is_err());

        // A private regular file where the directory should be.
        let file = tmp.path().join("file");
        std::fs::write(&file, b"").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let (not_dir, _) = installer(&file, Ok(()), Vec::new());
        assert!(
            matches!(not_dir.staging_dir(), Err(InstallError::Failed(m)) if m.contains("not a directory"))
        );

        // A private directory someone else owns (needs root to set up; the
        // Docker test run is root).
        if geteuid().is_root() {
            let foreign = tmp.path().join("foreign");
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&foreign)
                .unwrap();
            nix::unistd::chown(&foreign, Some(Uid::from_raw(1)), None).unwrap();
            let (foreign, _) = installer(&foreign, Ok(()), Vec::new());
            assert!(
                matches!(foreign.staging_dir(), Err(InstallError::Failed(m)) if m.contains("owned by uid 1"))
            );
        }
    }

    // --- shipped files ------------------------------------------------------

    const UPDATE_UNIT_FILE: &str = include_str!("../../dist/linux/arcane-uplink-update.service");
    const RULES_FILE: &str = include_str!("../../dist/linux/50-arcane-uplink.rules");
    const APP_MANIFEST: &str = include_str!("../../../uplink-app/Cargo.toml");
    const UPDATE_UNIT_SOURCE: &str =
        "../../crates/uplink-agent/dist/linux/arcane-uplink-update.service";
    const UPDATE_UNIT_DEST: &str = "/usr/lib/systemd/system/arcane-uplink-update.service";
    const RULES_DEST: &str = "/usr/share/polkit-1/rules.d/50-arcane-uplink.rules";

    /// The deb (cargo-packager) and rpm (cargo-generate-rpm) metadata in the
    /// app crate's manifest, which both package formats are built from.
    struct LinuxPackaging {
        metadata: toml::Table,
    }

    impl LinuxPackaging {
        fn load() -> Self {
            let manifest: toml::Table = toml::from_str(APP_MANIFEST).unwrap();
            let metadata = manifest["package"]["metadata"].as_table().unwrap().clone();
            Self { metadata }
        }

        fn packager(&self) -> &toml::Table {
            self.metadata["packager"].as_table().unwrap()
        }

        fn rpm(&self) -> &toml::Table {
            self.metadata["generate-rpm"].as_table().unwrap()
        }

        /// `(source, dest)` pairs of the deb `files` map (source -> dest).
        fn deb_files(&self) -> Vec<(String, String)> {
            self.packager()["deb"]["files"]
                .as_table()
                .unwrap()
                .iter()
                .map(|(src, dest)| (src.clone(), dest.as_str().unwrap().to_owned()))
                .collect()
        }

        fn rpm_assets(&self) -> Vec<(String, String)> {
            self.rpm()["assets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|asset| {
                    let field = |key: &str| asset[key].as_str().unwrap().to_owned();
                    (field("source"), field("dest"))
                })
                .collect()
        }

        fn source_for(files: &[(String, String)], dest: &str) -> Option<String> {
            files
                .iter()
                .find(|(_, d)| d == dest)
                .map(|(src, _)| src.clone())
        }

        /// Paths in the metadata are relative to the app crate's directory.
        fn resolve(relative: &str) -> std::path::PathBuf {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../uplink-app")
                .join(relative)
        }
    }

    fn unit_values<'a>(unit: &'a str, key: &str) -> Vec<&'a str> {
        unit.lines()
            .filter_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))
            .collect()
    }

    #[test]
    fn the_update_unit_runs_this_binarys_helper_as_root_once() {
        let exec = unit_values(UPDATE_UNIT_FILE, "ExecStart");
        assert_eq!(exec, vec!["/usr/bin/uplink-agent update-helper"]);
        let args = exec[0].split_whitespace().skip(1).map(String::from);
        assert_eq!(
            crate::cli::parse(args),
            Ok(crate::cli::CliCommand::UpdateHelper)
        );
        assert_eq!(unit_values(UPDATE_UNIT_FILE, "Type"), vec!["oneshot"]);
        assert!(
            unit_values(UPDATE_UNIT_FILE, "User").is_empty(),
            "runs as root"
        );
        assert_eq!(
            unit_values(UPDATE_UNIT_FILE, "CacheDirectory"),
            vec!["arcane-uplink-update"]
        );
        assert!(WORK_DIR.ends_with("/arcane-uplink-update"));
        assert!(
            !UPDATE_UNIT_FILE.contains("[Install]"),
            "never enabled, only started"
        );
    }

    /// No limit ends a running package transaction, a stop does not signal it
    /// and the agent's own restart does not reach it.
    #[test]
    fn the_update_unit_never_ends_a_running_transaction() {
        let values = |key| unit_values(UPDATE_UNIT_FILE, key);
        assert_eq!(values("TimeoutStartSec"), vec!["infinity"]);
        assert_eq!(values("KillSignal"), vec!["SIGCONT"]);
        assert_eq!(values("TimeoutStopSec"), vec!["15min"]);
        for limit in [
            "TimeoutSec",
            "RuntimeMaxSec",
            "JobTimeoutSec",
            "JobRunningTimeoutSec",
            "WatchdogSec",
            "KillMode",
            "FinalKillSignal",
            "Requires",
            "Requisite",
            "BindsTo",
            "PartOf",
            "Conflicts",
        ] {
            assert!(values(limit).is_empty(), "{limit}");
        }
    }

    #[test]
    fn the_polkit_rule_names_the_update_unit_and_the_start_verb() {
        assert!(RULES_FILE.contains(&format!("action.lookup(\"unit\") == \"{UPDATE_UNIT}\"")));
        assert!(RULES_FILE.contains("action.lookup(\"verb\") == \"start\""));
        assert!(RULES_FILE.contains(&format!("subject.user == \"{AGENT_SERVICE_ACCOUNT}\"")));
    }

    #[test]
    fn deb_and_rpm_ship_the_update_unit_and_polkit_rules() {
        let packaging = LinuxPackaging::load();
        for (format, files) in [
            ("deb", packaging.deb_files()),
            ("rpm", packaging.rpm_assets()),
        ] {
            assert_eq!(
                LinuxPackaging::source_for(&files, UPDATE_UNIT_DEST).as_deref(),
                Some(UPDATE_UNIT_SOURCE),
                "{format}"
            );
            let rules = LinuxPackaging::source_for(&files, RULES_DEST)
                .unwrap_or_else(|| panic!("{format} does not install {RULES_DEST}"));
            assert_eq!(
                std::fs::read_to_string(LinuxPackaging::resolve(&rules)).unwrap(),
                RULES_FILE,
                "{format}"
            );
        }
    }

    #[test]
    fn deb_and_rpm_use_the_package_name_and_install_the_agent_binary() {
        let packaging = LinuxPackaging::load();
        assert_eq!(
            packaging.packager()["deb"]["packageName"].as_str(),
            Some(PACKAGE_NAME)
        );
        assert_eq!(packaging.rpm()["name"].as_str(), Some(PACKAGE_NAME));
        // cargo-packager installs every listed binary to /usr/bin.
        let binaries = packaging.packager()["binaries"].as_array().unwrap();
        assert!(binaries
            .iter()
            .any(|bin| bin["path"].as_str() == Some("uplink-agent")));
        assert_eq!(
            LinuxPackaging::source_for(&packaging.rpm_assets(), "/usr/bin/uplink-agent").as_deref(),
            Some("target/release/uplink-agent")
        );
    }

    #[test]
    fn every_packaged_file_and_rpm_scriptlet_exists() {
        let packaging = LinuxPackaging::load();
        let mut sources: Vec<String> = packaging
            .deb_files()
            .into_iter()
            .chain(packaging.rpm_assets())
            .map(|(src, _)| src)
            .filter(|src| !src.starts_with("target/"))
            // Staged by packaging/linux/build-ebpf.sh and build-packages.sh.
            .filter(|src| !src.split('/').any(|part| part == "generated"))
            .collect();
        // cargo-generate-rpm embeds a missing scriptlet path as the script
        // text itself instead of failing.
        for key in [
            "post_install_script",
            "pre_uninstall_script",
            "post_uninstall_script",
        ] {
            sources.push(packaging.rpm()[key].as_str().unwrap().to_owned());
        }
        for source in sources {
            assert!(
                LinuxPackaging::resolve(&source).is_file(),
                "{source} does not exist"
            );
        }
    }
}
