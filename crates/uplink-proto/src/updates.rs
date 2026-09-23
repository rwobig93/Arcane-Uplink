//! `updates` pillar: release checks, update settings and agent-driven install
//! (items 12-1, 12-2; plan decision 4 option B - the agent installs).
//!
//! Unknown is data, not a guess: [`UpdateStatus::latest`] is `None` whenever
//! the last check failed or has not run, and "up to date" is only ever
//! reported from a successfully parsed manifest
//! ([`ReleaseInfo::update_available`] `== false`).
//!
//! There is no `Act` namespace (item 12-7): [`ConfigureCommand::Install`]
//! carries only a version, and the agent installs nothing but the latest
//! release from its fixed manifest URL, strictly newer than itself and
//! sha256 + minisign-verified against the embedded key - so a caller
//! authorised for `Configure` may request it (see
//! `docs/security/privilege-boundary-review.md`, "In-app updates").

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-export")]
use ts_rs::TS;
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
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
pub enum ReadCommand {
    /// Current [`UpdateStatus`] (`updates_status`).
    Status,
    /// Current [`UpdateSettings`].
    Settings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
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
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
pub enum Response {
    Status(Box<UpdateStatus>),
    Settings(UpdateSettings),
}

/// Persisted update settings (agent settings key `updates.settings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
#[serde(default)]
pub struct UpdateSettings {
    /// Check at startup and every 6 hours. Default `true`.
    pub check_enabled: bool,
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
            auto_update: false,
            allowed_hours: DEFAULT_ALLOWED_HOURS,
        }
    }
}

/// What the agent knows about updates. `latest == None` means unknown.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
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
    /// Whether this build can install updates on this platform. `false` =
    /// notify-only (use [`ReleaseInfo::release_page_url`]).
    pub install_supported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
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
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
#[serde(default)]
pub struct ReleaseAsset {
    /// Manifest platform key, e.g. `windows-x86_64-nsis`.
    pub platform_key: String,
    /// Release asset file name the signature must name.
    pub file_name: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
pub enum InstallState {
    #[default]
    Idle,
    /// Downloading, then verifying sha256 + signature.
    Downloading { version: String },
    /// Handed to the platform installer; the agent restarts when it succeeds.
    Installing { version: String },
    /// Not retried automatically until a newer version or a manual retry.
    Failed { version: String, reason: String },
}

impl InstallState {
    /// Whether an install is running (a second one is refused).
    pub fn in_progress(&self) -> bool {
        matches!(self, Self::Downloading { .. } | Self::Installing { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
pub enum Topic {
    /// Current status immediately, then every change.
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(TS))]
#[cfg_attr(feature = "ts-export", ts(export, export_to = "updates/"))]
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
            install_supported: true,
        };
        let encoded = FrameCodec::encode(&Response::Status(Box::new(full.clone()))).unwrap();
        assert_eq!(
            FrameCodec::decode::<Response>(&encoded).unwrap(),
            Response::Status(Box::new(full))
        );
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
