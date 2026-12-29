//! `updates` pillar: release checks, update settings and agent-driven install
//! (the agent installs).
//!
//! Unknown is data, not a guess: [`UpdateStatus::latest`] is `None` whenever
//! the last check failed or has not run, and "up to date" is only ever
//! reported from a successfully parsed manifest
//! ([`ReleaseInfo::update_available`] `== false`).
//!
//! There is no `Act` namespace: [`ConfigureCommand::Install`]
//! carries only a version, and the agent installs nothing but the latest
//! release from its fixed manifest URL, strictly newer than itself and
//! sha256 + minisign-verified against the embedded key - so a caller
//! authorised for `Configure` may request it (see
//! `docs/security/privilege-boundary-review.md`, "In-app updates").

use serde::{Deserialize, Serialize};
use uplink_core::tier::PermissionTier;

use crate::pillar::{PillarCommand, PillarTopic};
use crate::query::UnixMs;
use crate::schedule::QuietHours;

pub const PILLAR: &str = "updates";

/// Default "Auto Update Allowed Hours" window: 03:00-05:00 agent-local time.
pub const DEFAULT_ALLOWED_HOURS: QuietHours = QuietHours {
    enabled: true,
    start_minute_of_day: 3 * 60,
    end_minute_of_day: 5 * 60,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadCommand {
    /// Current [`UpdateStatus`] (`updates_status`).
    Status,
    /// Current [`UpdateSettings`].
    Settings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigureCommand {
    /// Checks the fixed release manifest now and answers with the resulting
    /// status (`updates_check_now`). Runs even when `check_enabled` is off.
    CheckNow,
    /// Replaces the update settings (`updates_set_settings`); answers with the
    /// stored value.
    SetSettings(UpdateSettings),
    /// Downloads, verifies and installs `version` (`updates_install`). Refused
    /// unless it equals the latest known release, that release is newer than
    /// the running agent and this build can install on this platform. The
    /// version is the only caller input: no URL, path or package is accepted.
    Install { version: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Status(Box<UpdateStatus>),
    Settings(UpdateSettings),
}

/// Default hours between automatic update checks.
pub const DEFAULT_CHECK_INTERVAL_HOURS: u32 = 12;
/// Shortest accepted `check_interval_hours`.
pub const MIN_CHECK_INTERVAL_HOURS: u32 = 1;
/// Longest accepted `check_interval_hours` (one week).
pub const MAX_CHECK_INTERVAL_HOURS: u32 = 168;

/// Persisted update settings (agent settings key `updates.settings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSettings {
    /// Check at startup and every `check_interval_hours`. Default `true`.
    pub check_enabled: bool,
    /// Hours between automatic checks, within
    /// [`MIN_CHECK_INTERVAL_HOURS`]..=[`MAX_CHECK_INTERVAL_HOURS`]. Default 12.
    pub check_interval_hours: u32,
    /// Install newer verified releases unattended inside `allowed_hours`.
    /// Default `false`.
    pub auto_update: bool,
    /// "Auto Update Allowed Hours", agent-local time. A disabled or empty
    /// window never allows an unattended install. Default 03:00-05:00.
    pub allowed_hours: QuietHours,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            check_enabled: true,
            check_interval_hours: DEFAULT_CHECK_INTERVAL_HOURS,
            auto_update: false,
            allowed_hours: DEFAULT_ALLOWED_HOURS,
        }
    }
}

/// What the agent knows about updates. `latest == None` means unknown.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateStatus {
    /// Running agent version.
    pub current: String,
    /// Latest release from the last successful check; `None` = unknown.
    pub latest: Option<ReleaseInfo>,
    /// When the last check attempt finished; `None` = never checked.
    pub checked_at_unix_ms: Option<UnixMs>,
    /// Why the last check attempt failed; `None` when it succeeded.
    pub error: Option<String>,
    pub install: InstallState,
    /// `install` is [`InstallState::Installing`] for longer than usual. The
    /// installer still runs and nothing ends it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub install_overdue: bool,
    /// Why `install` is [`InstallState::Failed`]; [`InstallFailure::Unknown`]
    /// in every other state and from an agent that does not report it.
    pub install_failure: InstallFailure,
    /// How the last install whose installer was started ended; `None` when
    /// there was none or its end is not known yet.
    pub last_install: Option<InstallOutcome>,
    /// Whether this build can install updates on this platform. `false` =
    /// notify-only (use [`ReleaseInfo::release_page_url`]).
    pub install_supported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseInfo {
    pub version: String,
    /// Manifest `pub_date`; `None` when absent or not RFC 3339.
    pub pub_date_unix_ms: Option<UnixMs>,
    pub notes: String,
    /// `version` is newer than [`UpdateStatus::current`].
    pub update_available: bool,
    /// GitLab release page for `version`.
    pub release_page_url: String,
    /// This platform's installer; `None` when the manifest has no entry for
    /// it or the build is notify-only.
    pub asset: Option<ReleaseAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseAsset {
    /// Manifest platform key, e.g. `windows-x86_64-nsis`.
    pub platform_key: String,
    /// Release asset file name the signature must name.
    pub file_name: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum InstallState {
    #[default]
    Idle,
    /// Downloading, then verifying sha256 + signature.
    Downloading { version: String },
    /// Handed to the platform installer; the agent restarts when it succeeds.
    Installing { version: String },
    /// `reason` is raw error text for the log; [`UpdateStatus::install_failure`]
    /// says what a person can do about it.
    Failed { version: String, reason: String },
}

/// Why an install failed. Only add unit variants, before
/// [`InstallFailure::Unknown`]: a build that does not know a kind reads it
/// as `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum InstallFailure {
    /// The package could not be fetched (network or server error).
    Download,
    /// The system has no usable certificate store.
    Certificates,
    /// The package did not pass the checksum or signature check.
    Verification,
    /// The package or the install record could not be saved.
    Storage,
    /// The system could not be prepared for the installer, which did not run.
    NotReady,
    /// The system does not let the service start the installer.
    NotAllowed,
    /// The installer stopped with an error.
    Installer,
    /// The installer ran, but the service started again with the old version.
    NotInstalled,
    #[default]
    #[serde(other)]
    Unknown,
}

/// The end of an install whose installer was started.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallOutcome {
    pub version: String,
    /// The version that started the installer.
    pub from_version: String,
    pub succeeded: bool,
    pub started_at_unix_ms: UnixMs,
    pub finished_at_unix_ms: UnixMs,
}

impl InstallState {
    /// Whether an install is running (a second one is refused).
    pub fn in_progress(&self) -> bool {
        matches!(self, Self::Downloading { .. } | Self::Installing { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Topic {
    /// Current status immediately, then every change.
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Status(UpdateStatus),
}

impl PillarCommand for Command {
    const PILLAR: &'static str = PILLAR;
    type Response = Response;

    fn tier(&self) -> PermissionTier {
        match self {
            Command::Read(_) => PermissionTier::Read,
            Command::Configure(_) => PermissionTier::Configure,
        }
    }
}

impl PillarTopic for Topic {
    const PILLAR: &'static str = PILLAR;
    type Event = Event;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::FrameCodec;
    use crate::envelope::Request;

    #[test]
    fn tier_is_derived_from_the_namespace() {
        let cases = [
            (Command::Read(ReadCommand::Status), PermissionTier::Read),
            (Command::Read(ReadCommand::Settings), PermissionTier::Read),
            (
                Command::Configure(ConfigureCommand::CheckNow),
                PermissionTier::Configure,
            ),
            (
                Command::Configure(ConfigureCommand::SetSettings(UpdateSettings::default())),
                PermissionTier::Configure,
            ),
            (
                Command::Configure(ConfigureCommand::Install {
                    version: "1.0.0".into(),
                }),
                PermissionTier::Configure,
            ),
        ];
        for (command, tier) in cases {
            let request = Request::from_command(&command).unwrap();
            assert_eq!(request.tier, tier, "{command:?}");
            assert_eq!(request.pillar, PILLAR);
        }
    }

    #[test]
    fn settings_default_to_checks_on_auto_update_off_and_three_to_five() {
        let settings = UpdateSettings::default();
        assert!(settings.check_enabled);
        assert!(!settings.auto_update);
        assert_eq!(
            settings.allowed_hours,
            QuietHours {
                enabled: true,
                start_minute_of_day: 180,
                end_minute_of_day: 300,
            }
        );
        assert!(settings.allowed_hours.contains(4 * 60));
        assert!(!settings.allowed_hours.contains(5 * 60));
    }

    /// Missing fields take the documented defaults, never `false`/zero.
    #[test]
    fn partial_settings_fill_in_the_defaults() {
        #[derive(Serialize)]
        struct OnlyAutoUpdate {
            auto_update: bool,
        }
        let encoded = FrameCodec::encode(&OnlyAutoUpdate { auto_update: true }).unwrap();
        let decoded: UpdateSettings = FrameCodec::decode(&encoded).unwrap();
        assert_eq!(
            decoded,
            UpdateSettings {
                auto_update: true,
                ..UpdateSettings::default()
            }
        );
        assert_eq!(decoded.check_interval_hours, 12);
    }

    #[test]
    fn interval_defaults_to_twelve_hours_within_bounds() {
        let settings = UpdateSettings::default();
        assert_eq!(settings.check_interval_hours, 12);
        assert!((MIN_CHECK_INTERVAL_HOURS..=MAX_CHECK_INTERVAL_HOURS)
            .contains(&settings.check_interval_hours));
    }

    #[test]
    fn status_round_trips_and_defaults_to_unknown() {
        let status = UpdateStatus::default();
        assert_eq!(status.latest, None);
        assert_eq!(status.install, InstallState::Idle);
        assert!(!status.install_supported);

        let full = UpdateStatus {
            current: "0.1.0".into(),
            latest: Some(ReleaseInfo {
                version: "0.2.0".into(),
                pub_date_unix_ms: Some(1),
                notes: "n".into(),
                update_available: true,
                release_page_url: "https://example.invalid/v0.2.0".into(),
                asset: Some(ReleaseAsset {
                    platform_key: "windows-x86_64-nsis".into(),
                    file_name: "f".into(),
                    url: "u".into(),
                }),
            }),
            checked_at_unix_ms: Some(2),
            error: None,
            install: InstallState::Failed {
                version: "0.2.0".into(),
                reason: "r".into(),
            },
            install_overdue: false,
            install_failure: InstallFailure::NotAllowed,
            last_install: Some(InstallOutcome {
                version: "0.2.0".into(),
                from_version: "0.1.0".into(),
                succeeded: false,
                started_at_unix_ms: 3,
                finished_at_unix_ms: 4,
            }),
            install_supported: true,
        };
        let encoded = FrameCodec::encode(&Response::Status(Box::new(full.clone()))).unwrap();
        assert_eq!(
            FrameCodec::decode::<Response>(&encoded).unwrap(),
            Response::Status(Box::new(full))
        );
    }

    /// The status as agents and apps up to 1.4.0 know it.
    #[derive(Debug, PartialEq, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct StatusV140 {
        current: String,
        latest: Option<ReleaseInfo>,
        checked_at_unix_ms: Option<UnixMs>,
        error: Option<String>,
        install: InstallState,
        install_supported: bool,
    }

    #[test]
    fn a_status_is_readable_across_versions_in_both_directions() {
        let install = InstallState::Failed {
            version: "0.2.0".into(),
            reason: "r".into(),
        };
        let old = StatusV140 {
            current: "0.1.0".into(),
            install: install.clone(),
            ..StatusV140::default()
        };
        let read: UpdateStatus = FrameCodec::decode(&FrameCodec::encode(&old).unwrap()).unwrap();
        assert_eq!(read.install, install);
        assert_eq!(read.install_failure, InstallFailure::Unknown);
        assert_eq!(read.last_install, None);

        let new = UpdateStatus {
            current: "0.1.0".into(),
            install,
            install_failure: InstallFailure::NotAllowed,
            last_install: Some(InstallOutcome::default()),
            ..UpdateStatus::default()
        };
        let read: StatusV140 = FrameCodec::decode(&FrameCodec::encode(&new).unwrap()).unwrap();
        assert_eq!(read, old);
        let read: StatusV140 = serde_json::from_value(serde_json::to_value(&new).unwrap()).unwrap();
        assert_eq!(read, old);
    }

    #[test]
    fn a_failure_kind_from_a_newer_agent_reads_as_unknown() {
        #[derive(Serialize)]
        struct Newer {
            current: &'static str,
            install_failure: &'static str,
        }
        let newer = Newer {
            current: "9.0.0",
            install_failure: "NotInventedYet",
        };
        let read: UpdateStatus = FrameCodec::decode(&FrameCodec::encode(&newer).unwrap()).unwrap();
        assert_eq!(read.current, "9.0.0");
        assert_eq!(read.install_failure, InstallFailure::Unknown);
        let read: UpdateStatus =
            serde_json::from_value(serde_json::to_value(&newer).unwrap()).unwrap();
        assert_eq!(read.install_failure, InstallFailure::Unknown);
    }

    #[test]
    fn only_running_states_count_as_in_progress() {
        let v = || "1.0.0".to_string();
        assert!(!InstallState::Idle.in_progress());
        assert!(InstallState::Downloading { version: v() }.in_progress());
        assert!(InstallState::Installing { version: v() }.in_progress());
        assert!(!InstallState::Failed {
            version: v(),
            reason: "x".into()
        }
        .in_progress());
    }
}
