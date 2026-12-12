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
/// rules engine to decide whether a data gap is expected.
///
/// Additive, serde-compatible with the pre-change three-variant shape: adding a
/// new variant to an externally-tagged enum does not change how the existing
/// variants serialise, so older `Healthy`/`Degraded`/`Unavailable` payloads
/// still deserialise unchanged (see `legacy_payloads_still_deserialise`
/// below). A peer built before `Starting` or `Unsupported` existed cannot
/// decode them; app and agent ship together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CollectorHealth {
    Healthy,
    /// Running (`start()` has returned and the sampling loop exists), but no
    /// tick has completed yet. Distinct from `Degraded` so nothing has to
    /// recognise this transient state by matching a reason string; distinct
    /// from `Unavailable` because the collector *is* running and will
    /// produce data.
    Starting,
    /// Running, but with reduced fidelity because something is wrong. A
    /// shortfall that is permanent by design is `Unsupported` instead.
    Degraded {
        reason: String,
    },
    /// Not running / cannot produce data at all right now.
    Unavailable {
        reason: String,
    },
    /// Running as far as this host allows: part or all of what the collector
    /// covers is not supported here by design (operating system edition,
    /// kernel, agent build, or a host without a system certificate store).
    /// It lasts until the host changes, so it is not a fault: it never counts
    /// as a problem and the service health monitor ignores it. `reason` says
    /// what is missing and why. Faults that happen to last stay `Degraded` or
    /// `Unavailable`.
    Unsupported {
        reason: String,
    },
}

impl CollectorHealth {
    /// [`CollectorHealth::Unsupported`] with `reason`.
    pub fn unsupported(reason: impl Into<String>) -> Self {
        Self::Unsupported {
            reason: reason.into(),
        }
    }

    /// Whether this state is a fault worth reporting: `Degraded` or
    /// `Unavailable`. `Starting` is warm-up and `Unsupported` is by design.
    pub fn is_fault(&self) -> bool {
        match self {
            Self::Healthy | Self::Starting | Self::Unsupported { .. } => false,
            Self::Degraded { .. } | Self::Unavailable { .. } => true,
        }
    }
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

    /// Adding `Starting` must not change how the three original
    /// variants serialise: an externally tagged enum's existing variants are
    /// unaffected by a new unit variant, so payloads written before this
    /// variant existed still deserialise. `Starting` itself round-trips too.
    #[test]
    fn legacy_payloads_still_deserialise() {
        assert_eq!(
            serde_json::from_str::<CollectorHealth>("\"Healthy\"").unwrap(),
            CollectorHealth::Healthy
        );
        assert_eq!(
            serde_json::from_str::<CollectorHealth>(
                r#"{"Degraded":{"reason":"connections only"}}"#
            )
            .unwrap(),
            CollectorHealth::Degraded {
                reason: "connections only".to_string()
            }
        );
        assert_eq!(
            serde_json::from_str::<CollectorHealth>(r#"{"Unavailable":{"reason":"not started"}}"#)
                .unwrap(),
            CollectorHealth::Unavailable {
                reason: "not started".to_string()
            }
        );

        let starting = serde_json::to_string(&CollectorHealth::Starting).unwrap();
        assert_eq!(starting, "\"Starting\"");
        assert_eq!(
            serde_json::from_str::<CollectorHealth>(&starting).unwrap(),
            CollectorHealth::Starting
        );

        let unsupported = CollectorHealth::unsupported("no eBPF on this kernel");
        let encoded = serde_json::to_string(&unsupported).unwrap();
        assert_eq!(
            encoded,
            r#"{"Unsupported":{"reason":"no eBPF on this kernel"}}"#
        );
        assert_eq!(
            serde_json::from_str::<CollectorHealth>(&encoded).unwrap(),
            unsupported
        );
    }

    #[test]
    fn only_degraded_and_unavailable_are_faults() {
        assert!(!CollectorHealth::Healthy.is_fault());
        assert!(!CollectorHealth::Starting.is_fault());
        assert!(!CollectorHealth::unsupported("by design").is_fault());
        assert!(CollectorHealth::Degraded {
            reason: "store refused the batch".into()
        }
        .is_fault());
        assert!(CollectorHealth::Unavailable {
            reason: "no source".into()
        }
        .is_fault());
    }

    /// Repo-wide belt-and-braces guard alongside the compile-time one: every
    /// `match`/`matches!` on `CollectorHealth` in this codebase is exhaustive
    /// or lists variants explicitly, so a forgotten arm fails the build
    /// (see `resources/service.rs::set_health` and `xtask`'s
    /// `smoke_pending`). This test additionally proves nothing in the repo
    /// went back to recognising collector startup by matching a reason
    /// string - the old `STARTING_REASON` constant/value this variant
    /// replaced.
    #[test]
    fn nothing_in_the_repo_matches_startup_by_reason_string() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir
            .parent()
            .and_then(|p| p.parent())
            .expect("uplink-core lives at <repo>/crates/uplink-core");

        // `old_reason_text` is this needle itself, so this test's own file
        // (which legitimately contains it, right here) is excluded below by
        // path rather than by obscuring the literal.
        let old_constant_name = "STARTING_REASON";
        let old_reason_text = "starting: no sample recorded yet";
        let this_file = std::path::Path::new(file!());

        let mut offenders = Vec::new();
        scan_for_needles(
            repo_root,
            &[old_constant_name, old_reason_text],
            this_file,
            &mut offenders,
        );
        assert!(
            offenders.is_empty(),
            "found the old startup reason-string marker in: {offenders:?}"
        );
    }

    fn scan_for_needles(
        dir: &std::path::Path,
        needles: &[&str],
        this_file: &std::path::Path,
        offenders: &mut Vec<String>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            if path.is_dir() {
                if matches!(
                    file_name.as_ref(),
                    "target" | "node_modules" | ".git" | "dist" | "build"
                ) {
                    continue;
                }
                scan_for_needles(&path, needles, this_file, offenders);
                continue;
            }
            if path.ends_with(this_file) {
                continue;
            }
            let is_source = matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("rs") | Some("ts") | Some("tsx")
            );
            if !is_source {
                continue;
            }
            if let Ok(contents) = std::fs::read_to_string(&path) {
                if needles.iter().any(|needle| contents.contains(needle)) {
                    offenders.push(path.display().to_string());
                }
            }
        }
    }
}
