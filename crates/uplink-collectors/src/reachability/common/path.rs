//! [`PathAnalyzer`]: signature only.
//!
//! The implementation is owned by item 2-6 and lives in
//! `reachability/common/analysis.rs`, which does not exist yet. 2-6 creates
//! it (appending `pub mod analysis;` to `common/mod.rs`) with fixture tests
//! covering rate-limited intermediate hops, drop localisation, ECMP-tolerant
//! path changes and the "all hops silent, destination reachable" pattern.

use uplink_proto::reachability::{ProbeRun, ReachabilityEvent, Target, TargetState};

/// Stateful per-target path analysis. Fed every completed [`ProbeRun`] (in
/// order), it maintains rolling per-hop stats and a baseline path, and emits
/// raw [`ReachabilityEvent`]s. It never evaluates alert rules.
pub trait PathAnalyzer: Send {
    /// Ingests one run for `target` and returns the events it triggers.
    fn ingest(&mut self, target: &Target, run: &ProbeRun) -> Vec<ReachabilityEvent>;

    /// Current state derived from recent runs.
    fn state(&self, target_id: &str) -> TargetState;

    /// Consecutive failed runs for the target.
    fn consecutive_failures(&self, target_id: &str) -> u32;

    /// Drops all state for a removed target.
    fn forget(&mut self, target_id: &str);
}
