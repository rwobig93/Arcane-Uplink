//! Cross-platform network contracts shared by `network::windows`
//! (ETW / TCP-UDP tables) and `network::linux` (eBPF / sock_diag).
//! Frozen for OS items: implement these traits in your OS module; do not
//! edit files in `common/`.
//!
//! - [`flow::FlowAggregator`] - OS-agnostic per-flow counters with a live
//!   (1s) window, an open-connection set with idle pruning (the live view is
//!   built from both) and 1-minute rollup buckets.
//! - [`flow::FirstSeenTracker`] - "new app first connection" detection.
//! - [`dns::DnsCache`] - IP -> observed DNS name with TTL.
//! - [`source::FlowSource`] / [`source::DnsObserver`] - OS collection
//!   backends feeding the aggregator and cache.
//! - [`persist::FlowPersistence`] - identity, rollup and history storage.
//! - [`persist_health::PersistHealth`] - windowed store-write health notes.
//!
//! Wire types are defined once in `uplink_proto::network` and re-exported.

pub mod dns;
pub mod flow;
pub mod persist;
pub mod persist_health;
pub mod persist_queue;
pub mod source;

pub use dns::{DnsCache, DnsObservation};
pub use flow::{
    FirstSeenTracker, FlowActivity, FlowAggregator, FlowBucket, FlowCounters, FlowEvent, FlowKey,
    LiveFlow, OpenFlows,
};
pub use persist::FlowPersistence;
pub use persist_health::{
    PersistHealth, PersistHealthCounts, PersistTotals, WindowedCounter, HEALTH_WINDOW,
};
pub use persist_queue::{PersistJob, PersistQueue, PersistReport};
pub use source::{DnsObserver, FlowSource};
pub use uplink_proto::network::{
    ActivityEvent, AppRef, CollectionMode, Direction, FlowRollup, FlowStat, HostSource, LiveView,
    NetworkCapabilities, NetworkSettings, RemoteEndpoint, Transport,
};
