//! Cross-platform network contracts shared by `network::windows`
//! (ETW / TCP-UDP tables) and `network::linux` (eBPF / sock_diag).
//! OS modules implement these traits; pump helpers shared by both OSes
//! live here too.
//!
//! - [`flow::FlowAggregator`] - OS-agnostic per-flow counters with a live
//!   (1s) window, an open-connection set with idle pruning (the live view is
//!   built from both) and 1-minute rollup buckets.
//! - [`flow::FirstSeenTracker`] - "new app first connection" detection.
//! - [`dns::DnsCache`] - IP -> observed DNS name with TTL.
//! - [`source::FlowSource`] / [`source::DnsObserver`] - OS collection
//!   backends feeding the aggregator and cache.
//! - [`persist::FlowPersistence`] - identity, rollup and history storage.
//! - [`persist_queue::PersistQueue`] - bounded single-writer store queue.
//! - [`persist_backlog::HeldRowCap`] / [`persist_backlog::PendingIdentities`] -
//!   data a pump holds while the queue is full, and its bound.
//! - [`persist_health::PersistHealth`] - windowed store-write health notes.
//!
//! Wire types are defined once in `uplink_proto::network` and re-exported.

pub mod activity_forward;
pub mod coalesce;
pub mod dns;
pub mod flow;
pub mod persist;
pub mod persist_backlog;
pub mod persist_health;
pub mod persist_queue;
pub mod source;
#[cfg(test)]
pub mod test_store;

pub use activity_forward::{forward_activity, ActivityLag};
pub use coalesce::FlowCoalescer;
pub use dns::{DnsCache, DnsObservation};
pub use flow::{
    FirstSeenTracker, FlowActivity, FlowAggregator, FlowBucket, FlowBurst, FlowCounters, FlowEvent,
    FlowKey, LiveFlow, OpenFlows,
};
pub use persist::FlowPersistence;
pub use persist_backlog::{HeldRowCap, PendingIdentities, MAX_HELD_ROWS};
pub use persist_health::{
    PersistHealth, PersistHealthCounts, PersistTotals, WindowedCounter, HEALTH_WINDOW,
};
pub use persist_queue::{
    PersistJob, PersistQueue, PersistReport, PERSIST_DRAIN_TIMEOUT, PERSIST_QUEUE_CAPACITY,
};
pub use source::{DnsObserver, FlowSource};
pub use uplink_proto::network::{
    ActivityEvent, AppRef, CollectionMode, Direction, FlowRollup, FlowStat, HostSource, LiveView,
    NetworkCapabilities, NetworkSettings, RemoteEndpoint, Transport,
};
