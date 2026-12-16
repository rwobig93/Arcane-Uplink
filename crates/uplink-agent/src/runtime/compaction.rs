//! [`StoreCompaction`]: the database compaction a user starts from Settings,
//! and the outcome of the automatic one when the service starts.
//!
//! A compaction holds every store write until it ends, so it is reported to
//! [`MaintenanceHealth`] as maintenance: passes that waited on it are not
//! counted as slow.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use uplink_proto::agent::{
    CompactionOutcome, CompactionPhase, CompactionProgress, CompactionRun, CompactionTrigger,
    CompactionView,
};
use uplink_proto::error::RemoteError;
use uplink_store::compact::{CompactOutcome, CompactPhase, Compactor, FreeSpace};
use uplink_store::{Store, StoreError};

use super::maintenance::MaintenanceHealth;
use super::persistence::installs_repair::VolumeSpace;
use crate::agent_pillar::CompactionControl;

/// Free space on the volume holding a folder, as the system reports it.
pub fn system_free_space() -> FreeSpace {
    Arc::new(|folder: &Path| VolumeSpace::available(folder))
}

/// The state a [`CompactionControl`] reports: the compaction running and the
/// latest one that ended.
#[derive(Debug, Default)]
struct State {
    running: Option<CompactionProgress>,
    last: Option<CompactionRun>,
}

pub struct StoreCompaction {
    store: Arc<Store>,
    compactor: Compactor,
    health: Arc<MaintenanceHealth>,
    state: Arc<Mutex<State>>,
}

impl StoreCompaction {
    /// `startup` is the automatic compaction's run, from [`Self::startup_run`].
    pub fn new(
        store: Arc<Store>,
        compactor: Compactor,
        health: Arc<MaintenanceHealth>,
        startup: Option<CompactionRun>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            compactor,
            health,
            state: Arc::new(Mutex::new(State {
                running: None,
                last: startup,
            })),
        })
    }

    /// Logs the automatic compaction at service start and turns it into the
    /// run the view reports. A store that needed none reports nothing.
    pub fn startup_run(result: Result<CompactOutcome, StoreError>) -> Option<CompactionRun> {
        let run = Self::run_of(CompactionTrigger::Startup, result)?;
        match &run.outcome {
            CompactionOutcome::Compacted {
                bytes_before,
                bytes_after,
                took_ms,
            } => tracing::info!(
                bytes_before,
                bytes_after,
                took_ms,
                "store compacted at start; history cleanup now returns free space to the disk"
            ),
            CompactionOutcome::TooLarge {
                file_bytes,
                limit_bytes,
            } => tracing::info!(
                file_bytes,
                limit_bytes,
                "store not compacted at start: over the automatic limit"
            ),
            CompactionOutcome::LowDisk {
                needed_bytes,
                available_bytes,
            } => tracing::info!(
                needed_bytes,
                ?available_bytes,
                "store not compacted at start: not enough free disk space"
            ),
            CompactionOutcome::Failed { message } => {
                tracing::warn!(error = %message, "store compaction at start failed")
            }
        }
        Some(run)
    }

    fn run_of(
        trigger: CompactionTrigger,
        result: Result<CompactOutcome, StoreError>,
    ) -> Option<CompactionRun> {
        let outcome = match result {
            Ok(CompactOutcome::NotNeeded) => return None,
            Ok(CompactOutcome::Compacted(report)) => CompactionOutcome::Compacted {
                bytes_before: report.bytes_before,
                bytes_after: report.bytes_after,
                took_ms: u64::try_from(report.took.as_millis()).unwrap_or(u64::MAX),
            },
            Ok(CompactOutcome::TooLarge {
                file_bytes,
                limit_bytes,
            }) => CompactionOutcome::TooLarge {
                file_bytes,
                limit_bytes,
            },
            Ok(CompactOutcome::LowDisk {
                needed_bytes,
                available_bytes,
            }) => CompactionOutcome::LowDisk {
                needed_bytes,
                available_bytes,
            },
            Err(err) => CompactionOutcome::Failed {
                message: err.to_string(),
            },
        };
        Some(CompactionRun {
            trigger,
            finished_at_ms: uplink_core::time::now_unix_ms(),
            outcome,
        })
    }

    pub fn view(&self) -> CompactionView {
        let (running, last) = {
            let state = self.state.lock();
            (state.running, state.last.clone())
        };
        let reclaims_free_space = self.store.reclaims_free_pages().unwrap_or_else(|err| {
            tracing::debug!(%err, "could not read the store's auto-vacuum mode");
            false
        });
        CompactionView {
            file_bytes: std::fs::metadata(&self.store.config().db_path)
                .ok()
                .map(|meta| meta.len()),
            reclaims_free_space,
            running,
            last,
        }
    }

    /// Starts a compaction in the background unless one is running.
    pub fn start(&self) -> CompactionView {
        {
            let mut state = self.state.lock();
            if state.running.is_none() {
                state.running = Some(CompactionProgress {
                    phase: CompactionPhase::Waiting,
                    started_at_ms: uplink_core::time::now_unix_ms(),
                });
                self.health.compaction_started(uplink_core::time::now());
                tokio::spawn(Self::run(
                    Arc::clone(&self.store),
                    self.compactor.clone(),
                    Arc::clone(&self.health),
                    Arc::clone(&self.state),
                ));
            }
        }
        self.view()
    }

    async fn run(
        store: Arc<Store>,
        compactor: Compactor,
        health: Arc<MaintenanceHealth>,
        state: Arc<Mutex<State>>,
    ) {
        let phases = Arc::clone(&state);
        let progress = move |phase: CompactPhase| {
            if let Some(running) = phases.lock().running.as_mut() {
                running.phase = Self::phase(phase);
            }
        };
        let result = store.compact(&compactor, progress).await;
        if let Ok(CompactOutcome::Compacted(report)) = &result {
            tracing::info!(
                bytes_before = report.bytes_before,
                bytes_after = report.bytes_after,
                took_ms = u64::try_from(report.took.as_millis()).unwrap_or(u64::MAX),
                "store compacted on request"
            );
        }
        if let Err(err) = &result {
            tracing::warn!(%err, "store compaction on request failed");
        }
        let run = Self::run_of(CompactionTrigger::Request, result);
        let mut state = state.lock();
        state.running = None;
        if run.is_some() {
            state.last = run;
        }
        health.compaction_ended(uplink_core::time::now());
    }

    fn phase(phase: CompactPhase) -> CompactionPhase {
        match phase {
            CompactPhase::Waiting => CompactionPhase::Waiting,
            CompactPhase::Checking => CompactionPhase::Checking,
            CompactPhase::Compacting => CompactionPhase::Compacting,
            CompactPhase::Finishing => CompactionPhase::Finishing,
        }
    }
}

#[async_trait]
impl CompactionControl for StoreCompaction {
    async fn view(&self) -> Result<CompactionView, RemoteError> {
        Ok(StoreCompaction::view(self))
    }

    async fn start(&self) -> Result<CompactionView, RemoteError> {
        Ok(StoreCompaction::start(self))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uplink_core::collector::CollectorHealth;

    use super::*;
    use crate::runtime::test_support::TempStore;

    fn plenty() -> FreeSpace {
        Arc::new(|_: &Path| Some(u64::MAX))
    }

    async fn finished(compaction: &StoreCompaction) -> CompactionView {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let view = compaction.view();
                if view.running.is_none() {
                    return view;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the compaction ends")
    }

    #[tokio::test]
    async fn a_requested_compaction_runs_once_and_reports_its_outcome() {
        let temp = TempStore::open().await;
        let health = MaintenanceHealth::new();
        let compaction = StoreCompaction::new(
            temp.store.clone(),
            Compactor::on_demand(plenty()),
            Arc::clone(&health),
            None,
        );
        assert_eq!(compaction.view().running, None);

        let first = compaction.start();
        let second = compaction.start();
        let running = first.running.expect("running at once");
        assert_eq!(running.phase, CompactionPhase::Waiting);
        assert_eq!(
            second.running.map(|r| r.started_at_ms),
            Some(running.started_at_ms),
            "a second request joins the running one"
        );

        let view = finished(&compaction).await;
        let last = view.last.expect("an outcome");
        assert_eq!(last.trigger, CompactionTrigger::Request);
        assert!(
            matches!(last.outcome, CompactionOutcome::Compacted { bytes_after, .. } if bytes_after > 0),
            "{last:?}"
        );
        assert!(view.reclaims_free_space);
        assert!(view.file_bytes.is_some_and(|bytes| bytes > 0));
        assert_eq!(health.health(), CollectorHealth::Healthy);
    }

    #[tokio::test]
    async fn low_disk_on_request_is_reported_and_keeps_the_startup_run_until_then() {
        let temp = TempStore::open().await;
        let startup = StoreCompaction::startup_run(Ok(CompactOutcome::TooLarge {
            file_bytes: 300,
            limit_bytes: 200,
        }))
        .expect("a skipped startup compaction is reported");
        let compaction = StoreCompaction::new(
            temp.store.clone(),
            Compactor::on_demand(Arc::new(|_: &Path| Some(0))),
            MaintenanceHealth::new(),
            Some(startup.clone()),
        );
        assert_eq!(compaction.view().last, Some(startup));

        compaction.start();
        let last = finished(&compaction).await.last.expect("an outcome");
        assert_eq!(last.trigger, CompactionTrigger::Request);
        assert!(
            matches!(
                last.outcome,
                CompactionOutcome::LowDisk {
                    available_bytes: Some(0),
                    ..
                }
            ),
            "{last:?}"
        );
    }

    #[test]
    fn a_store_that_needed_no_startup_compaction_reports_none() {
        assert_eq!(
            StoreCompaction::startup_run(Ok(CompactOutcome::NotNeeded)),
            None
        );
        let failed = StoreCompaction::startup_run(Err(StoreError::WriterClosed))
            .expect("a failure is reported");
        assert!(matches!(failed.outcome, CompactionOutcome::Failed { .. }));
    }
}
