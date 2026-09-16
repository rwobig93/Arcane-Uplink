//! Test doubles shared by `crate::alerts`'s submodules. Compiled only for
//! `cargo test`, so it is not part of the public/production surface.

use async_trait::async_trait;
use parking_lot::Mutex;
use uplink_proto::alerts::{AlertContext, Severity};
use uplink_proto::query::UnixMs;

use crate::alerts::persistence::{
    ActionsAudit, AlertsPersistence, AuditedAction, PersistenceError,
};

#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // Exercised selectively across `crate::alerts`'s test modules.
pub(crate) struct RecordedAlert {
    pub rule_id: String,
    pub severity: Severity,
    pub context: AlertContext,
    pub fired_unix_ms: UnixMs,
    pub resolved_unix_ms: Option<UnixMs>,
    pub notifications_suppressed: bool,
}

/// In-memory double for [`AlertsPersistence`] + [`ActionsAudit`], so
/// `engine`/`lifecycle`/`notify` unit tests don't need a real SQLite store
/// (that's covered by `crate::alerts::persistence`'s own tests against
/// `StoreAlertsPersistence`).
#[derive(Default)]
pub(crate) struct InMemoryPersistence {
    alerts: Mutex<Vec<RecordedAlert>>,
    audited: Mutex<Vec<AuditedAction>>,
    next_id: Mutex<i64>,
}

impl InMemoryPersistence {
    pub(crate) fn alerts(&self) -> Vec<RecordedAlert> {
        self.alerts.lock().clone()
    }

    pub(crate) fn audited_actions(&self) -> Vec<AuditedAction> {
        self.audited.lock().clone()
    }
}

#[async_trait]
impl AlertsPersistence for InMemoryPersistence {
    async fn record_fired(
        &self,
        rule_id: &str,
        severity: Severity,
        context: &AlertContext,
        fired_unix_ms: UnixMs,
        notifications_suppressed: bool,
    ) -> Result<i64, PersistenceError> {
        let mut next_id = self.next_id.lock();
        *next_id += 1;
        let id = *next_id;
        self.alerts.lock().push(RecordedAlert {
            rule_id: rule_id.to_string(),
            severity,
            context: context.clone(),
            fired_unix_ms,
            resolved_unix_ms: None,
            notifications_suppressed,
        });
        Ok(id)
    }

    async fn record_resolved(
        &self,
        alert_id: i64,
        resolved_unix_ms: UnixMs,
    ) -> Result<(), PersistenceError> {
        let mut alerts = self.alerts.lock();
        if let Some(alert) = alerts.get_mut((alert_id - 1) as usize) {
            alert.resolved_unix_ms = Some(resolved_unix_ms);
        }
        Ok(())
    }
}

#[async_trait]
impl ActionsAudit for InMemoryPersistence {
    async fn log_action(&self, entry: AuditedAction) -> Result<(), PersistenceError> {
        self.audited.lock().push(entry);
        Ok(())
    }
}
