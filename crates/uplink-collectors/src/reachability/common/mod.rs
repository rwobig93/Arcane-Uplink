//! Cross-platform reachability contracts for item 2-6.
//!
//! - [`prober::Prober`] - privileged (trippy-core) and degraded (ICMP-only:
//!   `IcmpSendEcho2` on Windows, surge-ping datagram sockets on Linux)
//!   implementations live in `reachability::windows` / `reachability::linux`.
//! - [`prober::resolve_target`] - OS-agnostic address resolution honouring
//!   `AddressFamily`.
//! - [`limits::ProbeLimits`] - how much traffic a target may make the
//!   privileged agent send; out-of-range values are refused, never clamped.
//! - [`stats`] - raw RTT series -> `PingSummary` / `HopStat`.
//! - [`path::PathAnalyzer`] - signature only. Its implementation (per-hop
//!   baselines, drop localisation, ECMP-tolerant `PathChanged`, the
//!   "hops silent, destination reachable" pattern) belongs to item 2-6 in
//!   `reachability/common/analysis.rs`. That file is intentionally absent;
//!   2-6 creates it and appends `pub mod analysis;` below.
//! - [`persist::ProbePersistence`] - run history storage.
//!
//! Wire types are defined once in `uplink_proto::reachability` and
//! re-exported.

pub mod limits;
pub mod path;
pub mod persist;
pub mod prober;
pub mod stats;

pub use limits::ProbeLimits;
pub use path::PathAnalyzer;
pub use persist::ProbePersistence;
pub use prober::{
    resolve_target, HopSeries, PingOptions, PingSeries, ProbeError, Prober, ResolvedTarget,
    TraceOptions,
};
pub use uplink_proto::reachability::{
    AddressFamily, HopEnrichment, HopRef, HopStat, PingSummary, ProbeFailure, ProbeFailureKind,
    ProbeMode, ProbeModes, ProbeProtocol, ProbeRun, ProbeThresholds, ReachabilityCapabilities,
    ReachabilityEvent, Target, TargetState, TargetStatus, TraceStrategy,
};
pub mod analysis;
pub mod scheduler;
pub use analysis::{
    describe_hop, incident_summary, incident_summary_named, AnalyzerConfig, HopPathAnalyzer,
};
