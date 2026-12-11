//! Agent lifecycle events: started (and whether the last run ended without a
//! clean stop), stopping, restarting, paused, resumed and a changed privilege
//! mode. A running marker and the last privilege mode live in the settings
//! store so the next start can tell what the previous run did.

use std::sync::Arc;

use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_core::collector::PrivilegeMode;
use uplink_proto::events::{field, EventKind, PILLAR};

use super::{EventDraft, EventSink};
use crate::agent_pillar::ServiceLifecycle;
use crate::shutdown::StopReason;

const RUNNING_SINCE: &str = "service_running_since";
const LAST_PRIVILEGE_MODE: &str = "service_last_privilege_mode";

/// Reason code of a start that follows a run whose marker was never cleared.
pub const REASON_UNEXPECTED_STOP: &str = "unexpected_stop";

#[derive(Clone)]
pub struct AgentServiceEvents {
    settings: Arc<dyn SettingsStore>,
    sink: EventSink,
}

impl AgentServiceEvents {
    pub fn new(settings: Arc<dyn SettingsStore>, sink: EventSink) -> Self {
        Self { settings, sink }
    }

    /// Reports the start, then a privilege mode that differs from the last
    /// run's, and marks the agent as running until [`Self::record_stop`].
    pub async fn record_start(&self, mode: PrivilegeMode, now: i64) {
        let running_key = settings_key(PILLAR, RUNNING_SINCE);
        let previous_start: i64 = self
            .settings
            .load_or_default(&running_key)
            .await
            .unwrap_or_default();
        if let Err(err) = self.settings.save_typed(&running_key, &now).await {
            tracing::warn!(%err, "running marker not stored");
        }

        let unexpected = previous_start > 0;
        let mut started = Self::draft(
            "started",
            now,
            "Arcane Uplink started",
            if unexpected {
                "Arcane Uplink service started after an unexpected stop"
            } else {
                "Arcane Uplink service started"
            },
        );
        if unexpected {
            started = started
                .with_field(field::REASON, REASON_UNEXPECTED_STOP)
                .with_field(field::SINCE_MS, previous_start.to_string());
        }
        self.sink.emit(started);

        let mode_key = settings_key(PILLAR, LAST_PRIVILEGE_MODE);
        let current = mode_id(mode);
        let previous: String = self
            .settings
            .load_or_default(&mode_key)
            .await
            .unwrap_or_default();
        if previous == current {
            return;
        }
        if let Err(err) = self
            .settings
            .save_typed(&mode_key, &current.to_owned())
            .await
        {
            tracing::warn!(%err, "privilege mode not stored; not reporting a change");
            return;
        }
        if !previous.is_empty() {
            self.sink.emit(
                Self::draft(
                    "privilege_changed",
                    now,
                    "Arcane Uplink privilege mode changed",
                    format!("Privilege mode changed from {previous} to {current}"),
                )
                .with_field(field::REASON, current),
            );
        }
    }

    /// Reports the stop in progress and clears the running marker. The
    /// drafts are written when the events hub drains its queue on shutdown,
    /// so call this before the runtime cancels its background tasks.
    pub async fn record_stop(&self, reason: StopReason, now: i64) {
        let (status, title, summary) = match reason {
            StopReason::Terminated => (
                "stopping",
                "Arcane Uplink stopping",
                "Arcane Uplink service is stopping",
            ),
            StopReason::Restart => (
                "restarting",
                "Arcane Uplink restarting",
                "Arcane Uplink service is restarting",
            ),
        };
        self.sink.emit(Self::draft(status, now, title, summary));
        let key = settings_key(PILLAR, RUNNING_SINCE);
        if let Err(err) = self.settings.save_typed(&key, &0_i64).await {
            tracing::warn!(%err, "running marker not cleared");
        }
    }

    pub fn record_pause(&self, paused: bool, now: i64) {
        let draft = if paused {
            Self::draft(
                "paused",
                now,
                "Arcane Uplink paused",
                "Arcane Uplink service paused; collection is stopped",
            )
        } else {
            Self::draft(
                "resumed",
                now,
                "Arcane Uplink resumed",
                "Arcane Uplink service resumed; collection restarted",
            )
        };
        self.sink.emit(draft);
    }

    /// The key carries the instant so repeats of one status stay distinct
    /// inside the hub's dedup window.
    fn draft(
        status: &'static str,
        now: i64,
        title: &'static str,
        summary: impl Into<String>,
    ) -> EventDraft {
        EventDraft::new(EventKind::AgentServiceChanged, now, title, summary)
            .with_dedup_key(format!("agent-service:{status}:{now}"))
            .with_field(field::SERVICE_STATUS, status)
    }
}

impl ServiceLifecycle for AgentServiceEvents {
    fn paused_changed(&self, paused: bool) {
        self.record_pause(paused, uplink_core::time::now_unix_ms());
    }
}

fn mode_id(mode: PrivilegeMode) -> &'static str {
    match mode {
        PrivilegeMode::Privileged => "privileged",
        PrivilegeMode::Degraded => "degraded",
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;
    use uplink_collectors::service::MemorySettingsStore;

    use super::*;

    fn watcher() -> (AgentServiceEvents, mpsc::Receiver<EventDraft>) {
        let (sink, rx) = EventSink::channel(8);
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        (AgentServiceEvents::new(settings, sink), rx)
    }

    fn value<'a>(draft: &'a EventDraft, key: &str) -> Option<&'a str> {
        draft
            .fields
            .iter()
            .find(|field| field.key == key)
            .map(|field| field.value.as_str())
    }

    fn status(draft: &EventDraft) -> &str {
        assert_eq!(draft.kind, EventKind::AgentServiceChanged);
        value(draft, field::SERVICE_STATUS).expect("status")
    }

    #[tokio::test]
    async fn a_marker_left_set_reports_an_unexpected_stop() {
        let (events, mut rx) = watcher();
        events.record_start(PrivilegeMode::Privileged, 10).await;
        assert_eq!(status(&rx.try_recv().expect("first start")), "started");
        events.record_start(PrivilegeMode::Privileged, 20).await;
        let draft = rx.try_recv().expect("second start");
        assert_eq!(status(&draft), "started");
        assert_eq!(value(&draft, field::REASON), Some(REASON_UNEXPECTED_STOP));
        assert_eq!(value(&draft, field::SINCE_MS), Some("10"));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_clean_stop_makes_the_next_start_plain() {
        let (events, mut rx) = watcher();
        events.record_start(PrivilegeMode::Privileged, 10).await;
        events.record_stop(StopReason::Terminated, 15).await;
        events.record_start(PrivilegeMode::Privileged, 20).await;
        let seen: Vec<EventDraft> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        let statuses: Vec<&str> = seen.iter().map(status).collect();
        assert_eq!(statuses, ["started", "stopping", "started"]);
        assert_eq!(value(&seen[2], field::REASON), None);
    }

    #[tokio::test]
    async fn a_restart_stop_is_reported_as_restarting() {
        let (events, mut rx) = watcher();
        events.record_stop(StopReason::Restart, 5).await;
        assert_eq!(status(&rx.try_recv().expect("restarting")), "restarting");
    }

    #[tokio::test]
    async fn pause_and_resume_each_emit_once() {
        let (events, mut rx) = watcher();
        events.record_pause(true, 1);
        events.record_pause(false, 2);
        assert_eq!(status(&rx.try_recv().expect("paused")), "paused");
        assert_eq!(status(&rx.try_recv().expect("resumed")), "resumed");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn only_a_changed_privilege_mode_is_reported() {
        let (events, mut rx) = watcher();
        events.record_start(PrivilegeMode::Degraded, 1).await;
        events.record_stop(StopReason::Terminated, 2).await;
        events.record_start(PrivilegeMode::Degraded, 3).await;
        events.record_stop(StopReason::Terminated, 4).await;
        events.record_start(PrivilegeMode::Privileged, 5).await;
        let statuses: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|draft| status(&draft).to_owned())
            .collect();
        assert_eq!(
            statuses,
            [
                "started",
                "stopping",
                "started",
                "stopping",
                "started",
                "privilege_changed"
            ]
        );
    }
}
