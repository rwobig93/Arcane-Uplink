//! Linux network implementation.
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
mod recovery;
pub mod sockets;

use std::sync::Arc;
use std::time::Duration;

pub(crate) use uplink_core::time::now_unix_ms;
use uplink_proto::network::{Command, Topic};

use super::common::FlowPersistence;
use crate::service::{BuildError, PillarBuildContext, PillarParts};

/// How often the flow sources poll; traffic reaches the engine in steps of
/// this size, so no live window or rate may be shorter.
pub const SOURCE_POLL: Duration = Duration::from_secs(1);

/// Consecutive failed reads after which a source gives up and is restarted.
pub const MAX_CONSECUTIVE_ERRORS: u32 = 5;

/// Counts the consecutive read errors of one source.
#[derive(Debug, Default)]
pub struct FailureStreak(u32);

impl FailureStreak {
    /// Records an error; `true` once the source should give up.
    pub fn fail(&mut self) -> bool {
        self.0 = self.0.saturating_add(1);
        self.0 >= MAX_CONSECUTIVE_ERRORS
    }

    pub fn clear(&mut self) {
        self.0 = 0;
    }
}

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
