//! [`StoreRecovery`]: tells the user that the service started with a new
//! database because the old one was damaged, once as an event and for
//! [`HEALTH_PERIOD`] in the service status.

use std::sync::Arc;

use async_trait::async_trait;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};
use uplink_core::time::Timestamp;
use uplink_proto::events::{field, EventKind};
use uplink_store::recovery::DamagedCopy;
use uplink_store::Store;

use super::maintenance::HEALTH_COMPONENT;
use crate::events::{EventDraft, EventSink};

/// Component name in the service status.
const COLLECTOR_NAME: &str = "store.recovery";

/// Reason code of the event.
const REASON_DAMAGED: &str = "database_damaged";

/// How long after the damage the service status mentions it.
const HEALTH_PERIOD: time::Duration = time::Duration::hours(24);

/// The latest damaged database kept beside the current one. Found by looking
/// at the folder, so a start that failed halfway is still reported.
#[derive(Clone)]
pub struct StoreRecovery {
    copy: DamagedCopy,
}

impl StoreRecovery {
    /// `None` when no damaged database is kept.
    pub fn find(store: &Store) -> Option<Self> {
        match DamagedCopy::list(&store.config().db_path) {
            Ok(copies) => copies.into_iter().next_back().map(|copy| Self { copy }),
            Err(err) => {
                tracing::warn!(%err, "damaged databases not looked up");
                None
            }
        }
    }

    fn reported_key() -> String {
        settings_key(uplink_proto::agent::PILLAR, "store_recovery_reported")
    }

    /// Records the event unless this database already did.
    pub async fn report(&self, settings: &Arc<dyn SettingsStore>, events: &EventSink, now_ms: i64) {
        let name = self.copy.file_name();
        let key = Self::reported_key();
        let reported: String = settings.load_or_default(&key).await.unwrap_or_default();
        // Names sort by time: an older copy left after the newest was moved away
        // is no news.
        if reported >= name || !events.emit(self.draft(now_ms)) {
            return;
        }
        if let Err(err) = settings.save_typed(&key, &name).await {
            tracing::warn!(%err, "database recovery report not remembered");
        }
    }

    fn draft(&self, now_ms: i64) -> EventDraft {
        EventDraft::new(
            EventKind::AgentServiceChanged,
            now_ms,
            "Arcane Uplink started with a new database",
            self.summary(),
        )
        .with_dedup_key(format!("store-recovery:{}", self.copy.file_name()))
        .with_field(field::SERVICE_STATUS, "degraded")
        .with_field(field::COMPONENT, HEALTH_COMPONENT)
        .with_field(field::REASON, REASON_DAMAGED)
    }

    fn summary(&self) -> String {
        format!(
            "The database was damaged, so settings and history started over. The old one is kept in the service data folder as {}",
            self.copy.file_name()
        )
    }

    /// Entry for the service status collector list, `None` once the damage is
    /// older than [`HEALTH_PERIOD`].
    pub fn health_collector(
        &self,
        privilege_mode: PrivilegeMode,
        now: Timestamp,
    ) -> Option<Arc<dyn Collector>> {
        (self.health_at(now) != CollectorHealth::Healthy).then(|| {
            Arc::new(RecoveryHealth {
                recovery: self.clone(),
                privilege_mode,
            }) as Arc<dyn Collector>
        })
    }

    fn health_at(&self, now: Timestamp) -> CollectorHealth {
        if now - self.copy.set_aside_at < HEALTH_PERIOD {
            CollectorHealth::Degraded {
                reason: self.summary(),
            }
        } else {
            CollectorHealth::Healthy
        }
    }
}

struct RecoveryHealth {
    recovery: StoreRecovery,
    privilege_mode: PrivilegeMode,
}

#[async_trait]
impl Collector for RecoveryHealth {
    fn name(&self) -> &str {
        COLLECTOR_NAME
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.privilege_mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        self.recovery.health_at(uplink_core::time::now())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uplink_collectors::service::MemorySettingsStore;
    use uplink_store::compact::Compactor;
    use uplink_store::StoreConfig;

    use super::*;

    async fn open(dir: &tempfile::TempDir) -> Store {
        let config = StoreConfig::at_path(dir.path().join("store.db"));
        let compactor = Compactor::startup(Arc::new(|_| None));
        let (store, _) = Store::open_or_recover(config, &compactor)
            .await
            .expect("open");
        store
    }

    #[tokio::test]
    async fn a_replaced_database_is_reported_once_and_shows_in_health_for_a_day() {
        let dir = tempfile::tempdir().unwrap();
        assert!(StoreRecovery::find(&open(&dir).await).is_none());

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("store.db"), vec![0; 4096]).unwrap();
        let store = open(&dir).await;
        let recovery = StoreRecovery::find(&store).expect("a damaged copy is kept");
        let name = recovery.copy.file_name();
        assert!(dir.path().join(&name).exists());

        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let (events, mut drafts) = EventSink::channel(4);
        recovery.report(&settings, &events, 1).await;
        recovery.report(&settings, &events, 2).await;
        let draft = drafts.try_recv().expect("an event");
        assert!(draft.summary.contains(&name), "{}", draft.summary);
        assert!(drafts.try_recv().is_err(), "reported once");

        let mode = PrivilegeMode::Degraded;
        let now = uplink_core::time::now();
        let collector = recovery.health_collector(mode, now).expect("degraded");
        assert!(matches!(
            collector.health(),
            CollectorHealth::Degraded { reason } if reason.contains(&name)
        ));
        let later = now + HEALTH_PERIOD + Duration::from_secs(1);
        assert!(recovery.health_collector(mode, later).is_none());
    }
}
