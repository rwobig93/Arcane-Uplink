//! [`StoreMaintenance`]: `uplink-store` rollup and retention jobs on
//! [`MaintenanceSettings`] intervals, stopped by the runtime shutdown token.

use std::sync::Arc;

use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use uplink_store::rollup::RollupJob;
use uplink_store::Store;

use super::config::{MaintenanceSettings, StorageSettingsCell};

pub struct StoreMaintenance {
    store: Arc<Store>,
    settings: MaintenanceSettings,
    storage: Arc<StorageSettingsCell>,
}

impl StoreMaintenance {
    /// Retention windows are read from `storage` on every pass; a change to
    /// it triggers a pass immediately.
    pub fn new(
        store: Arc<Store>,
        settings: MaintenanceSettings,
        storage: Arc<StorageSettingsCell>,
    ) -> Self {
        Self {
            store,
            settings,
            storage,
        }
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
        let storage = self.storage;
        tasks.spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = ticker.tick() => {}
                    _ = storage.changed() => {}
                }
                let job = storage.retention_job(store.config());
                let events = storage.events_retention();
                // Runs first so the job's vacuum, checkpoint and size cap see
                // the freed pages.
                match storage
                    .reachability_retention()
                    .run_once(&store.probes(), uplink_core::time::now())
                    .await
                {
                    Ok(stats) => tracing::debug!(?stats, "reachability retention pass complete"),
                    Err(err) => tracing::warn!(%err, "reachability retention pass failed"),
                }
                match job
                    .run_once(
                        store.writer(),
                        &store.config().db_path,
                        uplink_core::time::now(),
                    )
                    .await
                {
                    Ok(stats) => tracing::debug!(?stats, "store retention pass complete"),
                    Err(err) => tracing::warn!(%err, "store retention pass failed"),
                }
                match events
                    .run_once(&store.events(), uplink_core::time::now())
                    .await
                {
                    Ok(stats) => tracing::debug!(?stats, "event retention pass complete"),
                    Err(err) => tracing::warn!(%err, "event retention pass failed"),
                }
                match storage
                    .path_history_retention()
                    .run_once(&store.probes(), uplink_core::time::now())
                    .await
                {
                    Ok(deleted) => {
                        tracing::debug!(deleted, "route change history retention pass complete")
                    }
                    Err(err) => {
                        tracing::warn!(%err, "route change history retention pass failed")
                    }
                }
                match storage
                    .network_history_retention()
                    .run_once(&store.network(), uplink_core::time::now())
                    .await
                {
                    Ok(deleted) => {
                        tracing::debug!(deleted, "network history retention pass complete")
                    }
                    Err(err) => tracing::warn!(%err, "network history retention pass failed"),
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uplink_collectors::service::{MemorySettingsStore, SettingsStore};
    use uplink_proto::agent::StorageSettings;

    use super::*;
    use crate::runtime::test_support::TempStore;

    async fn default_cell() -> Arc<StorageSettingsCell> {
        let backing: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        StorageSettingsCell::load(backing).await
    }

    #[tokio::test]
    async fn a_changed_window_is_applied_without_waiting_for_the_next_pass() {
        let temp = TempStore::open().await;
        let three_hours_ago =
            (uplink_core::time::now() - time::Duration::hours(3)).unix_timestamp() * 1000;
        temp.store
            .writer()
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO series_metadata (id, pillar, series_name, series_kind, created_at_unix_ms)
                     VALUES (1, 'test', 'old', 'gauge', 0)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO samples_raw (series_id, ts_unix_ms, value) VALUES (1, ?1, 1.0)",
                    [three_hours_ago],
                )?;
                Ok(())
            })
            .await
            .expect("seed sample");

        let cell = default_cell().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        // The scheduled interval is an hour, so only the first pass and the
        // settings change can run within this test.
        StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            cell.clone(),
        )
        .spawn(&mut tasks, shutdown.clone());

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(temp.sample_values("old"), vec![1.0], "kept under 24 h");

        cell.set(StorageSettings {
            detailed_history_hours: 1,
            ..StorageSettings::default()
        })
        .await
        .expect("valid settings");
        tokio::time::timeout(Duration::from_secs(10), async {
            while !temp.sample_values("old").is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the shorter window is applied promptly");

        shutdown.cancel();
        while tasks.join_next().await.is_some() {}
    }

    #[tokio::test]
    async fn a_shorter_path_history_window_prunes_promptly() {
        use uplink_store::query::{RowQuery, TimeRange};
        use uplink_store::repos::probes::ReachabilityEventRow;

        let temp = TempStore::open().await;
        let now = uplink_core::time::now();
        let ten_days_ago = (now - time::Duration::days(10)).unix_timestamp() * 1000;
        temp.store
            .probes()
            .record_event(ReachabilityEventRow {
                target_id: "t1".into(),
                ts_unix_ms: ten_days_ago,
                kind: "path_changed".into(),
                summary: "s".into(),
                event_json: "{}".into(),
            })
            .await
            .expect("seed event");
        let remaining = || {
            let range = TimeRange::new(
                now - time::Duration::days(30),
                now + time::Duration::days(1),
            );
            temp.store
                .probes()
                .query_events(None, RowQuery::new(range, 10))
                .expect("query")
                .len()
        };

        let cell = default_cell().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            cell.clone(),
        )
        .spawn(&mut tasks, shutdown.clone());

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(remaining(), 1, "kept under 90 days");

        cell.set(StorageSettings {
            path_history_days: 7,
            ..StorageSettings::default()
        })
        .await
        .expect("valid settings");
        tokio::time::timeout(Duration::from_secs(10), async {
            while remaining() != 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the shorter window is applied promptly");

        shutdown.cancel();
        while tasks.join_next().await.is_some() {}
    }

    #[tokio::test]
    async fn a_shorter_network_history_window_prunes_promptly() {
        use uplink_store::query::{RowQuery, TimeRange};
        use uplink_store::repos::network::{FlowKey, FlowRow};

        let temp = TempStore::open().await;
        let now = uplink_core::time::now();
        let ten_days_ago = (now - time::Duration::days(10)).unix_timestamp() * 1000;
        let identity = uplink_core::identity::AppIdentity::new("/usr/bin/zed", None, None, now);
        temp.store
            .app_identities()
            .upsert(&identity)
            .await
            .expect("identity");
        temp.store
            .network()
            .accumulate(vec![FlowRow {
                key: FlowKey {
                    app_identity_id: identity.id.clone(),
                    bucket_start_unix_ms: ten_days_ago,
                    proto: "tcp".into(),
                    remote_ip: Some("93.184.216.34".parse().unwrap()),
                    remote_port: Some(443),
                },
                remote_host: None,
                remote_host_source: None,
                bytes_sent: Some(1),
                bytes_recv: Some(1),
                connection_count: 1,
                enrichment: None,
            }])
            .await
            .expect("seed flow");
        let remaining = || {
            let range = TimeRange::new(
                now - time::Duration::days(30),
                now + time::Duration::days(1),
            );
            temp.store
                .network()
                .query_flows(RowQuery::new(range, 10), None)
                .expect("query")
                .len()
        };

        let cell = default_cell().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            cell.clone(),
        )
        .spawn(&mut tasks, shutdown.clone());

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(remaining(), 1, "kept under 14 days");

        cell.set(StorageSettings {
            network_history_days: 7,
            ..StorageSettings::default()
        })
        .await
        .expect("valid settings");
        tokio::time::timeout(Duration::from_secs(10), async {
            while remaining() != 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the shorter window is applied promptly");

        shutdown.cancel();
        while tasks.join_next().await.is_some() {}
    }

    #[tokio::test]
    async fn a_shorter_probe_detail_window_prunes_promptly() {
        use uplink_store::query::{RowQuery, TimeRange};
        use uplink_store::repos::probes::{PingSummaryRow, ProbeRunRow};

        let temp = TempStore::open().await;
        let now = uplink_core::time::now();
        let ten_days_ago = (now - time::Duration::days(10)).unix_timestamp() * 1000;
        temp.store
            .probes()
            .record_run(ProbeRunRow {
                target_id: "t1".into(),
                started_unix_ms: ten_days_ago,
                finished_unix_ms: ten_days_ago,
                resolved_address: None,
                protocol: "icmp".into(),
                port: None,
                mode: "privileged".into(),
                ping: PingSummaryRow::default(),
                hops: Vec::new(),
                destination_reached: true,
                failure: None,
            })
            .await
            .expect("seed run");
        let remaining = || {
            let range = TimeRange::new(
                now - time::Duration::days(30),
                now + time::Duration::days(1),
            );
            temp.store
                .probes()
                .query_runs("t1", RowQuery::new(range, 10))
                .expect("query")
                .len()
        };

        let cell = default_cell().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            cell.clone(),
        )
        .spawn(&mut tasks, shutdown.clone());

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(remaining(), 1, "kept under 30 days");

        cell.set(StorageSettings {
            probe_detail_days: 7,
            ..StorageSettings::default()
        })
        .await
        .expect("valid settings");
        tokio::time::timeout(Duration::from_secs(10), async {
            while remaining() != 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the shorter window is applied promptly");

        shutdown.cancel();
        while tasks.join_next().await.is_some() {}
    }

    #[tokio::test]
    async fn jobs_stop_on_shutdown() {
        let temp = TempStore::open().await;
        let mut tasks = JoinSet::new();
        let shutdown = CancellationToken::new();
        StoreMaintenance::new(
            temp.store.clone(),
            MaintenanceSettings::default(),
            default_cell().await,
        )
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
