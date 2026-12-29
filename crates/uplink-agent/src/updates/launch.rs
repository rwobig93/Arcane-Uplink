//! [`LaunchLog`]: remembers an installer launch across the agent restart it
//! causes.
//!
//! The target version is saved before the installer starts. The agent that
//! starts next compares it with its own version: the target or newer means
//! the update worked, anything older means it did not, unless the installer
//! still runs: then the end stays open until it is known. An installer that
//! fails while the agent keeps running is recorded right away. Agents up to
//! 1.4.0 save nothing here, so an update made by one reports no outcome.

use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use uplink_collectors::error::PersistError;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::query::UnixMs;
use uplink_proto::updates::{InstallFailure, InstallOutcome, InstallState, PILLAR};

use super::installer::InstallError;

const STATE_NAME: &str = "install_launch";

/// The last installer launch; an empty `version` means there was none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct LaunchRecord {
    version: String,
    from_version: String,
    started_at_unix_ms: UnixMs,
    /// `None` until the end is known.
    result: Option<LaunchResult>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct LaunchResult {
    succeeded: bool,
    failure: InstallFailure,
    reason: String,
    finished_at_unix_ms: UnixMs,
}

impl LaunchRecord {
    /// The record as the agent running `current` sees it at its start. A
    /// recorded failure turns into a success once the version was reached:
    /// the installer finished late, or a person installed it by hand. `ended`
    /// is [`super::installer::PlatformInstaller::ended`].
    fn resolved(
        mut self,
        current: &semver::Version,
        now: UnixMs,
        ended: Option<Result<(), InstallError>>,
    ) -> Self {
        if self.version.is_empty() {
            return self;
        }
        let reached =
            semver::Version::parse(&self.version).is_ok_and(|version| *current >= version);
        if reached && !self.result.as_ref().is_some_and(|result| result.succeeded) {
            self.result = Some(LaunchResult {
                succeeded: true,
                finished_at_unix_ms: now,
                ..LaunchResult::default()
            });
        } else if !reached && self.result.is_none() {
            let (failure, reason) = match ended {
                None => return self,
                Some(Err(err)) => (err.failure(InstallFailure::Installer), err.to_string()),
                Some(Ok(())) => (
                    InstallFailure::NotInstalled,
                    format!("the installer was started, but the service is still {current}"),
                ),
            };
            self.result = Some(LaunchResult {
                succeeded: false,
                failure,
                reason,
                finished_at_unix_ms: now,
            });
        }
        self
    }
}

pub struct LaunchLog {
    store: Arc<dyn SettingsStore>,
    /// `None` when the saved record could not be read.
    record: Mutex<Option<LaunchRecord>>,
}

impl LaunchLog {
    fn key() -> String {
        settings_key(PILLAR, STATE_NAME)
    }

    /// Loads the last launch and settles how it ended, if it has.
    pub async fn load(
        store: Arc<dyn SettingsStore>,
        current: &semver::Version,
        now: UnixMs,
        ended: Option<Result<(), InstallError>>,
    ) -> Self {
        let saved: LaunchRecord = match store.load_or_default(&Self::key()).await {
            Ok(saved) => saved,
            Err(err) => {
                tracing::warn!(%err, "last update install unreadable; not installing updates unattended");
                return Self {
                    store,
                    record: Mutex::new(None),
                };
            }
        };
        let record = saved.clone().resolved(current, now, ended);
        let log = Self {
            store,
            record: Mutex::new(Some(record.clone())),
        };
        if record != saved {
            match &record.result {
                Some(result) if !result.succeeded => {
                    tracing::warn!(version = %record.version, reason = %result.reason, "update install failed");
                }
                _ => tracing::info!(version = %record.version, "update installed"),
            }
            log.save(&record).await;
        }
        log
    }

    /// Records that the installer for `version` is about to start. On an
    /// error it must not be started: nothing would stop the next agent from
    /// starting it again.
    pub async fn start(
        &self,
        version: &semver::Version,
        from: &semver::Version,
        now: UnixMs,
    ) -> Result<(), PersistError> {
        let record = LaunchRecord {
            version: version.to_string(),
            from_version: from.to_string(),
            started_at_unix_ms: now,
            result: None,
        };
        self.store.save_typed(&Self::key(), &record).await?;
        *self.record.lock() = Some(record);
        Ok(())
    }

    /// Records that the started installer failed while the agent kept running.
    pub async fn fail(&self, failure: InstallFailure, reason: &str, now: UnixMs) {
        let record = {
            let mut guard = self.record.lock();
            let Some(record) = guard.as_mut() else {
                return;
            };
            record.result = Some(LaunchResult {
                succeeded: false,
                failure,
                reason: reason.to_owned(),
                finished_at_unix_ms: now,
            });
            record.clone()
        };
        self.save(&record).await;
    }

    async fn save(&self, record: &LaunchRecord) {
        if let Err(err) = self.store.save_typed(&Self::key(), record).await {
            tracing::warn!(%err, "the end of the update install was not saved");
        }
    }

    /// Whether an unattended install of `version` is ruled out: its installer
    /// was started before, whoever asked for it, or that cannot be told.
    pub fn blocks_unattended(&self, version: &str) -> bool {
        self.record
            .lock()
            .as_ref()
            .is_none_or(|record| record.version == version)
    }

    /// Version and start of an install whose end is not known yet.
    pub fn unfinished(&self) -> Option<(String, UnixMs)> {
        let guard = self.record.lock();
        guard
            .as_ref()
            .filter(|record| !record.version.is_empty() && record.result.is_none())
            .map(|record| (record.version.clone(), record.started_at_unix_ms))
    }

    /// How the last started install ended, once known.
    pub fn outcome(&self) -> Option<InstallOutcome> {
        let guard = self.record.lock();
        let record = guard.as_ref()?;
        let result = record.result.as_ref()?;
        Some(InstallOutcome {
            version: record.version.clone(),
            from_version: record.from_version.clone(),
            succeeded: result.succeeded,
            started_at_unix_ms: record.started_at_unix_ms,
            finished_at_unix_ms: result.finished_at_unix_ms,
        })
    }

    /// The install state to start with: a failed install and one that still
    /// runs stay visible after a restart.
    pub fn initial_state(&self) -> (InstallState, InstallFailure) {
        if let Some((version, _)) = self.unfinished() {
            return (
                InstallState::Installing { version },
                InstallFailure::Unknown,
            );
        }
        let guard = self.record.lock();
        let failed = guard.as_ref().and_then(|record| {
            let result = record.result.as_ref().filter(|result| !result.succeeded)?;
            let state = InstallState::Failed {
                version: record.version.clone(),
                reason: result.reason.clone(),
            };
            Some((state, result.failure))
        });
        failed.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_collectors::service::MemorySettingsStore;

    /// Nothing runs any more, and the installer reported no error.
    const ENDED: Option<Result<(), InstallError>> = Some(Ok(()));

    fn v(version: &str) -> semver::Version {
        semver::Version::parse(version).unwrap()
    }

    fn store() -> Arc<dyn SettingsStore> {
        Arc::new(MemorySettingsStore::default())
    }

    async fn launched(store: &Arc<dyn SettingsStore>) {
        let log = LaunchLog::load(store.clone(), &v("1.0.0"), 1, ENDED).await;
        assert_eq!(log.outcome(), None);
        assert_eq!(log.initial_state(), Default::default());
        log.start(&v("1.1.0"), &v("1.0.0"), 2).await.unwrap();
    }

    #[tokio::test]
    async fn the_new_version_after_a_launch_is_a_success() {
        let store = store();
        launched(&store).await;
        let log = LaunchLog::load(store.clone(), &v("1.1.0"), 3, ENDED).await;
        let outcome = log.outcome().unwrap();
        assert!(outcome.succeeded);
        assert_eq!(
            (outcome.version.as_str(), outcome.from_version.as_str()),
            ("1.1.0", "1.0.0")
        );
        assert_eq!(log.initial_state().0, InstallState::Idle);
        let again = LaunchLog::load(store, &v("1.1.0"), 9, ENDED).await;
        assert_eq!(again.outcome(), Some(outcome), "settled once");
    }

    #[tokio::test]
    async fn an_unchanged_version_after_a_launch_is_a_failure_until_it_is_reached() {
        let store = store();
        launched(&store).await;
        for now in [3, 4] {
            let log = LaunchLog::load(store.clone(), &v("1.0.0"), now, ENDED).await;
            let outcome = log.outcome().unwrap();
            assert!(!outcome.succeeded);
            assert_eq!(outcome.finished_at_unix_ms, 3, "settled once");
            let (state, failure) = log.initial_state();
            assert!(matches!(state, InstallState::Failed { version, .. } if version == "1.1.0"));
            assert_eq!(failure, InstallFailure::NotInstalled);
            assert!(log.blocks_unattended("1.1.0"));
            assert!(!log.blocks_unattended("1.2.0"));
        }
        let log = LaunchLog::load(store, &v("1.1.0"), 5, ENDED).await;
        assert!(log.outcome().unwrap().succeeded);
        assert_eq!(log.initial_state().0, InstallState::Idle);
    }

    #[tokio::test]
    async fn the_end_stays_open_while_the_installer_runs() {
        let store = store();
        launched(&store).await;
        let log = LaunchLog::load(store.clone(), &v("1.0.0"), 3, None).await;
        assert_eq!(log.outcome(), None);
        assert_eq!(log.unfinished(), Some(("1.1.0".into(), 2)));
        assert_eq!(
            log.initial_state().0,
            InstallState::Installing {
                version: "1.1.0".into()
            }
        );
        assert!(log.blocks_unattended("1.1.0"));

        let error = Some(Err(InstallError::Failed("exit-code".into())));
        let log = LaunchLog::load(store.clone(), &v("1.0.0"), 4, error).await;
        let (state, failure) = log.initial_state();
        assert!(
            matches!(state, InstallState::Failed { reason, .. } if reason.contains("exit-code"))
        );
        assert_eq!(failure, InstallFailure::Installer);
        assert_eq!(log.unfinished(), None);

        log.start(&v("1.1.0"), &v("1.0.0"), 5).await.unwrap();
        let log = LaunchLog::load(store, &v("1.1.0"), 6, None).await;
        assert!(
            log.outcome().unwrap().succeeded,
            "the new version runs, whatever the installer still does"
        );
        assert_eq!(log.unfinished(), None);
    }

    #[tokio::test]
    async fn a_failure_seen_by_the_running_agent_keeps_its_kind_after_a_restart() {
        let store = store();
        let log = LaunchLog::load(store.clone(), &v("1.0.0"), 1, ENDED).await;
        log.start(&v("1.1.0"), &v("1.0.0"), 2).await.unwrap();
        log.fail(InstallFailure::NotAllowed, "refused", 3).await;
        let log = LaunchLog::load(store, &v("1.0.0"), 4, ENDED).await;
        assert_eq!(log.outcome().unwrap().finished_at_unix_ms, 3);
        assert_eq!(log.initial_state().1, InstallFailure::NotAllowed);
    }

    #[tokio::test]
    async fn an_unreadable_record_reports_nothing_and_blocks_unattended_installs() {
        let store = store();
        store.save(&LaunchLog::key(), vec![0xC1]).await.unwrap();
        let log = LaunchLog::load(store, &v("1.0.0"), 1, ENDED).await;
        assert_eq!(log.outcome(), None);
        assert_eq!(log.initial_state().0, InstallState::Idle);
        assert!(log.blocks_unattended("1.1.0"));
        log.start(&v("1.1.0"), &v("1.0.0"), 2).await.unwrap();
        assert!(
            !log.blocks_unattended("1.2.0"),
            "a manual install repairs it"
        );
    }
}
