//! Agent-side updater (items 12-1/12-2; decision 4 option B: the agent
//! checks, verifies and installs, so auto-update can run unattended).
//!
//! - [`checker`] - fixed-URL `latest.json` fetch + semver compare; any failure is unknown.
//! - [`verify`] - sha256 + minisign (embedded `packaging/updater/updater.pub`), shared by all installers.
//! - [`download`] - capped streaming download into a staging dir; yields a [`download::VerifiedPackage`] only after verification.
//! - [`settings`] - `updates.settings` (`check_enabled`, `auto_update`, "Auto Update Allowed Hours").
//! - [`hub`] - [`UpdatesHub`]: status watch, check schedule, install state machine; [`service`] serves it as the `updates` pillar.
//! - [`scheduler::AutoUpdateScheduler`] - 12-6's [`UpdateTick`], registered in [`tick_hooks`]; runs every [`hub::TICK_INTERVAL`] with [`WallClock`] time, reading [`UpdatesHub::settings`], [`UpdatesHub::latest_release`], [`UpdatesHub::local_clock`] and calling [`UpdatesHub::install`] at most once per newer version.
//!
//! Seams for later items (12-3/12-4 add `pub mod` lines here only):
//! - [`installer::PlatformInstaller`] - 12-3/12-4 implement it and return it from [`installer::platform_installer`]; the default [`installer::NotifyOnlyInstaller`] makes `Install` fail with `Unimplemented`.
//! - [`WallClock`] - injectable epoch clock; tests drive the schedule with a fake one.

pub mod checker;
pub mod download;
pub mod hub;
#[cfg(target_os = "linux")]
pub mod install_linux;
#[cfg(windows)]
pub mod install_windows;
pub mod installer;
#[cfg(windows)]
pub mod relaunch_windows;
pub mod scheduler;
pub mod service;
pub mod settings;
pub mod verify;

use std::sync::Arc;

use uplink_proto::query::UnixMs;

pub use hub::{UpdateTick, UpdatesDeps, UpdatesHub, TICK_INTERVAL};
pub use service::UpdatesService;

/// Wall-clock epoch time for the check schedule and tick hooks.
pub trait WallClock: Send + Sync + 'static {
    fn now_unix_ms(&self) -> UnixMs;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemWallClock;

impl WallClock for SystemWallClock {
    fn now_unix_ms(&self) -> UnixMs {
        jiff::Timestamp::now().as_millisecond()
    }
}

/// Hooks run on every [`UpdatesHub::run`] tick: [`scheduler::AutoUpdateScheduler`],
/// which starts an unattended install once per newer version inside "Auto
/// Update Allowed Hours".
pub fn tick_hooks() -> Vec<Arc<dyn UpdateTick>> {
    vec![Arc::new(scheduler::AutoUpdateScheduler::new())]
}
