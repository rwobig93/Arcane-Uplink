//! Agent version events: a changed running version at startup, and a newer
//! release becoming available. Both remember what they already reported in
//! the settings store, so a restart does not repeat them.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::events::{EventKind, PILLAR};
use uplink_proto::updates::UpdateStatus;

use super::{EventDraft, EventSink};
use crate::runtime::persistence::StoreBridge;
use crate::updates::UpdatesHub;

const LAST_AGENT_VERSION: &str = "last_agent_version";
const LAST_ANNOUNCED_UPDATE: &str = "last_announced_update";

pub struct AgentVersionEvents {
    settings: Arc<dyn SettingsStore>,
    sink: EventSink,
}

impl AgentVersionEvents {
    pub fn new(settings: Arc<dyn SettingsStore>, sink: EventSink) -> Self {
        Self { settings, sink }
    }

    /// Reports the startup version change, then every newly available
    /// release until `shutdown`.
    pub async fn run(self, updates: Arc<UpdatesHub>, shutdown: CancellationToken) {
        self.record_version(env!("CARGO_PKG_VERSION"), StoreBridge::now_unix_ms())
            .await;
        let mut status = updates.subscribe();
        loop {
            let current = status.borrow_and_update().clone();
            self.announce_update(&current, StoreBridge::now_unix_ms())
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
                "Agent updated",
                format!("Arcane Uplink changed from {previous} to {current}"),
            )
            .with_dedup_key(format!("agent-version:{previous}:{current}")),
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
        self.sink.emit(
            EventDraft::new(
                EventKind::AgentUpdateAvailable,
                now,
                "Update available",
                format!(
                    "Arcane Uplink {} is available (running {})",
                    release.version, status.current
                ),
            )
            .with_dedup_key(format!("agent-update:{}", release.version)),
        );
    }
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
        assert!(draft.summary.contains("1.0.0") && draft.summary.contains("1.1.0"));
        events.record_version("1.1.0", 4).await;
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn an_available_release_is_announced_once_per_version() {
        let (events, mut rx) = watcher();
        events.announce_update(&status("1.1.0", false), 1).await;
        assert!(rx.try_recv().is_err(), "not newer than the running agent");
        events.announce_update(&status("1.1.0", true), 2).await;
        let draft = rx.try_recv().expect("announced");
        assert_eq!(draft.kind, EventKind::AgentUpdateAvailable);
        events.announce_update(&status("1.1.0", true), 3).await;
        assert!(rx.try_recv().is_err(), "same version is not repeated");
        events.announce_update(&status("1.2.0", true), 4).await;
        assert!(rx.try_recv().is_ok(), "a newer version is announced");
    }
}
