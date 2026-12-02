//! The toast the app raises and its mapping from agent payloads.

use serde_json::Value;
use uplink_proto::alerts::{self, Severity, ToastNotification};

use crate::features::Route;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Alert,
    Event,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub title: String,
    pub body: String,
    pub kind: ToastKind,
    /// Where a click goes; `None` follows the configured click target.
    pub target: Option<Route>,
}

impl Toast {
    pub fn alert(notification: &ToastNotification) -> Self {
        let severity = match notification.severity {
            Severity::Critical => "Critical",
            Severity::Warning => "Warning",
            Severity::Info => "Info",
        };
        let state = if notification.resolved {
            "cleared"
        } else {
            "alert"
        };
        Self {
            title: format!("[{severity}] {} - {state}", notification.title),
            body: notification.body.clone(),
            kind: ToastKind::Alert,
            target: None,
        }
    }

    /// Stands in for toasts the burst limiter held back.
    pub fn summary(suppressed: u32) -> Self {
        Self {
            title: "Arcane Uplink".to_owned(),
            body: format!(
                "{suppressed} more alerts in the last few seconds. Open Arcane Uplink to see them."
            ),
            kind: ToastKind::Alert,
            target: None,
        }
    }
}

/// Extracts a toast from one serialised pillar message (`{"kind":"event","data":<alerts::Event>}`).
pub fn parse_notification(message: &Value) -> Option<ToastNotification> {
    if message.get("kind")?.as_str()? != "event" {
        return None;
    }
    match serde_json::from_value::<alerts::Event>(message.get("data")?.clone()).ok()? {
        alerts::Event::Toast(toast) => Some(toast),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn notification(severity: Severity, resolved: bool) -> ToastNotification {
        ToastNotification {
            alert_id: 4,
            title: "CPU high".into(),
            body: "92% for 5m".into(),
            severity,
            resolved,
        }
    }

    #[test]
    fn severity_prefixes_the_title() {
        let cases = [
            (Severity::Critical, false, "[Critical] CPU high - alert"),
            (Severity::Warning, false, "[Warning] CPU high - alert"),
            (Severity::Info, false, "[Info] CPU high - alert"),
            (Severity::Critical, true, "[Critical] CPU high - cleared"),
        ];
        for (severity, resolved, title) in cases {
            let toast = Toast::alert(&notification(severity, resolved));
            assert_eq!(toast.title, title);
            assert_eq!(toast.body, "92% for 5m");
            assert_eq!(toast.kind, ToastKind::Alert);
            assert_eq!(toast.target, None);
        }
    }

    #[test]
    fn toast_events_parse_from_the_wire() {
        let expected = notification(Severity::Warning, false);
        let wire = json!({
            "kind": "event",
            "source": "agent",
            "data": alerts::Event::Toast(expected.clone()),
        });
        assert_eq!(parse_notification(&wire), Some(expected));
    }

    #[test]
    fn other_messages_are_ignored() {
        assert_eq!(
            parse_notification(&json!({"kind": "degraded", "reason": "x"})),
            None
        );
        assert_eq!(
            parse_notification(&json!({"kind": "event", "data": "nonsense"})),
            None
        );
    }
}
