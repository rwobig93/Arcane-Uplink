//! Linux network implementation (item 2-5).
//!
//! - [`ebpf`] - aya loader for `crates/uplink-ebpf` (privileged, all
//!   processes, byte counts);
//! - [`sockets`] - degraded `sock_diag` / `/proc/net` sources with
//!   `/proc/<pid>/fd` owner mapping;
//! - [`dns`] - systemd-resolved varlink monitor with raw port-53 fallback;
//! - [`probe`] - capability probe and source selection with health reasons;
//! - [`identity`], [`cgroup`], [`procfs`] - `AppIdentity` attribution;
//! - [`engine`] / [`backend`] - aggregation, persistence, subscriptions.
//!
//! eBPF object embedding: see [`ebpf::object`] (runtime
//! `UPLINK_EBPF_OBJECT`, or `--cfg uplink_ebpf_embed`), so ordinary builds
//! never need `bpf-linker`.

pub mod backend;
pub mod cgroup;
pub mod dns;
pub mod ebpf;
pub mod engine;
pub mod identity;
pub mod probe;
pub mod procfs;
pub mod sockets;

use std::sync::Arc;

use uplink_proto::network::{Command, Topic};
use uplink_proto::query::UnixMs;

use super::common::FlowPersistence;
use crate::service::{BuildError, PillarBuildContext, PillarParts};

pub fn build(
    ctx: &PillarBuildContext,
    store: Arc<dyn FlowPersistence>,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    let shared = backend::Shared::new(ctx.clone(), store);
    Ok(
        PillarParts::new(backend::LinuxNetworkBackend::new(shared.clone()))
            .with_collector(Arc::new(backend::LinuxNetworkCollector::new(shared))),
    )
}

pub(crate) fn now_unix_ms() -> UnixMs {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as UnixMs)
        .unwrap_or(0)
}
