//! [`StoreMaintenance`]: `uplink-store` rollup and retention jobs on
//! [`MaintenanceSettings`] intervals, stopped by the runtime shutdown token.

use std::sync::Arc;

use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use uplink_store::retention::{EventsRetention, RetentionJob};
use uplink_store::rollup::RollupJob;
use uplink_store::Store;

use super::config::MaintenanceSettings;

pub struct StoreMaintenance {
    store: Arc<Store>,
    settings: MaintenanceSettings,
}

impl StoreMaintenance {
    pub fn new(store: Arc<Store>, settings: MaintenanceSettings) -> Self {
        Self { store, settings }
    }

    pub fn spawn(self, tasks: &mut JoinSet<()>, shutdown: CancellationToken) {
        let rollup =
            RollupJob::new().spawn(self.store.writer().clone(), self.settings.rollup_interval());
        let rollup_shutdown = shutdown.clone();
        tasks.spawn(async move {
            rollup_shutdown.cancelled().await;
            rollup.abort();
            let _ = rollup.await;
        });

        let store = self.store;
        let interval = self.settings.retention_interval();
        tasks.spawn(async move {
            let job = RetentionJob::new(store.config());
            let events = EventsRetention::default();
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => match job
                        .run_once(store.writer(), &store.config().db_path, uplink_core::time::now())
                        .await
                    {
                        Ok(stats) => tracing::debug!(?stats, "store retention pass complete"),
                        Err(err) => tracing::warn!(%err, "store retention pass failed"),
                    },
                }
                match events
                    .run_once(&store.events(), uplink_core::time::now())
                    .await
                {
                    Ok(stats) => tracing::debug!(?stats, "event retention pass complete"),
                    Err(err) => tracing::warn!(%err, "event retention pass failed"),
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::runtime::test_support::TempStore;

    #[tokio::test]
    async fn jobs_stop_on_shutdown() {
        let temp = TempStore::open().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        StoreMaintenance::new(temp.store.clone(), MaintenanceSettings::default())
            .spawn(&mut tasks, shutdown.clone());
        assert_eq!(tasks.len(), 2);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(tasks.try_join_next().is_none(), "jobs run until shutdown");

        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(joined) = tasks.join_next().await {
                joined.expect("job exits without panicking");
            }
        })
        .await
        .expect("jobs stop promptly");
    }
}
