//! [`PlatformInstaller`]: the per-platform install seam (Windows NSIS,
//! Linux deb/rpm via the root helper). [`NotifyOnlyInstaller`] stays the
//! answer for AppImage / tarball.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use uplink_proto::updates::InstallFailure;

use super::download::VerifiedPackage;

/// How often [`PlatformInstaller::wait_end`] asks.
const END_POLL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum InstallError {
    /// This build cannot install on this platform (notify-only).
    #[error("installing updates is not supported by this build on this platform; download the release manually")]
    Unsupported,
    /// The system refused to let the service start the installer; trying
    /// again gives the same answer.
    #[error("the system does not let the service install updates: {0}")]
    NotAllowed(String),
    #[error("update install failed: {0}")]
    Failed(String),
}

impl InstallError {
    /// The kind reported for this error; `stage` is the one for a plain
    /// failure at the point it happened.
    pub fn failure(&self, stage: InstallFailure) -> InstallFailure {
        match self {
            Self::NotAllowed(_) => InstallFailure::NotAllowed,
            Self::Unsupported | Self::Failed(_) => stage,
        }
    }
}

#[async_trait]
pub trait PlatformInstaller: Send + Sync + 'static {
    /// Manifest `platforms` key this installer consumes (for example
    /// `windows-x86_64-nsis`); `None` = notify-only.
    fn manifest_key(&self) -> Option<&'static str>;

    /// Creates (if needed) and secures the staging directory, returning it.
    /// Only the agent's own account and administrators may write there.
    fn staging_dir(&self) -> Result<PathBuf, InstallError>;

    /// Runs after verification and before the hub publishes `Installing`
    /// (UIs exit on that), so state that needs the UI still running - the
    /// Windows relaunch marker - is captured here. An error fails the
    /// install before `Installing` is announced. Default: nothing.
    async fn prepare(&self, _package: &VerifiedPackage) -> Result<(), InstallError> {
        Ok(())
    }

    /// Installs a package that already passed sha256 + signature checks. May
    /// not return on success (the installer restarts the agent).
    async fn install(&self, package: VerifiedPackage) -> Result<(), InstallError>;

    /// How the installer that was started last ended, also when an earlier
    /// agent process started it. `None` while it runs or when that cannot be
    /// told. Default: nothing outlives the agent.
    async fn ended(&self) -> Option<Result<(), InstallError>> {
        Some(Ok(()))
    }

    /// Waits, without a limit, until the started installer has ended.
    async fn wait_end(&self) -> Result<(), InstallError> {
        loop {
            if let Some(end) = self.ended().await {
                return end;
            }
            tokio::time::sleep(END_POLL).await;
        }
    }

    /// How long an install may take before it is reported as overdue.
    /// Default: never.
    fn overdue_after(&self) -> Option<Duration> {
        None
    }
}

/// Reports updates but never installs.
#[derive(Debug, Default, Clone, Copy)]
pub struct NotifyOnlyInstaller;

#[async_trait]
impl PlatformInstaller for NotifyOnlyInstaller {
    fn manifest_key(&self) -> Option<&'static str> {
        None
    }

    fn staging_dir(&self) -> Result<PathBuf, InstallError> {
        Err(InstallError::Unsupported)
    }

    async fn install(&self, _package: VerifiedPackage) -> Result<(), InstallError> {
        Err(InstallError::Unsupported)
    }
}

/// The installer for this build; the body differs per `cfg`.
pub fn platform_installer() -> Arc<dyn PlatformInstaller> {
    #[cfg(windows)]
    {
        if let Some(installer) = windows_installer() {
            return installer;
        }
    }
    // deb/rpm via the root helper; AppImage / tarball / non-service runs
    // stay notify-only.
    #[cfg(target_os = "linux")]
    {
        if let Some(installer) = super::install_linux::platform_installer() {
            return installer;
        }
    }
    Arc::new(NotifyOnlyInstaller)
}

/// 12-3: the NSIS installer, only as the LocalSystem service (it needs
/// admin to install and `SE_TCB_NAME` to relaunch the UI); a console agent
/// stays notify-only.
#[cfg(windows)]
fn windows_installer() -> Option<Arc<dyn PlatformInstaller>> {
    use super::install_windows::WindowsInstaller;
    if !WindowsInstaller::runs_as_local_system() {
        return None;
    }
    match WindowsInstaller::production() {
        Ok(installer) => Some(Arc::new(installer)),
        Err(err) => {
            tracing::warn!(%err, "update installer unavailable; updates are notify-only");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_only_has_no_manifest_key_and_no_staging_dir() {
        let installer = NotifyOnlyInstaller;
        assert_eq!(installer.manifest_key(), None);
        assert_eq!(installer.staging_dir(), Err(InstallError::Unsupported));
        // CI runners can run tests as LocalSystem, where the real installer is chosen.
        #[cfg(windows)]
        if super::super::install_windows::WindowsInstaller::runs_as_local_system() {
            return;
        }
        assert_eq!(platform_installer().manifest_key(), None);
    }
}
