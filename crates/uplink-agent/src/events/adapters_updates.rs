//! Agent version events: a changed running version at startup, a newer
//! release becoming available, and an update that did not install. All
//! remember what they already reported in the settings store, so a restart
//! does not repeat them.

use std::sync::Arc;

use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::events::{field, EventKind, PILLAR};
use uplink_proto::updates::UpdateStatus;

use super::{EventDraft, EventSink};
use crate::updates::UpdatesHub;

const LAST_AGENT_VERSION: &str = "last_agent_version";
const LAST_ANNOUNCED_UPDATE: &str = "last_announced_update";
const LAST_REPORTED_FAILURE: &str = "last_reported_update_failure";

pub struct AgentVersionEvents {
    settings: Arc<dyn SettingsStore>,
    sink: EventSink,
}

impl AgentVersionEvents {
    pub fn new(settings: Arc<dyn SettingsStore>, sink: EventSink) -> Self {
        Self { settings, sink }
    }

    /// Reports the startup version change, then every newly available release
    /// and failed install until `shutdown`.
    pub async fn run(self, updates: Arc<UpdatesHub>, shutdown: CancellationToken) {
        self.record_version(env!("CARGO_PKG_VERSION"), uplink_core::time::now_unix_ms())
            .await;
        let mut status = updates.subscribe();
        loop {
            let current = status.borrow_and_update().clone();
            self.announce_update(&current, uplink_core::time::now_unix_ms())
                .await;
            self.report_failed_install(&current, uplink_core::time::now_unix_ms())
                .await;
            tokio::select! {
                _ = shutdown.cancelled() => break,
                changed = status.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }
    }

    /// Emits `AgentVersionChanged` when `current` differs from the version
    /// stored by the previous run; the first run only records it.
    pub async fn record_version(&self, current: &str, now: i64) {
        let key = settings_key(PILLAR, LAST_AGENT_VERSION);
        let previous: String = match self.settings.load_or_default(&key).await {
            Ok(previous) => previous,
            Err(err) => {
                tracing::warn!(%err, "stored agent version unreadable; not reporting a change");
                return;
            }
        };
        if previous == current {
            return;
        }
        if let Err(err) = self.settings.save_typed(&key, &current.to_owned()).await {
            tracing::warn!(%err, "agent version not stored; not reporting a change");
            return;
        }
        if previous.is_empty() {
            return;
        }
        self.sink.emit(
            EventDraft::new(
                EventKind::AgentVersionChanged,
                now,
                "Arcane Uplink updated",
                format!("Updated from {previous} to {current}"),
            )
            .with_dedup_key(format!("agent-version:{previous}:{current}"))
            .with_field(field::VERSION, current)
            .with_field(field::FROM_VERSION, previous),
        );
    }

    /// Emits `AgentUpdateAvailable` once per release version.
    pub async fn announce_update(&self, status: &UpdateStatus, now: i64) {
        let Some(release) = status
            .latest
            .as_ref()
            .filter(|release| release.update_available && !release.version.is_empty())
        else {
            return;
        };
        let key = settings_key(PILLAR, LAST_ANNOUNCED_UPDATE);
        let announced: String = self
            .settings
            .load_or_default(&key)
            .await
            .unwrap_or_default();
        if announced == release.version {
            return;
        }
        if let Err(err) = self.settings.save_typed(&key, &release.version).await {
            tracing::warn!(%err, "announced update not stored; not reporting it");
            return;
        }
        let mut draft = EventDraft::new(
            EventKind::AgentUpdateAvailable,
            now,
            "Arcane Uplink update available",
            format!(
                "Version {} is available. You are running {}.",
                release.version, status.current
            ),
        )
        .with_dedup_key(format!("agent-update:{}", release.version))
        .with_field(field::VERSION, release.version.clone())
        .with_field(field::CURRENT_VERSION, status.current.clone())
        .with_field(field::RELEASE_URL, release.release_page_url.clone())
        .with_field(field::NOTES, release.notes.clone());
        if let Some(pub_date) = release.pub_date_unix_ms.and_then(format_pub_date) {
            draft = draft.with_field(field::PUB_DATE, pub_date);
        }
        if let Some(asset) = &release.asset {
            draft = draft.with_field(field::ASSET, asset.file_name.clone());
        }
        self.sink.emit(draft);
    }

    /// Emits one event per install whose installer was started but did not
    /// install the version. A successful one shows as `AgentVersionChanged`.
    /// Uses `AgentUpdateAvailable` because the update still is, and its event
    /// leads to the update settings.
    pub async fn report_failed_install(&self, status: &UpdateStatus, now: i64) {
        let Some(install) = status
            .last_install
            .as_ref()
            .filter(|install| !install.succeeded)
        else {
            return;
        };
        let id = format!("{}:{}", install.version, install.started_at_unix_ms);
        let key = settings_key(PILLAR, LAST_REPORTED_FAILURE);
        let reported: String = self
            .settings
            .load_or_default(&key)
            .await
            .unwrap_or_default();
        if reported == id {
            return;
        }
        if let Err(err) = self.settings.save_typed(&key, &id).await {
            tracing::warn!(%err, "failed update not stored; not reporting it");
            return;
        }
        self.sink.emit(
            EventDraft::new(
                EventKind::AgentUpdateAvailable,
                now,
                "Arcane Uplink update did not install",
                format!(
                    "Version {} was not installed. You are still running {}.",
                    install.version, status.current
                ),
            )
            .with_dedup_key(format!("agent-update-failed:{id}"))
            .with_field(field::VERSION, install.version.clone())
            .with_field(field::CURRENT_VERSION, status.current.clone()),
        );
    }
}

fn format_pub_date(unix_ms: i64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(unix_ms) * 1_000_000)
        .ok()?
        .format(&Rfc3339)
        .ok()
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;
    use uplink_collectors::service::MemorySettingsStore;
    use uplink_proto::updates::ReleaseInfo;

    use super::*;

    fn watcher() -> (AgentVersionEvents, mpsc::Receiver<EventDraft>) {
        let (sink, rx) = EventSink::channel(8);
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        (AgentVersionEvents::new(settings, sink), rx)
    }

    fn status(latest: &str, available: bool) -> UpdateStatus {
        UpdateStatus {
            current: "1.0.0".into(),
            latest: Some(ReleaseInfo {
                version: latest.into(),
                update_available: available,
                ..ReleaseInfo::default()
            }),
            ..UpdateStatus::default()
        }
    }

    fn value<'a>(draft: &'a EventDraft, key: &str) -> Option<&'a str> {
        draft
            .fields
            .iter()
            .find(|field| field.key == key)
            .map(|field| field.value.as_str())
    }

    #[tokio::test]
    async fn an_announcement_carries_release_details() {
        let (events, mut rx) = watcher();
        let mut status = status("1.1.0", true);
        let release = status.latest.as_mut().expect("latest");
        release.notes = "Fixes".into();
        release.release_page_url = "https://example.test/r/1.1.0".into();
        release.pub_date_unix_ms = Some(1_700_000_000_000);
        release.asset = Some(uplink_proto::updates::ReleaseAsset {
            file_name: "setup.exe".into(),
            ..Default::default()
        });
        events.announce_update(&status, 1).await;
        let draft = rx.try_recv().expect("announced");
        for (key, expected) in [
            (field::VERSION, "1.1.0"),
            (field::CURRENT_VERSION, "1.0.0"),
            (field::RELEASE_URL, "https://example.test/r/1.1.0"),
            (field::PUB_DATE, "2023-11-14T22:13:20Z"),
            (field::ASSET, "setup.exe"),
            (field::NOTES, "Fixes"),
        ] {
            assert_eq!(value(&draft, key), Some(expected), "{key}");
        }
    }

    #[tokio::test]
    async fn only_a_changed_version_is_reported() {
        let (events, mut rx) = watcher();
        events.record_version("1.0.0", 1).await;
        assert!(rx.try_recv().is_err(), "first run records silently");
        events.record_version("1.0.0", 2).await;
        assert!(rx.try_recv().is_err(), "same version stays silent");
        events.record_version("1.1.0", 3).await;
        let draft = rx.try_recv().expect("change reported");
        assert_eq!(draft.kind, EventKind::AgentVersionChanged);
        assert_eq!(draft.title, "Arcane Uplink updated");
        assert_eq!(draft.summary, "Updated from 1.0.0 to 1.1.0");
        assert_eq!(value(&draft, field::VERSION), Some("1.1.0"));
        assert_eq!(value(&draft, field::FROM_VERSION), Some("1.0.0"));
        events.record_version("1.1.0", 4).await;
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_failed_install_is_reported_once_and_a_successful_one_is_not() {
        let (events, mut rx) = watcher();
        let mut status = status("1.1.0", true);
        status.last_install = Some(uplink_proto::updates::InstallOutcome {
            version: "1.1.0".into(),
            from_version: "1.0.0".into(),
            succeeded: true,
            started_at_unix_ms: 5,
            finished_at_unix_ms: 6,
        });
        events.report_failed_install(&status, 1).await;
        assert!(rx.try_recv().is_err());

        let install = status.last_install.as_mut().unwrap();
        install.succeeded = false;
        events.report_failed_install(&status, 2).await;
        events.report_failed_install(&status, 3).await;
        let draft = rx.try_recv().expect("reported");
        assert_eq!(draft.title, "Arcane Uplink update did not install");
        assert_eq!(
            draft.summary,
            "Version 1.1.0 was not installed. You are still running 1.0.0."
        );
        assert_eq!(value(&draft, field::VERSION), Some("1.1.0"));
        assert!(rx.try_recv().is_err(), "reported once");

        status.last_install.as_mut().unwrap().started_at_unix_ms = 9;
        events.report_failed_install(&status, 4).await;
        assert!(rx.try_recv().is_ok(), "a later retry is reported again");
    }

    #[tokio::test]
    async fn an_available_release_is_announced_once_per_version() {
        let (events, mut rx) = watcher();
        events.announce_update(&status("1.1.0", false), 1).await;
        assert!(rx.try_recv().is_err(), "not newer than the running agent");
        events.announce_update(&status("1.1.0", true), 2).await;
        let draft = rx.try_recv().expect("announced");
        assert_eq!(draft.kind, EventKind::AgentUpdateAvailable);
        assert_eq!(draft.title, "Arcane Uplink update available");
        assert_eq!(
            draft.summary,
            "Version 1.1.0 is available. You are running 1.0.0."
        );
        events.announce_update(&status("1.1.0", true), 3).await;
        assert!(rx.try_recv().is_err(), "same version is not repeated");
        events.announce_update(&status("1.2.0", true), 4).await;
        assert!(rx.try_recv().is_ok(), "a newer version is announced");
    }
}
