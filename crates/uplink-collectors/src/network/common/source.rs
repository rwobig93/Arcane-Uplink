//! OS collection backends for the network pillar.

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_proto::network::NetworkCapabilities;

use super::dns::DnsObservation;
use super::flow::FlowEvent;
use crate::error::SourceError;

/// A flow event producer: ETW Kernel-Network session or TCP/UDP table poller
/// (Windows), eBPF programs or `sock_diag` poller (Linux).
///
/// `start` spawns the producer and returns once it is running; the producer
/// stops when `stop` is called or when `events` is closed. Keep the hot path
/// allocation-light: heavy attribution work (service names, file hashes,
/// signer lookup) belongs on a background task, not in the event callback.
#[async_trait]
pub trait FlowSource: Send + Sync {
    /// Stable name used in collector health (e.g. `"network.etw"`).
    fn name(&self) -> &str;

    /// Current capabilities, including `byte_counts_available` and the live
    /// `events_lost` count.
    fn capabilities(&self) -> NetworkCapabilities;

    async fn start(&self, events: mpsc::Sender<FlowEvent>) -> Result<(), SourceError>;

    async fn stop(&self) -> Result<(), SourceError>;
}

/// A DNS answer producer: ETW DNS-Client (Windows), systemd-resolved
/// `io.systemd.Resolve.Monitor` or port-53 parsing (Linux). Same lifecycle
/// rules as [`FlowSource`].
#[async_trait]
pub trait DnsObserver: Send + Sync {
    fn name(&self) -> &str;

    async fn start(&self, observations: mpsc::Sender<DnsObservation>) -> Result<(), SourceError>;

    async fn stop(&self) -> Result<(), SourceError>;
}
