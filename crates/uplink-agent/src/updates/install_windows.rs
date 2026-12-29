//! [`WindowsInstaller`]: the NSIS install path.
//!
//! Flow (the hub has already downloaded and verified the package into
//! [`StagingDir`], `%ProgramData%\ArcaneUplink\updates`, SYSTEM +
//! Administrators only):
//! 1. [`PlatformInstaller::prepare`] (before the hub announces
//!    `Installing`, on which every UI exits): refuse a non-newer package or
//!    a second running installer, then record the sessions running the UI
//!    in the [`RelaunchMarker`].
//! 2. [`PlatformInstaller::install`]: re-hash the package through a handle
//!    that denies writers and deleters and launch it while that handle is
//!    held (no swap between check and `CreateProcess`), as
//!    `<setup>.exe /S /UPDATE`, detached from the agent (own process group,
//!    no console, out of any job that allows breakaway). A PowerShell
//!    watchdog restarts the service if the installer ends with it stopped.
//! 3. The template's PREINSTALL hook stops `ArcaneUplinkAgent` (this process
//!    ends here on success); POSTINSTALL restarts it and the new agent calls
//!    [`WindowsInstaller::on_service_start`] to relaunch the UI.
//! 4. If the installer exits while this agent is still alive, or does not
//!    finish within [`INSTALL_TIMEOUT`], the install failed: the package is
//!    deleted, the UIs are relaunched and the error is returned to the hub.
//!
//! NSIS installer template facts this relies on (`packaging/windows/installer.nsi`,
//! cargo-packager 0.11.8 default template plus the blocks marked `Arcane Uplink:`):
//! - `/S`: no pages, so no reinstall/uninstall prompt; files are overwritten
//!   in place (the old uninstaller never runs).
//! - `/UPDATE`: skips re-creating the desktop shortcut (a silent run
//!   otherwise re-adds one the user deleted).
//! - A running `uplink-ui.exe` is killed after PREINSTALL in silent mode
//!   (`CheckIfAppIsRunning` -> `KillProcess`); the UI exits on `Installing`
//!   first so that is only a backstop.
//! - `/R` is deliberately not passed: its `RunAsUser` would run from the
//!   SYSTEM service session; [`super::relaunch_windows`] does it properly.

use std::ffi::OsString;
use std::io::{self, Read as _};
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sha2::{Digest as _, Sha256};
use uplink_core::build_identity::BuildIdentity;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
};

use super::download::VerifiedPackage;
use super::installer::{InstallError, PlatformInstaller};
use super::relaunch_windows::{
    same_path, RelaunchMarker, SystemProcesses, ToolhelpProcesses, UiRelauncher, WtsSessions,
};
use super::{SystemWallClock, WallClock};
use crate::secure_dir;
use crate::service_windows::SERVICE_NAME;

/// Manifest `platforms` key.
pub const MANIFEST_KEY: &str = "windows-x86_64-nsis";
/// Silent in-place update of the NSIS installer.
pub const INSTALLER_ARGS: [&str; 2] = ["/S", "/UPDATE"];
/// Release asset suffix (`arcane-uplink_<V>_windows_x86_64-setup.exe`).
const INSTALLER_SUFFIX: &str = "-setup.exe";
/// Longest an installer may run while this agent is still alive.
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const ERROR_ACCESS_DENIED: i32 = 5;
/// How long the restart helper waits for the service to reach `Stopped`.
const RESTART_HELPER_WAIT_SECS: u32 = 60;
const RESTART_HELPER_LOG: &str = "restart-helper.log";
/// Status reported when the install directory could be tampered with by a
/// standard user.
const UNTRUSTED_INSTALL_DIR: &str = "Install directory is writable by non-administrators";

fn failed(message: impl Into<String>) -> InstallError {
    InstallError::Failed(message.into())
}

/// The directories whose contents run as SYSTEM: the agent's own directory
/// (the service binary, the UI it relaunches) and `resources\scripts` (the
/// installer hooks run with `-ExecutionPolicy Bypass`). Both must be owned by
/// SYSTEM or Administrators and grant write access to nobody else, otherwise
/// a standard user could plant code that the next service start or in-app
/// update runs as SYSTEM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallDirAudit {
    directories: Vec<PathBuf>,
}

impl InstallDirAudit {
    pub fn for_install_dir(install_dir: &Path) -> Self {
        Self {
            directories: vec![
                install_dir.to_path_buf(),
                install_dir.join("resources").join("scripts"),
            ],
        }
    }

    pub fn for_current_exe() -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let dir = exe
            .parent()
            .ok_or_else(|| io::Error::other("the agent executable has no directory"))?;
        Ok(Self::for_install_dir(dir))
    }

    /// Directories that cannot be proven safe; an uninspectable directory
    /// counts as unsafe.
    pub fn untrusted(&self) -> Vec<PathBuf> {
        self.directories
            .iter()
            .filter(|dir| !Self::is_safe(dir))
            .cloned()
            .collect()
    }

    fn is_safe(dir: &Path) -> bool {
        matches!(secure_dir::is_trusted_directory(dir), Ok(true))
            && matches!(
                secure_dir::is_writable_by_non_administrators(dir),
                Ok(false)
            )
    }

    pub fn check(&self) -> Result<(), InstallError> {
        let untrusted = self.untrusted();
        if untrusted.is_empty() {
            return Ok(());
        }
        let directories: Vec<String> = untrusted.iter().map(|d| d.display().to_string()).collect();
        tracing::error!(
            ?directories,
            "{UNTRUSTED_INSTALL_DIR}; refusing to install updates"
        );
        Err(failed(UNTRUSTED_INSTALL_DIR))
    }
}

/// `%ProgramData%\ArcaneUplink\updates`: packages and the relaunch marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagingDir {
    root: PathBuf,
}

impl StagingDir {
    pub const COMPONENTS: [&'static str; 2] = [BuildIdentity::current().data_folder, "updates"];

    pub fn production() -> Self {
        Self::under(PathBuf::from(
            std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into()),
        ))
    }

    /// `root` must be a trusted system location (production: ProgramData).
    pub fn under(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn path(&self) -> PathBuf {
        Self::COMPONENTS
            .iter()
            .fold(self.root.clone(), |path, part| path.join(part))
    }

    /// Creates or re-secures every component (protected DACL, SYSTEM +
    /// Administrators only, untrusted owners quarantined; see
    /// [`secure_dir`]).
    pub fn secure(&self) -> io::Result<PathBuf> {
        secure_dir::ensure_secure_directory_chain(&self.root, &Self::COMPONENTS)
    }

    /// Whether `path` is directly inside this directory.
    pub fn contains(&self, path: &Path) -> bool {
        path.parent()
            .is_some_and(|dir| same_path(dir, &self.path()))
    }

    /// Deletes staged installers and partial downloads (best effort; a
    /// still-running installer cannot be deleted and stays).
    pub fn purge_packages(&self) -> usize {
        let Ok(entries) = std::fs::read_dir(self.path()) else {
            return 0;
        };
        entries
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                name.ends_with(INSTALLER_SUFFIX) || name.ends_with(".partial")
            })
            .filter(|entry| std::fs::remove_file(entry.path()).is_ok())
            .count()
    }
}

/// A process to start detached from the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub current_dir: PathBuf,
    pub creation_flags: u32,
}

impl LaunchPlan {
    /// No console, own process group (no console control events from the
    /// agent), and out of the agent's job if it is in one that allows it,
    /// so a service stop or job close cannot take the installer down.
    pub const DETACHED_FLAGS: u32 =
        DETACHED_PROCESS.0 | CREATE_NEW_PROCESS_GROUP.0 | CREATE_BREAKAWAY_FROM_JOB.0;

    pub fn installer(package: &Path, staging: &Path) -> Self {
        Self {
            program: package.to_path_buf(),
            args: INSTALLER_ARGS.iter().map(OsString::from).collect(),
            current_dir: staging.to_path_buf(),
            creation_flags: Self::DETACHED_FLAGS,
        }
    }

    /// Waits for `installer_pid` to exit, then starts the service if it is
    /// left stopped (installer aborted after PREINSTALL). A no-op after a
    /// successful install (POSTINSTALL already started it).
    pub fn service_watchdog(installer_pid: u32, system_root: &Path) -> Self {
        let script = format!(
            "Wait-Process -Id {installer_pid} -ErrorAction SilentlyContinue; \
             $s = Get-Service -Name '{SERVICE_NAME}' -ErrorAction SilentlyContinue; \
             if ($s -and $s.Status -eq 'Stopped') {{ Start-Service -Name '{SERVICE_NAME}' }}"
        );
        Self {
            program: system_root
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe"),
            args: [
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ]
            .iter()
            .map(OsString::from)
            .collect(),
            current_dir: system_root.join("System32"),
            creation_flags: Self::DETACHED_FLAGS,
        }
    }

    /// Waits (bounded) for the service to reach `Stopped`, then starts it.
    /// Used for a requested restart: the service reports a clean stop, so the
    /// SCM recovery actions do not run and this brings it back instead.
    pub fn service_restart(system_root: &Path, log_dir: &Path) -> Self {
        let log = log_dir
            .join(RESTART_HELPER_LOG)
            .to_string_lossy()
            .replace('\'', "''");
        let script = format!(
            "$log = '{log}'; \
             $deadline = (Get-Date).AddSeconds({RESTART_HELPER_WAIT_SECS}); \
             $s = Get-Service -Name '{SERVICE_NAME}' -ErrorAction SilentlyContinue; \
             while ($s -and $s.Status -ne 'Stopped' -and (Get-Date) -lt $deadline) {{ Start-Sleep -Milliseconds 250; $s.Refresh() }}; \
             if (-not $s -or $s.Status -ne 'Stopped') {{ Add-Content -LiteralPath $log -Value 'restart helper gave up waiting for the service to stop'; exit 1 }}; \
             try {{ Start-Service -Name '{SERVICE_NAME}' -ErrorAction Stop; Add-Content -LiteralPath $log -Value 'service restarted' }} \
             catch {{ Add-Content -LiteralPath $log -Value ('restart helper could not start the service: ' + $_); exit 1 }}"
        );
        Self {
            program: system_root
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe"),
            args: [
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ]
            .iter()
            .map(OsString::from)
            .collect(),
            current_dir: system_root.join("System32"),
            creation_flags: Self::DETACHED_FLAGS,
        }
    }

    pub fn without_breakaway(&self) -> Self {
        Self {
            creation_flags: self.creation_flags & !CREATE_BREAKAWAY_FROM_JOB.0,
            ..self.clone()
        }
    }
}

/// An open, deny-write/deny-delete handle on a package whose content was
/// re-hashed through that same handle. While it lives, nobody can modify,
/// rename or delete the file; launch the package before dropping it.
#[derive(Debug)]
pub struct PackageLock {
    _file: std::fs::File,
}

impl PackageLock {
    pub fn acquire(path: &Path, expected_sha256_hex: &str) -> Result<Self, InstallError> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .map_err(|err| failed(format!("opening the verified package failed: {err}")))?;
        let meta = file
            .metadata()
            .map_err(|err| failed(format!("reading the verified package failed: {err}")))?;
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(failed("the verified package is not a regular file"));
        }
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let read = file
                .read(&mut buf)
                .map_err(|err| failed(format!("reading the verified package failed: {err}")))?;
            if read == 0 {
                break;
            }
            hasher.update(&buf[..read]);
        }
        let actual: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if !actual.eq_ignore_ascii_case(expected_sha256_hex) {
            return Err(failed(
                "the package changed after verification; refusing to run it",
            ));
        }
        Ok(Self { _file: file })
    }
}

/// A started process the installer waits on.
pub trait RunningProcess: Send {
    fn pid(&self) -> u32;
    /// `Some(exit code)` once it has exited.
    fn try_wait(&mut self) -> io::Result<Option<i32>>;
    fn kill(&mut self) -> io::Result<()>;
}

impl RunningProcess for std::process::Child {
    fn pid(&self) -> u32 {
        self.id()
    }

    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        Ok(std::process::Child::try_wait(self)?.map(|status| status.code().unwrap_or(-1)))
    }

    fn kill(&mut self) -> io::Result<()> {
        std::process::Child::kill(self)
    }
}

pub trait ProcessSpawner: Send + Sync + 'static {
    fn spawn(&self, plan: &LaunchPlan) -> io::Result<Box<dyn RunningProcess>>;
}

/// `std::process::Command` with [`LaunchPlan::creation_flags`], no stdio
/// and no inherited handles beyond the null stdio. Retries without
/// `CREATE_BREAKAWAY_FROM_JOB` when the agent's job forbids breakaway.
#[derive(Debug, Default, Clone, Copy)]
pub struct DetachedSpawner;

impl DetachedSpawner {
    fn spawn_once(plan: &LaunchPlan) -> io::Result<std::process::Child> {
        use std::os::windows::process::CommandExt as _;
        std::process::Command::new(&plan.program)
            .args(&plan.args)
            .current_dir(&plan.current_dir)
            .creation_flags(plan.creation_flags)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    }
}

impl ProcessSpawner for DetachedSpawner {
    fn spawn(&self, plan: &LaunchPlan) -> io::Result<Box<dyn RunningProcess>> {
        let child = match Self::spawn_once(plan) {
            Err(err)
                if err.raw_os_error() == Some(ERROR_ACCESS_DENIED)
                    && plan.creation_flags & CREATE_BREAKAWAY_FROM_JOB.0 != 0 =>
            {
                tracing::warn!(
                    program = %plan.program.display(),
                    "job breakaway refused; launching inside the agent's job"
                );
                Self::spawn_once(&plan.without_breakaway())?
            }
            other => other?,
        };
        Ok(Box::new(child))
    }
}

pub struct WindowsInstaller {
    staging: StagingDir,
    current: semver::Version,
    processes: Arc<dyn SystemProcesses>,
    relauncher: Arc<UiRelauncher>,
    spawner: Arc<dyn ProcessSpawner>,
    clock: Arc<dyn WallClock>,
    system_root: PathBuf,
    service_watchdog: bool,
    install_timeout: Duration,
    poll_interval: Duration,
    install_audit: Option<InstallDirAudit>,
}

impl WindowsInstaller {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        staging: StagingDir,
        current: semver::Version,
        processes: Arc<dyn SystemProcesses>,
        relauncher: Arc<UiRelauncher>,
        spawner: Arc<dyn ProcessSpawner>,
        clock: Arc<dyn WallClock>,
        system_root: PathBuf,
        service_watchdog: bool,
    ) -> Self {
        Self {
            staging,
            current,
            processes,
            relauncher,
            spawner,
            clock,
            system_root,
            service_watchdog,
            install_timeout: INSTALL_TIMEOUT,
            poll_interval: POLL_INTERVAL,
            install_audit: None,
        }
    }

    pub fn with_install_audit(mut self, audit: InstallDirAudit) -> Self {
        self.install_audit = Some(audit);
        self
    }

    fn check_install_dir(&self) -> Result<(), InstallError> {
        self.install_audit
            .as_ref()
            .map_or(Ok(()), InstallDirAudit::check)
    }

    pub fn with_timing(mut self, install_timeout: Duration, poll_interval: Duration) -> Self {
        self.install_timeout = install_timeout;
        self.poll_interval = poll_interval;
        self
    }

    fn production_relauncher() -> io::Result<UiRelauncher> {
        let agent = std::env::current_exe()?;
        let ui = UiRelauncher::installed_ui_exe(&agent)
            .ok_or_else(|| io::Error::other("the agent executable has no directory"))?;
        Ok(UiRelauncher::new(
            ui,
            Arc::new(ToolhelpProcesses),
            Arc::new(WtsSessions),
        ))
    }

    /// Production wiring; only meaningful as the LocalSystem service (WTS
    /// user tokens need `SE_TCB_NAME`, the installer needs admin).
    pub fn production() -> io::Result<Self> {
        Ok(Self::new(
            StagingDir::production(),
            super::checker::ReleaseChecker::agent_version(),
            Arc::new(ToolhelpProcesses),
            Arc::new(Self::production_relauncher()?),
            Arc::new(DetachedSpawner),
            Arc::new(SystemWallClock),
            PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())),
            true,
        )
        .with_install_audit(InstallDirAudit::for_current_exe()?))
    }

    /// Whether this process runs as LocalSystem (the only host that can
    /// install and relaunch).
    pub fn runs_as_local_system() -> bool {
        uplink_proto::transport::windows::current_process_user_sid()
            .is_ok_and(|sid| sid == uplink_proto::transport::policy::SID_LOCAL_SYSTEM)
    }

    /// Service start hook: secure the staging directory, drop old packages
    /// and relaunch the UI recorded before an install. Never fails the
    /// service; everything is logged.
    pub fn on_service_start() {
        if let Ok(audit) = InstallDirAudit::for_current_exe() {
            if let Err(err) = audit.check() {
                tracing::error!(%err, "in-app updates are disabled until the install directory is secured");
            }
        }
        let staging = StagingDir::production();
        let dir = match staging.secure() {
            Ok(dir) => dir,
            Err(err) => {
                tracing::warn!(%err, "securing the update staging directory failed; no UI relaunch");
                return;
            }
        };
        let purged = staging.purge_packages();
        if purged > 0 {
            tracing::info!(purged, "removed staged update packages");
        }
        match Self::production_relauncher() {
            Ok(relauncher) => {
                relauncher.consume_marker(&dir, SystemWallClock.now_unix_ms());
            }
            Err(err) => {
                RelaunchMarker::discard(&dir);
                tracing::warn!(%err, "resolving the installed UI failed; no UI relaunch");
            }
        }
    }

    fn check_package(&self, package: &VerifiedPackage) -> Result<(), InstallError> {
        if package.platform_key() != MANIFEST_KEY {
            return Err(failed(format!(
                "'{}' is not a Windows installer package",
                package.platform_key()
            )));
        }
        let named_right = package
            .file_name()
            .to_ascii_lowercase()
            .ends_with(INSTALLER_SUFFIX);
        if !named_right || !self.staging.contains(package.path()) {
            return Err(failed(
                "the package is not an installer in the update staging directory",
            ));
        }
        if package.version() <= &self.current {
            return Err(failed(format!(
                "{} is not newer than the running {}; refusing to install",
                package.version(),
                self.current
            )));
        }
        Ok(())
    }

    /// Refuses while any installer launched from the staging directory is
    /// still running (for example one started before an agent restart).
    fn check_no_installer_running(&self) -> Result<(), InstallError> {
        let keep = |name: &str| name.to_ascii_lowercase().ends_with(INSTALLER_SUFFIX);
        let running = self
            .processes
            .list(&keep)
            .map_err(|err| failed(format!("listing running installers failed: {err}")))?;
        match running
            .iter()
            .find(|p| self.staging.contains(&p.image_path))
        {
            Some(process) => Err(failed(format!(
                "an update installer is already running (pid {})",
                process.pid
            ))),
            None => Ok(()),
        }
    }

    /// Undo after a failure: the package goes, the UIs come back.
    fn recover(&self, package: &VerifiedPackage) {
        let _ = std::fs::remove_file(package.path());
        self.relauncher
            .consume_marker(&self.staging.path(), self.clock.now_unix_ms());
    }

    async fn run_installer(&self, package: &VerifiedPackage) -> Result<(), InstallError> {
        self.check_install_dir()?;
        self.check_package(package)?;
        self.check_no_installer_running()?;
        let plan = LaunchPlan::installer(package.path(), &self.staging.path());
        let path = package.path().to_path_buf();
        let sha = package.sha256_hex().to_string();
        let spawner = Arc::clone(&self.spawner);
        let mut installer = tokio::task::spawn_blocking(move || {
            let lock = PackageLock::acquire(&path, &sha)?;
            let started = spawner
                .spawn(&plan)
                .map_err(|err| failed(format!("launching the installer failed: {err}")));
            drop(lock);
            started
        })
        .await
        .map_err(|err| failed(err.to_string()))??;
        let pid = installer.pid();
        tracing::info!(pid, version = %package.version(), "update installer launched");

        if self.service_watchdog {
            let watchdog = LaunchPlan::service_watchdog(pid, &self.system_root);
            if let Err(err) = self.spawner.spawn(&watchdog) {
                tracing::warn!(%err, "service watchdog not started");
            }
        }

        // Success stops this service (PREINSTALL) before the installer
        // exits, so reaching an exit here means it failed. Polling (not a
        // blocking wait) keeps runtime shutdown immediate.
        let deadline = tokio::time::Instant::now() + self.install_timeout;
        loop {
            match installer.try_wait() {
                Ok(Some(0)) => {
                    return Err(failed(
                        "the installer finished but did not restart the agent",
                    ))
                }
                Ok(Some(code)) => {
                    return Err(failed(format!("the installer failed (exit code {code})")))
                }
                Ok(None) => {}
                Err(err) => return Err(failed(format!("waiting for the installer failed: {err}"))),
            }
            if tokio::time::Instant::now() >= deadline {
                let _ = installer.kill();
                return Err(failed(format!(
                    "the installer did not finish within {} minutes and was stopped",
                    self.install_timeout.as_secs() / 60
                )));
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }
}

#[async_trait]
impl PlatformInstaller for WindowsInstaller {
    fn manifest_key(&self) -> Option<&'static str> {
        Some(MANIFEST_KEY)
    }

    fn staging_dir(&self) -> Result<PathBuf, InstallError> {
        self.staging.secure().map_err(|err| {
            failed(format!(
                "securing the update staging directory failed: {err}"
            ))
        })
    }

    async fn prepare(&self, package: &VerifiedPackage) -> Result<(), InstallError> {
        let checked = self
            .check_install_dir()
            .and_then(|()| self.check_package(package))
            .and_then(|()| self.check_no_installer_running());
        if let Err(err) = checked {
            let _ = std::fs::remove_file(package.path());
            return Err(err);
        }
        let dir = self.staging.path();
        RelaunchMarker::discard(&dir);
        let sessions = self.relauncher.running_ui_sessions();
        if sessions.is_empty() {
            tracing::info!("no UI running; nothing to relaunch after the update");
            return Ok(());
        }
        let marker = RelaunchMarker::new(
            self.clock.now_unix_ms(),
            &self.current,
            package.version(),
            sessions,
        );
        if let Err(err) = marker.write(&dir) {
            // Not fatal: the UI still comes back via login autostart.
            tracing::warn!(%err, "writing the UI relaunch marker failed");
        }
        Ok(())
    }

    async fn install(&self, package: VerifiedPackage) -> Result<(), InstallError> {
        let result = self.run_installer(&package).await;
        if result.is_err() {
            self.recover(&package);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::super::relaunch_windows::test_support::{process, FakeProcesses, FakeSessions};
    use super::super::relaunch_windows::{UiSession, UI_EXE_NAME};
    use super::*;
    use crate::updates::checker::PackageSource;
    use crate::updates::download::PackageDownloader;
    use crate::updates::verify::{fixtures, UpdateVerifier};
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicI64, Ordering};
    use uplink_proto::query::UnixMs;
    use uplink_proto::transport::windows::{file_security, set_protected_dacl, SecurityDescriptor};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ALICE: &str = "S-1-5-21-1111111111-2222222222-3333333333-1001";
    const NOW: UnixMs = 1_800_000_000_000;

    struct FixedClock(AtomicI64);

    impl WallClock for FixedClock {
        fn now_unix_ms(&self) -> UnixMs {
            self.0.load(Ordering::SeqCst)
        }
    }

    /// Exits with `exit` after `polls` polls (`None` = never).
    struct FakeProcess {
        pid: u32,
        polls_left: Option<u32>,
        exit: i32,
        killed: Arc<Mutex<bool>>,
    }

    impl RunningProcess for FakeProcess {
        fn pid(&self) -> u32 {
            self.pid
        }

        fn try_wait(&mut self) -> io::Result<Option<i32>> {
            match &mut self.polls_left {
                Some(0) => Ok(Some(self.exit)),
                Some(n) => {
                    *n -= 1;
                    Ok(None)
                }
                None => Ok(None),
            }
        }

        fn kill(&mut self) -> io::Result<()> {
            *self.killed.lock() = true;
            Ok(())
        }
    }

    struct FakeSpawner {
        plans: Mutex<Vec<LaunchPlan>>,
        polls_left: Option<u32>,
        exit: i32,
        killed: Arc<Mutex<bool>>,
    }

    impl FakeSpawner {
        fn new(polls_left: Option<u32>, exit: i32) -> Arc<Self> {
            Arc::new(Self {
                plans: Mutex::new(Vec::new()),
                polls_left,
                exit,
                killed: Arc::new(Mutex::new(false)),
            })
        }
    }

    impl ProcessSpawner for FakeSpawner {
        fn spawn(&self, plan: &LaunchPlan) -> io::Result<Box<dyn RunningProcess>> {
            let mut plans = self.plans.lock();
            plans.push(plan.clone());
            Ok(Box::new(FakeProcess {
                pid: 4000 + plans.len() as u32,
                polls_left: self.polls_left,
                exit: self.exit,
                killed: Arc::clone(&self.killed),
            }))
        }
    }

    struct Harness {
        _root: tempfile::TempDir,
        _server: MockServer,
        staging: StagingDir,
        ui: PathBuf,
        processes: Arc<FakeProcesses>,
        sessions: Arc<FakeSessions>,
        spawner: Arc<FakeSpawner>,
        installer: WindowsInstaller,
        package: VerifiedPackage,
    }

    /// A real [`VerifiedPackage`] (fixture 9.9.9 signed with the test key)
    /// in a plain temp staging dir; the running version is `current`.
    async fn harness(current: &str, spawner: Arc<FakeSpawner>) -> Harness {
        let root = tempfile::tempdir().unwrap();
        let staging = StagingDir::under(root.path());
        std::fs::create_dir_all(staging.path()).unwrap();
        let install_dir = root.path().join("install");
        std::fs::create_dir_all(&install_dir).unwrap();
        let ui = install_dir.join(UI_EXE_NAME);
        std::fs::write(&ui, b"ui").unwrap();

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(fixtures::PACKAGE))
            .mount(&server)
            .await;
        let verifier = UpdateVerifier::from_public_key_file(fixtures::PUBLIC_KEY).unwrap();
        let downloader = PackageDownloader::new(Arc::new(verifier), false);
        let source = PackageSource {
            platform_key: MANIFEST_KEY,
            url: format!("{}/{}", server.uri(), fixtures::NAME),
            expected: fixtures::expected(),
        };
        let package = downloader
            .download(&source, &semver::Version::new(9, 9, 9), &staging.path())
            .await
            .unwrap();

        let processes = Arc::new(FakeProcesses::default());
        let sessions = Arc::new(FakeSessions::default());
        let relauncher = Arc::new(UiRelauncher::new(
            ui.clone(),
            processes.clone(),
            sessions.clone(),
        ));
        let installer = WindowsInstaller::new(
            staging.clone(),
            semver::Version::parse(current).unwrap(),
            processes.clone(),
            relauncher,
            spawner.clone(),
            Arc::new(FixedClock(AtomicI64::new(NOW))),
            PathBuf::from(r"C:\Windows"),
            true,
        )
        .with_timing(Duration::from_secs(5), Duration::from_millis(1));
        Harness {
            _root: root,
            _server: server,
            staging,
            ui,
            processes,
            sessions,
            spawner,
            installer,
            package,
        }
    }

    #[test]
    fn the_installer_is_launched_silently_as_an_update_and_detached() {
        let staging = Path::new(r"C:\ProgramData\ArcaneUplink\updates");
        let package = staging.join("arcane-uplink_0.2.0_windows_x86_64-setup.exe");
        let plan = LaunchPlan::installer(&package, staging);
        assert_eq!(plan.program, package);
        assert_eq!(
            plan.args,
            vec![OsString::from("/S"), OsString::from("/UPDATE")]
        );
        assert_eq!(plan.current_dir, staging);
        assert_eq!(
            plan.creation_flags,
            0x0000_0008 | 0x0000_0200 | 0x0100_0000,
            "DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB"
        );
        assert_eq!(
            plan.without_breakaway().creation_flags,
            0x0000_0008 | 0x0000_0200
        );

        let watchdog = LaunchPlan::service_watchdog(4242, Path::new(r"C:\Windows"));
        assert_eq!(
            watchdog.program,
            PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
        );
        let script = watchdog.args.last().unwrap().to_string_lossy().to_string();
        assert!(script.starts_with("Wait-Process -Id 4242 "), "{script}");
        assert!(
            script.contains(&format!("-Name '{SERVICE_NAME}'")),
            "{script}"
        );
        assert!(
            script.contains("-eq 'Stopped'"),
            "only a stopped service is started: {script}"
        );
        assert_eq!(watchdog.creation_flags, LaunchPlan::DETACHED_FLAGS);
    }

    #[test]
    fn the_restart_plan_waits_for_stopped_then_starts_and_is_detached() {
        let plan = LaunchPlan::service_restart(
            Path::new(r"C:\Windows"),
            Path::new(r"C:\ProgramData\Arcane's\logs"),
        );
        let script = plan.args.last().unwrap().to_string_lossy().to_string();
        assert!(script.contains("AddSeconds(60)"), "bounded wait: {script}");
        assert!(script.contains("-ne 'Stopped'"), "{script}");
        assert!(
            script.find("-ne 'Stopped'").unwrap()
                < script
                    .find(&format!("Start-Service -Name '{SERVICE_NAME}'"))
                    .unwrap(),
            "start only after the wait: {script}"
        );
        assert!(script.contains("Arcane''s"), "log path is quoted: {script}");
        assert_eq!(plan.creation_flags, LaunchPlan::DETACHED_FLAGS);
    }

    /// Secures a temp tree the way the service secures ProgramData.
    ///
    /// Elevated / SYSTEM: the whole chain is created and every level carries
    /// the SYSTEM + Administrators-only protected DACL. Unelevated (the dev
    /// machine): the first level is created with that DACL, which grants the
    /// creating standard user nothing, so creating `updates` inside it must
    /// be denied - the lock-out itself is asserted, not skipped.
    #[test]
    fn the_staging_dir_is_system_and_administrators_only() {
        let base = std::env::temp_dir().join(format!("uplink-staging-acl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let staging = StagingDir::under(&base);
        let folder = base.join(BuildIdentity::current().data_folder);
        assert_eq!(staging.path(), folder.join("updates"));
        let elevated = crate::service_windows::is_elevated().unwrap();
        let checked: Vec<PathBuf> = match staging.secure() {
            Ok(secured) => {
                assert!(
                    elevated,
                    "a standard user must not get past the first level"
                );
                assert_eq!(secured, staging.path());
                vec![folder, secured]
            }
            Err(err) => {
                assert!(
                    !elevated,
                    "an elevated run must secure the whole chain: {err}"
                );
                // ERROR_ACCESS_DENIED, raw or as the HRESULT 0x80070005.
                assert!(
                    matches!(err.raw_os_error(), Some(5 | -2_147_024_891)),
                    "access denied, got {err}"
                );
                assert!(!staging.path().exists());
                eprintln!(
                    "NOTE the_staging_dir_is_system_and_administrators_only: unelevated run - \
                     checked level 1 DACL and the lock-out; the full chain is checked when \
                     elevated (VM checklist)"
                );
                vec![folder]
            }
        };
        for dir in &checked {
            let (_owner, dacl) = file_security(dir).unwrap();
            assert!(dacl.protected, "{} inherits parent ACEs", dir.display());
            let aces: Vec<(String, u32, u8)> = dacl
                .aces
                .iter()
                .map(|a| (a.sid.clone(), a.mask, a.flags))
                .collect();
            assert_eq!(
                aces,
                vec![
                    ("S-1-5-18".to_string(), 0x001f_01ff, 0x3),
                    ("S-1-5-32-544".to_string(), 0x001f_01ff, 0x3),
                ],
                "{}: SYSTEM + Administrators only",
                dir.display()
            );
        }
        // Reclaim (owner WRITE_DAC) and clean up.
        let open = SecurityDescriptor::from_sddl("D:(A;OICI;FA;;;WD)").unwrap();
        for dir in checked.iter().rev() {
            let _ = set_protected_dacl(dir, &open);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_package_lock_rehashes_and_blocks_writers_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x-setup.exe");
        std::fs::write(&path, b"verified bytes").unwrap();
        let sha = crate::updates::verify::sha256_hex(b"verified bytes");

        let lock = PackageLock::acquire(&path, &sha).unwrap();
        let write = std::fs::OpenOptions::new().write(true).open(&path);
        assert_eq!(
            write.unwrap_err().raw_os_error(),
            Some(32),
            "ERROR_SHARING_VIOLATION while locked"
        );
        assert!(
            std::fs::remove_file(&path).is_err(),
            "no delete while locked"
        );
        assert!(
            std::fs::rename(&path, dir.path().join("y")).is_err(),
            "no rename while locked"
        );
        drop(lock);

        std::fs::write(&path, b"swapped bytes!").unwrap();
        let err = PackageLock::acquire(&path, &sha).unwrap_err();
        assert!(
            err.to_string().contains("changed after verification"),
            "{err}"
        );

        // A writer that is already open makes the lock itself fail.
        let _writer = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        assert!(PackageLock::acquire(
            &path,
            &crate::updates::verify::sha256_hex(b"swapped bytes!")
        )
        .is_err());
    }

    /// Proves a real detached launch works while the deny-write lock is
    /// held (CreateProcess only needs read/execute sharing).
    #[test]
    fn a_locked_package_still_launches_detached() {
        let dir = tempfile::tempdir().unwrap();
        let system_root =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()));
        let exe = dir.path().join("probe-setup.exe");
        std::fs::copy(system_root.join("System32").join("hostname.exe"), &exe).unwrap();
        let sha = crate::updates::verify::sha256_hex(&std::fs::read(&exe).unwrap());
        let lock = PackageLock::acquire(&exe, &sha).unwrap();
        let mut child = DetachedSpawner
            .spawn(&LaunchPlan::installer(&exe, dir.path()))
            .expect("detached launch with the lock held");
        drop(lock);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "probe did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[tokio::test]
    async fn prepare_records_the_ui_sessions_and_a_failed_install_brings_them_back() {
        let h = harness("0.1.0", FakeSpawner::new(Some(3), 2)).await;
        h.processes
            .0
            .lock()
            .push(process(77, 1, &h.ui, Some(ALICE)));
        h.sessions.users.lock().insert(1, ALICE.into());

        h.installer.prepare(&h.package).await.unwrap();
        let marker_path = RelaunchMarker::path(&h.staging.path());
        let marker: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&marker_path).unwrap()).unwrap();
        assert_eq!(
            serde_json::from_value::<Vec<UiSession>>(marker["sessions"].clone()).unwrap(),
            vec![UiSession {
                session_id: 1,
                user_sid: ALICE.into()
            }]
        );
        assert_eq!(marker["to_version"], "9.9.9");

        // The UI exits on `Installing`.
        h.processes.0.lock().clear();
        let err = h.installer.install(h.package.clone()).await.unwrap_err();
        assert!(err.to_string().contains("exit code 2"), "{err}");

        let plans = h.spawner.plans.lock().clone();
        assert_eq!(plans.len(), 2, "installer + service watchdog");
        assert_eq!(
            plans[0],
            LaunchPlan::installer(h.package.path(), &h.staging.path())
        );
        assert_eq!(
            plans[1],
            LaunchPlan::service_watchdog(4001, Path::new(r"C:\Windows"))
        );
        assert!(!h.package.path().exists(), "a failed package is deleted");
        assert!(!marker_path.exists(), "marker consumed");
        assert_eq!(
            *h.sessions.launched.lock(),
            vec![(1, h.ui.clone(), h.ui.parent().unwrap().to_path_buf())],
            "the UI comes back after a failed install"
        );
    }

    #[tokio::test]
    async fn an_installer_that_exits_cleanly_without_restarting_the_agent_failed() {
        let h = harness("0.1.0", FakeSpawner::new(Some(0), 0)).await;
        h.installer.prepare(&h.package).await.unwrap();
        assert!(
            !RelaunchMarker::path(&h.staging.path()).exists(),
            "no UI running = no marker = no relaunch"
        );
        let err = h.installer.install(h.package.clone()).await.unwrap_err();
        assert!(
            err.to_string().contains("did not restart the agent"),
            "{err}"
        );
        assert!(h.sessions.launched.lock().is_empty());
    }

    #[tokio::test]
    async fn a_hung_installer_is_stopped_after_the_timeout() {
        let mut h = harness("0.1.0", FakeSpawner::new(None, 0)).await;
        h.installer = h
            .installer
            .with_timing(Duration::from_millis(30), Duration::from_millis(5));
        let err = h.installer.install(h.package.clone()).await.unwrap_err();
        assert!(err.to_string().contains("did not finish"), "{err}");
        assert!(*h.spawner.killed.lock());
    }

    #[tokio::test]
    async fn packages_that_are_not_newer_are_never_run() {
        for current in ["9.9.9", "10.0.0"] {
            let h = harness(current, FakeSpawner::new(Some(0), 2)).await;
            let err = h.installer.prepare(&h.package).await.unwrap_err();
            assert!(err.to_string().contains("not newer"), "{current}: {err}");
            assert!(!h.package.path().exists(), "refused package deleted");

            let h = harness(current, FakeSpawner::new(Some(0), 2)).await;
            let err = h.installer.install(h.package.clone()).await.unwrap_err();
            assert!(err.to_string().contains("not newer"), "{current}: {err}");
            assert!(
                h.spawner.plans.lock().is_empty(),
                "{current}: nothing launched"
            );
        }
    }

    #[tokio::test]
    async fn a_second_installer_is_refused_while_one_runs() {
        let h = harness("0.1.0", FakeSpawner::new(Some(0), 2)).await;
        h.processes.0.lock().push(process(
            55,
            0,
            &h.staging
                .path()
                .join("arcane-uplink_9.9.9_windows_x86_64-setup.exe"),
            Some("S-1-5-18"),
        ));
        for err in [
            h.installer.prepare(&h.package).await.unwrap_err(),
            h.installer.install(h.package.clone()).await.unwrap_err(),
        ] {
            assert!(
                err.to_string().contains("already running (pid 55)"),
                "{err}"
            );
        }
        assert!(h.spawner.plans.lock().is_empty());
    }

    #[tokio::test]
    async fn a_package_changed_after_verification_is_never_run() {
        let h = harness("0.1.0", FakeSpawner::new(Some(0), 2)).await;
        let mut bytes = fixtures::PACKAGE.to_vec();
        bytes[0] ^= 0x01;
        std::fs::write(h.package.path(), bytes).unwrap();
        let err = h.installer.install(h.package.clone()).await.unwrap_err();
        assert!(
            err.to_string().contains("changed after verification"),
            "{err}"
        );
        assert!(h.spawner.plans.lock().is_empty());
        assert!(!h.package.path().exists());
    }

    #[tokio::test]
    async fn a_package_outside_the_staging_dir_is_refused() {
        let h = harness("0.1.0", FakeSpawner::new(Some(0), 2)).await;
        let other = StagingDir::under(h.staging.path().join("elsewhere"));
        let installer = WindowsInstaller::new(
            other,
            semver::Version::new(0, 1, 0),
            h.processes.clone(),
            Arc::new(UiRelauncher::new(
                h.ui.clone(),
                h.processes.clone(),
                h.sessions.clone(),
            )),
            h.spawner.clone(),
            Arc::new(FixedClock(AtomicI64::new(NOW))),
            PathBuf::from(r"C:\Windows"),
            false,
        );
        let err = installer.install(h.package.clone()).await.unwrap_err();
        assert!(err.to_string().contains("staging directory"), "{err}");
        assert!(h.spawner.plans.lock().is_empty());
    }

    /// Records the hub's published install state when each hook runs.
    struct OrderProbe {
        dir: PathBuf,
        status:
            std::sync::OnceLock<tokio::sync::watch::Receiver<uplink_proto::updates::UpdateStatus>>,
        seen: Mutex<Vec<(&'static str, uplink_proto::updates::InstallState)>>,
        fail_prepare: bool,
    }

    impl OrderProbe {
        fn record(&self, hook: &'static str) {
            let state = self.status.get().unwrap().borrow().install.clone();
            self.seen.lock().push((hook, state));
        }
    }

    #[async_trait]
    impl PlatformInstaller for OrderProbe {
        fn manifest_key(&self) -> Option<&'static str> {
            Some(MANIFEST_KEY)
        }

        fn staging_dir(&self) -> Result<PathBuf, InstallError> {
            Ok(self.dir.clone())
        }

        async fn prepare(&self, _package: &VerifiedPackage) -> Result<(), InstallError> {
            self.record("prepare");
            if self.fail_prepare {
                return Err(failed("prepare refused"));
            }
            Ok(())
        }

        async fn install(&self, _package: VerifiedPackage) -> Result<(), InstallError> {
            self.record("install");
            Ok(())
        }
    }

    /// The relaunch marker is only possible because the hub calls
    /// `prepare` while the UIs are still up, i.e. before `Installing`.
    #[tokio::test]
    async fn the_hub_prepares_before_it_announces_installing() {
        use crate::updates::checker::test_support::manifest;
        use crate::updates::checker::{ReleaseEndpoints, UpdateSource};
        use crate::updates::hub::test_support::{deps, TestClock};
        use crate::updates::UpdatesHub;
        use uplink_proto::updates::InstallState;

        for fail_prepare in [false, true] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(fixtures::PACKAGE))
                .mount(&server)
                .await;
            let source = UpdateSource {
                name: "test",
                endpoints: ReleaseEndpoints::custom(&server.uri()),
            };
            let url = source
                .endpoints
                .asset_url(&semver::Version::new(9, 9, 9), fixtures::NAME);
            let bytes = manifest(
                "9.9.9",
                serde_json::json!({ MANIFEST_KEY: {
                    "url": url,
                    "signature": fixtures::SIGNATURE,
                    "sha256": crate::updates::verify::sha256_hex(fixtures::PACKAGE),
                }}),
            );
            let dir = tempfile::tempdir().unwrap();
            let probe = Arc::new(OrderProbe {
                dir: dir.path().to_path_buf(),
                status: std::sync::OnceLock::new(),
                seen: Mutex::new(Vec::new()),
                fail_prepare,
            });
            let clock = Arc::new(TestClock(AtomicI64::new(NOW)));
            let hub = UpdatesHub::load(deps(Ok(bytes), probe.clone(), source, clock)).await;
            probe.status.set(hub.subscribe()).unwrap();
            hub.check_now().await;
            hub.install("9.9.9").await.unwrap();
            let expected_hooks = if fail_prepare { 1 } else { 2 };
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            let settled = loop {
                let state = hub.status().install;
                let done = probe.seen.lock().len() == expected_hooks
                    && (!fail_prepare || !state.in_progress());
                if done {
                    break state;
                }
                assert!(tokio::time::Instant::now() < deadline, "stuck at {state:?}");
                tokio::time::sleep(Duration::from_millis(5)).await;
            };
            let downloading = InstallState::Downloading {
                version: "9.9.9".into(),
            };
            if fail_prepare {
                assert_eq!(*probe.seen.lock(), vec![("prepare", downloading)]);
                let InstallState::Failed { reason, .. } = settled else {
                    panic!("a failed prepare fails the install: {settled:?}");
                };
                assert!(reason.contains("prepare refused"), "{reason}");
            } else {
                assert_eq!(
                    *probe.seen.lock(),
                    vec![
                        ("prepare", downloading),
                        (
                            "install",
                            InstallState::Installing {
                                version: "9.9.9".into()
                            }
                        ),
                    ]
                );
            }
        }
    }

    #[test]
    fn a_user_writable_install_directory_is_refused() {
        let base =
            std::env::temp_dir().join(format!("uplink-install-audit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("resources").join("scripts")).unwrap();
        let grant_users_write = SecurityDescriptor::from_sddl(
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1301bf;;;BU)",
        )
        .unwrap();
        set_protected_dacl(&base, &grant_users_write).unwrap();

        let audit = InstallDirAudit::for_install_dir(&base);
        assert!(audit.untrusted().contains(&base));
        let err = audit.check().unwrap_err();
        assert!(
            err.to_string()
                .contains("Install directory is writable by non-administrators"),
            "{err}"
        );
        assert!(
            InstallDirAudit::for_install_dir(&base.join("absent"))
                .check()
                .is_err(),
            "a directory that cannot be inspected is not trusted"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn purge_removes_installers_and_partials_only() {
        let root = tempfile::tempdir().unwrap();
        let staging = StagingDir::under(root.path());
        std::fs::create_dir_all(staging.path()).unwrap();
        for name in [
            "a-setup.exe",
            ".a-setup.exe.1.partial",
            "relaunch.json",
            "keep.txt",
        ] {
            std::fs::write(staging.path().join(name), b"x").unwrap();
        }
        assert_eq!(staging.purge_packages(), 2);
        let mut left: Vec<String> = std::fs::read_dir(staging.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        left.sort();
        assert_eq!(left, vec!["keep.txt", "relaunch.json"]);
    }
}
