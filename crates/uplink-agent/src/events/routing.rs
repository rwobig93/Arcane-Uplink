//! What a recorded event's criticality does beyond its stored row.
//!
//! - `Log` and `Event`: nothing (`Event` only counts as unread).
//! - `Notify`: nothing agent-side; the UI toasts it from `Topic::Stream`.
//! - `Alert`: a built-in alert through [`BuiltinAlerts`], rule id
//!   `builtin:events:<kind>`, severity Warning, notified on the desktop. It
//!   is not cross-deduplicated with user rules that match the same signal.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use uplink_proto::alerts::Severity;
use uplink_proto::events::{Criticality, EventRecord};

use crate::alerts::service::AlertsHub;
use crate::alerts::{BuiltinAlert, BUILTIN_RULE_PREFIX};

/// Where `Alert`-criticality events are raised.
#[async_trait]
pub trait BuiltinAlerts: Send + Sync {
    async fn raise_builtin(&self, alert: BuiltinAlert);
}

#[async_trait]
impl BuiltinAlerts for AlertsHub {
    async fn raise_builtin(&self, alert: BuiltinAlert) {
        AlertsHub::raise_builtin(self, alert).await;
    }
}

/// Applies the criticality semantics above to recorded events.
pub struct EventRouter {
    alerts: Arc<dyn BuiltinAlerts>,
}

impl EventRouter {
    pub fn new(alerts: Arc<dyn BuiltinAlerts>) -> Self {
        Self { alerts }
    }

    pub async fn route(&self, record: &EventRecord) {
        match record.criticality {
            Criticality::Log | Criticality::Event | Criticality::Notify => {}
            Criticality::Alert => self.alerts.raise_builtin(Self::builtin_alert(record)).await,
        }
    }

    /// `builtin:events:<kind id>`.
    pub fn rule_id(record: &EventRecord) -> String {
        format!("{BUILTIN_RULE_PREFIX}events:{}", record.kind.id())
    }

    fn builtin_alert(record: &EventRecord) -> BuiltinAlert {
        let rule_id = Self::rule_id(record);
        let mut details = BTreeMap::from([
            ("event_id".to_string(), record.id.to_string()),
            ("event_kind".to_string(), record.kind.id().into_owned()),
        ]);
        if let Some(text) = &record.details {
            details.insert("details".into(), text.clone());
        }
        // Each recorded event is its own occurrence; the hub already dropped
        // repeats inside its dedup window.
        let dedup_key = format!("{rule_id}:{}", record.id);
        BuiltinAlert {
            rule_id,
            name: record.title.clone(),
            severity: Severity::Warning,
            summary: record.summary.clone(),
            details,
            dedup_key,
            ts_unix_ms: record.ts_unix_ms,
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use parking_lot::Mutex;

    use super::*;

    /// Records every built-in alert instead of raising it.
    #[derive(Default)]
    pub(crate) struct RecordingAlerts {
        raised: Mutex<Vec<BuiltinAlert>>,
    }

    impl RecordingAlerts {
        pub(crate) fn raised(&self) -> Vec<BuiltinAlert> {
            self.raised.lock().clone()
        }
    }

    #[async_trait]
    impl BuiltinAlerts for RecordingAlerts {
        async fn raise_builtin(&self, alert: BuiltinAlert) {
            self.raised.lock().push(alert);
        }
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::events::EventKind;

    use super::test_support::RecordingAlerts;
    use super::*;

    fn record(criticality: Criticality) -> EventRecord {
        EventRecord {
            id: 7,
            ts_unix_ms: 5,
            kind: EventKind::InstallFailed,
            criticality,
            title: "Install failed".into(),
            summary: "Test App 1.0 (1603)".into(),
            details: Some("msiexec".into()),
            source_ref: None,
            dedup_key: None,
            read: false,
            fields: Vec::new(),
            path: None,
        }
    }

    #[tokio::test]
    async fn only_alert_criticality_raises_a_builtin_alert() {
        let alerts = Arc::new(RecordingAlerts::default());
        let router = EventRouter::new(alerts.clone());
        router.route(&record(Criticality::Log)).await;
        router.route(&record(Criticality::Event)).await;
        router.route(&record(Criticality::Notify)).await;
        assert!(alerts.raised().is_empty());

        router.route(&record(Criticality::Alert)).await;
        let raised = alerts.raised();
        assert_eq!(raised.len(), 1);
        assert_eq!(raised[0].rule_id, "builtin:events:install_failed");
        assert!(crate::alerts::is_builtin_rule(&raised[0].rule_id));
        assert_eq!(raised[0].severity, Severity::Warning);
        assert_eq!(raised[0].name, "Install failed");
        assert_eq!(raised[0].dedup_key, "builtin:events:install_failed:7");
        assert_eq!(raised[0].details["details"], "msiexec");
    }
}
