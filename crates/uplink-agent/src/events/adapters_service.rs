//! Agent lifecycle events: started (and whether the last run ended without a
//! clean stop), stopping, restarting, paused, resumed and a changed privilege
//! mode, app-reported connection outages the agent accepted, and degraded
//! and recovered components found by [`super::service_health`]. A running
//! marker and the last privilege mode live in the settings
//! store so the next start can tell what the previous run did.

use std::sync::Arc;

use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_core::collector::PrivilegeMode;
use uplink_proto::agent::ConnectionLossReason;
use uplink_proto::events::{field, EventKind, PILLAR};

use super::service_health::{HealthTransition, Severity};
use super::{EventDraft, EventSink};
use crate::agent_pillar::ServiceLifecycle;
use crate::connection_loss::ConnectionOutage;
use crate::shutdown::StopReason;

const RUNNING_SINCE: &str = "service_running_since";
const STATUS_CONNECTION_LOST: &str = "connection_lost";
const STATUS_DEGRADED: &str = "degraded";
const STATUS_RECOVERED: &str = "recovered";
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

    /// Reports an outage an app saw and the gate accepted. Stamped at the
    /// restore, when the outage became known; title and summary are fixed
    /// templates over bounded values. The key groups reports of one outage by
    /// the minute it began.
    pub fn record_connection_loss(&self, outage: ConnectionOutage) {
        let duration_ms = outage.duration_ms();
        let draft = EventDraft::new(
            EventKind::AgentServiceChanged,
            outage.restored_at_ms,
            "Arcane Uplink connection lost",
            format!(
                "The app could not reach the Arcane Uplink service for {} ({})",
                duration_text(duration_ms),
                reason_text(outage.reason)
            ),
        )
        .with_dedup_key(format!(
            "agent-conn:{}",
            outage.lost_at_ms.div_euclid(60_000)
        ))
        .with_field(field::SERVICE_STATUS, STATUS_CONNECTION_LOST)
        .with_field(field::REASON, reason_id(outage.reason))
        .with_field(field::SINCE_MS, outage.lost_at_ms.to_string())
        .with_field(field::DURATION_MS, duration_ms.to_string());
        self.sink.emit(draft);
    }

    /// Reports a lasting change in a component's health. Title and summary
    /// are fixed templates over the component name and bounded codes; the
    /// component's own reason text is never copied. The key groups reports
    /// of one condition by the minute it began.
    pub fn record_health(&self, change: &HealthTransition, now: i64) {
        self.sink.emit(Self::health_draft(change, now));
    }

    fn health_draft(change: &HealthTransition, now: i64) -> EventDraft {
        match change {
            HealthTransition::Degraded {
                component,
                severity,
                since_ms,
                escalated,
            } => {
                let title = match severity {
                    Severity::Degraded => "Arcane Uplink component degraded",
                    Severity::Unavailable => "Arcane Uplink component unavailable",
                };
                let summary = if *escalated {
                    format!("{component} went from degraded to unavailable")
                } else {
                    format!("{component} is {}", severity.id())
                };
                EventDraft::new(EventKind::AgentServiceChanged, now, title, summary)
                    .with_dedup_key(health_key(component, severity.id(), *since_ms))
                    .with_field(field::SERVICE_STATUS, STATUS_DEGRADED)
                    .with_field(field::COMPONENT, component.as_str())
                    .with_field(field::REASON, severity.id())
                    .with_field(field::SINCE_MS, since_ms.to_string())
            }
            HealthTransition::Recovered {
                component,
                severity,
                since_ms,
                duration_ms,
                times,
            } => {
                let summary = if *times > 1 {
                    format!(
                        "{component} recovered after being {} {times} times in {}",
                        severity.id(),
                        duration_text(*duration_ms)
                    )
                } else {
                    format!(
                        "{component} recovered after being {} for {}",
                        severity.id(),
                        duration_text(*duration_ms)
                    )
                };
                EventDraft::new(
                    EventKind::AgentServiceChanged,
                    now,
                    "Arcane Uplink component recovered",
                    summary,
                )
                .with_dedup_key(health_key(component, STATUS_RECOVERED, *since_ms))
                .with_field(field::SERVICE_STATUS, STATUS_RECOVERED)
                .with_field(field::COMPONENT, component.as_str())
                .with_field(field::REASON, severity.id())
                .with_field(field::SINCE_MS, since_ms.to_string())
                .with_field(field::DURATION_MS, duration_ms.to_string())
            }
        }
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

    fn connection_lost(&self, outage: ConnectionOutage) {
        self.record_connection_loss(outage);
    }
}

/// `svc-health:<component>:<tag>:<since minute>`; the tag is the severity
/// for a degraded event, so an escalation is not taken for a repeat.
fn health_key(component: &str, tag: &str, since_ms: i64) -> String {
    format!(
        "svc-health:{component}:{tag}:{}",
        since_ms.div_euclid(60_000)
    )
}

fn mode_id(mode: PrivilegeMode) -> &'static str {
    match mode {
        PrivilegeMode::Privileged => "privileged",
        PrivilegeMode::Degraded => "degraded",
    }
}

fn reason_id(reason: ConnectionLossReason) -> &'static str {
    match reason {
        ConnectionLossReason::Closed => "closed",
        ConnectionLossReason::HandshakeFailed => "handshake_failed",
        ConnectionLossReason::Timeout => "timeout",
        ConnectionLossReason::AccessDenied => "access_denied",
        ConnectionLossReason::Other => "other",
    }
}

fn reason_text(reason: ConnectionLossReason) -> &'static str {
    match reason {
        ConnectionLossReason::Closed => "connection closed",
        ConnectionLossReason::HandshakeFailed => "handshake failed",
        ConnectionLossReason::Timeout => "timed out",
        ConnectionLossReason::AccessDenied => "access denied",
        ConnectionLossReason::Other => "other error",
    }
}

/// Whole units, at most two: `45 s`, `12 min`, `3 h 5 min`, `2 d 4 h`.
fn duration_text(duration_ms: i64) -> String {
    let secs = duration_ms.max(0) / 1000;
    let (days, hours, mins) = (secs / 86_400, secs / 3_600 % 24, secs / 60 % 60);
    match (days, hours, mins) {
        (0, 0, 0) => format!("{secs} s"),
        (0, 0, _) => format!("{mins} min"),
        (0, _, 0) => format!("{hours} h"),
        (0, _, _) => format!("{hours} h {mins} min"),
        (_, 0, _) => format!("{days} d"),
        _ => format!("{days} d {hours} h"),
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

    #[test]
    fn a_connection_loss_carries_only_bounded_fields() {
        let (events, mut rx) = watcher();
        let lost = 1_800_000_000_000;
        events.record_connection_loss(ConnectionOutage {
            lost_at_ms: lost,
            restored_at_ms: lost + 3 * 3_600_000 + 5 * 60_000,
            reason: ConnectionLossReason::HandshakeFailed,
        });
        let draft = rx.try_recv().expect("connection lost");
        assert_eq!(status(&draft), "connection_lost");
        assert!(field::SERVICE_STATUSES.contains(&"connection_lost"));
        assert_eq!(draft.ts_unix_ms, lost + 3 * 3_600_000 + 5 * 60_000);
        assert_eq!(value(&draft, field::REASON), Some("handshake_failed"));
        assert_eq!(value(&draft, field::SINCE_MS), Some("1800000000000"));
        assert_eq!(value(&draft, field::DURATION_MS), Some("11100000"));
        assert_eq!(draft.fields.len(), 4);
        assert_eq!(
            draft.dedup_key.as_deref(),
            Some(format!("agent-conn:{}", lost / 60_000).as_str())
        );
        assert_eq!(draft.title, "Arcane Uplink connection lost");
        assert_eq!(
            draft.summary,
            "The app could not reach the Arcane Uplink service for 3 h 5 min (handshake failed)"
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn health_changes_carry_only_bounded_fields() {
        let (events, mut rx) = watcher();
        let since = 1_800_000_000_000;
        let component = "resources.cpu.windows";
        events.record_health(
            &HealthTransition::Degraded {
                component: component.into(),
                severity: Severity::Degraded,
                since_ms: since,
                escalated: false,
            },
            since + 30_000,
        );
        events.record_health(
            &HealthTransition::Degraded {
                component: component.into(),
                severity: Severity::Unavailable,
                since_ms: since,
                escalated: true,
            },
            since + 60_000,
        );
        events.record_health(
            &HealthTransition::Recovered {
                component: component.into(),
                severity: Severity::Unavailable,
                since_ms: since,
                duration_ms: 25 * 60_000,
                times: 3,
            },
            since + 26 * 60_000,
        );

        let degraded = rx.try_recv().expect("degraded");
        assert_eq!(status(&degraded), "degraded");
        assert_eq!(degraded.ts_unix_ms, since + 30_000);
        assert_eq!(degraded.title, "Arcane Uplink component degraded");
        assert_eq!(degraded.summary, "resources.cpu.windows is degraded");
        assert_eq!(value(&degraded, field::COMPONENT), Some(component));
        assert_eq!(value(&degraded, field::REASON), Some("degraded"));
        assert_eq!(value(&degraded, field::SINCE_MS), Some("1800000000000"));
        assert_eq!(degraded.fields.len(), 4);
        let minute = since / 60_000;
        assert_eq!(
            degraded.dedup_key.as_deref(),
            Some(format!("svc-health:{component}:degraded:{minute}").as_str())
        );

        let escalated = rx.try_recv().expect("escalated");
        assert_eq!(status(&escalated), "degraded");
        assert_eq!(escalated.title, "Arcane Uplink component unavailable");
        assert_eq!(
            escalated.summary,
            "resources.cpu.windows went from degraded to unavailable"
        );
        assert_eq!(value(&escalated, field::REASON), Some("unavailable"));
        assert_ne!(escalated.dedup_key, degraded.dedup_key);

        let recovered = rx.try_recv().expect("recovered");
        assert_eq!(status(&recovered), "recovered");
        assert!(field::SERVICE_STATUSES.contains(&"recovered"));
        assert_eq!(recovered.title, "Arcane Uplink component recovered");
        assert_eq!(
            recovered.summary,
            "resources.cpu.windows recovered after being unavailable 3 times in 25 min"
        );
        assert_eq!(value(&recovered, field::SINCE_MS), Some("1800000000000"));
        assert_eq!(value(&recovered, field::DURATION_MS), Some("1500000"));
        assert_eq!(recovered.fields.len(), 5);
        assert_eq!(
            recovered.dedup_key.as_deref(),
            Some(format!("svc-health:{component}:recovered:{minute}").as_str())
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_single_recovery_reads_as_a_duration() {
        let (events, mut rx) = watcher();
        events.record_health(
            &HealthTransition::Recovered {
                component: "alerts.fan_in".into(),
                severity: Severity::Degraded,
                since_ms: 0,
                duration_ms: 90_000,
                times: 1,
            },
            100_000,
        );
        assert_eq!(
            rx.try_recv().expect("recovered").summary,
            "alerts.fan_in recovered after being degraded for 1 min"
        );
    }

    #[test]
    fn outage_durations_read_in_whole_units() {
        assert_eq!(duration_text(-5), "0 s");
        assert_eq!(duration_text(45_999), "45 s");
        assert_eq!(duration_text(12 * 60_000), "12 min");
        assert_eq!(duration_text(2 * 3_600_000), "2 h");
        assert_eq!(duration_text(2 * 3_600_000 + 60_000), "2 h 1 min");
        assert_eq!(duration_text(30 * 86_400_000), "30 d");
        assert_eq!(
            duration_text(86_400_000 + 4 * 3_600_000 + 59_000),
            "1 d 4 h"
        );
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
