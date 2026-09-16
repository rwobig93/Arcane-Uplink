//! The [`Collector`] trait every resource/install/network/reachability
//! collector implements, plus the [`CollectorRegistry`] the agent uses to
//! start, stop and report health for all of them uniformly.

use std::sync::Arc;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Whether a collector is running with elevated OS privileges (agent,
/// Windows service / systemd daemon with capabilities) or in the UI's
/// unprivileged degraded mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrivilegeMode {
    /// Running under the privileged agent; full data available.
    Privileged,
    /// Running unprivileged (no agent connected); collector falls back to
    /// best-effort OS APIs (sysinfo, TCP tables, ICMP echo, log readers).
    Degraded,
}

/// Health of a single collector, reported to the UI and used by the alert
/// rules engine (item 1-3) to decide whether a data gap is expected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CollectorHealth {
    Healthy,
    /// Running, but with reduced fidelity or a known limitation.
    Degraded {
        reason: String,
    },
    /// Not running / cannot produce data at all right now.
    Unavailable {
        reason: String,
    },
}

/// Error returned by [`Collector::start`] / [`Collector::stop`].
#[derive(Debug, Error)]
pub enum CollectorError {
    #[error("collector '{name}' failed to start: {reason}")]
    StartFailed { name: String, reason: String },
    #[error("collector '{name}' failed to stop: {reason}")]
    StopFailed { name: String, reason: String },
}

/// A single data-collecting component (one per pillar/OS module under
/// `uplink-collectors`). Implementations are expected to spawn their own
/// `tokio` task(s) on [`Collector::start`] and signal them to stop on
/// [`Collector::stop`] (e.g. via a `tokio::sync::watch` or `CancellationToken`
/// held internally) rather than blocking the caller.
#[async_trait::async_trait]
pub trait Collector: Send + Sync {
    /// Stable, human-readable collector name (e.g. `"resources.cpu.windows"`).
    fn name(&self) -> &str;

    /// The privilege mode this collector currently runs under.
    fn privilege_mode(&self) -> PrivilegeMode;

    /// Start collecting. Must be idempotent-safe to call once; calling twice
    /// without an intervening `stop` is a logic error the implementation may
    /// reject via [`CollectorError::StartFailed`].
    async fn start(&self) -> Result<(), CollectorError>;

    /// Stop collecting and release any resources.
    async fn stop(&self) -> Result<(), CollectorError>;

    /// Current health snapshot; safe to call at any time, including before
    /// `start` (implementations should report [`CollectorHealth::Unavailable`]
    /// in that case).
    fn health(&self) -> CollectorHealth;
}

/// Owns the set of active collectors and provides bulk start/stop/health
/// operations. The agent holds one `CollectorRegistry`; the degraded-mode UI
/// holds a smaller one populated only with unprivileged collectors.
#[derive(Default)]
pub struct CollectorRegistry {
    collectors: RwLock<Vec<Arc<dyn Collector>>>,
}

impl CollectorRegistry {
    pub fn new() -> Self {
        Self {
            collectors: RwLock::new(Vec::new()),
        }
    }

    /// Registers a collector. Does not start it - call [`Self::start_all`]
    /// (or start collectors individually) afterwards.
    pub fn register(&self, collector: Arc<dyn Collector>) {
        self.collectors.write().push(collector);
    }

    /// Number of registered collectors.
    pub fn len(&self) -> usize {
        self.collectors.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Starts every registered collector, returning the first error
    /// encountered (subsequent collectors are still attempted).
    pub async fn start_all(&self) -> Result<(), CollectorError> {
        let collectors = self.collectors.read().clone();
        let mut first_error = None;
        for collector in collectors {
            if let Err(err) = collector.start().await {
                first_error.get_or_insert(err);
            }
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Stops every registered collector, returning the first error
    /// encountered (subsequent collectors are still attempted).
    pub async fn stop_all(&self) -> Result<(), CollectorError> {
        let collectors = self.collectors.read().clone();
        let mut first_error = None;
        for collector in collectors {
            if let Err(err) = collector.stop().await {
                first_error.get_or_insert(err);
            }
        }
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Health of every registered collector, keyed by [`Collector::name`].
    pub fn health_snapshot(&self) -> Vec<(String, CollectorHealth)> {
        self.collectors
            .read()
            .iter()
            .map(|c| (c.name().to_string(), c.health()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct MockCollector {
        name: &'static str,
        running: AtomicBool,
    }

    #[async_trait::async_trait]
    impl Collector for MockCollector {
        fn name(&self) -> &str {
            self.name
        }

        fn privilege_mode(&self) -> PrivilegeMode {
            PrivilegeMode::Degraded
        }

        async fn start(&self) -> Result<(), CollectorError> {
            self.running.store(true, Ordering::SeqCst);
            Ok(())
        }

        async fn stop(&self) -> Result<(), CollectorError> {
            self.running.store(false, Ordering::SeqCst);
            Ok(())
        }

        fn health(&self) -> CollectorHealth {
            if self.running.load(Ordering::SeqCst) {
                CollectorHealth::Healthy
            } else {
                CollectorHealth::Unavailable {
                    reason: "not started".to_string(),
                }
            }
        }
    }

    #[tokio::test]
    async fn registry_starts_and_reports_health_for_all_collectors() {
        let registry = CollectorRegistry::new();
        registry.register(Arc::new(MockCollector {
            name: "mock.one",
            running: AtomicBool::new(false),
        }));
        registry.register(Arc::new(MockCollector {
            name: "mock.two",
            running: AtomicBool::new(false),
        }));

        assert_eq!(registry.len(), 2);
        registry
            .start_all()
            .await
            .expect("start_all should succeed");

        let snapshot = registry.health_snapshot();
        assert_eq!(snapshot.len(), 2);
        assert!(snapshot
            .iter()
            .all(|(_, health)| *health == CollectorHealth::Healthy));

        registry.stop_all().await.expect("stop_all should succeed");
        let snapshot = registry.health_snapshot();
        assert!(snapshot
            .iter()
            .all(|(_, health)| matches!(health, CollectorHealth::Unavailable { .. })));
    }
}
