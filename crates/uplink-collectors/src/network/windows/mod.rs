//! Windows network implementation (item 2-4).
//!
//! - [`etw`] - privileged ETW session (`ArcaneUplink-Net`): Kernel-Network
//!   flows + DNS-Client answers, `EventsLost` via `ControlTraceW`.
//! - [`table`] - degraded `GetExtendedTcpTable`/`GetExtendedUdpTable`
//!   snapshots ("connections only", no byte counts).
//! - [`select`] - automatic source selection and health reasons.
//! - [`events`] - ETW property decoding (fixture-testable).
//! - [`lifecycle`] - process start/stop records from ETW Kernel-Process.
//! - [`process`], [`services`], [`signer`], [`attribution`] - process
//!   identity, svchost service names, Authenticode signer, `AppIdentity`.
//! - [`hosts`], [`live`], [`monitor`] - endpoint names, live view, activity
//!   signals and the collector/backend.
//!
//! Observation only: no WFP filters are created.

use std::sync::Arc;

use uplink_proto::network::{Command, Topic};

use super::common::FlowPersistence;
use crate::service::{BuildError, PillarBuildContext, PillarParts};

pub mod attribution;
pub mod etw;
pub mod events;
pub mod hosts;
pub mod lifecycle;
pub mod live;
pub mod monitor;
pub mod process;
pub mod select;
pub mod services;
pub mod signer;
pub mod table;

pub use monitor::{MonitorOptions, WindowsNetworkMonitor, COLLECTOR_NAME};

pub fn build(
    ctx: &PillarBuildContext,
    store: Arc<dyn FlowPersistence>,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    let monitor = WindowsNetworkMonitor::new(ctx, store, MonitorOptions::default());
    Ok(PillarParts::new(monitor.clone()).with_collector(Arc::new(monitor)))
}
