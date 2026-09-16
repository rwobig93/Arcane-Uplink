//! Windows installs implementation (item 2-2): registry Uninstall inventory
//! (`registry`/`watcher`), MSI installer log correlation (`msi_log`),
//! MSIX/Store tracking (`msix`), winget/Chocolatey/Scoop attribution
//! (`attribution`), and the [`PillarBackend`]/[`Collector`] wiring
//! (`backend`) that ties them together via `common::InventoryDiff`.
//!
//! `reliability` documents the one plan item intentionally left unimplemented
//! (`Win32_ReliabilityRecords` enrichment) - see its module doc.

use std::sync::Arc;

use uplink_proto::installs::{Command, Topic};

use super::common::InstallsPersistence;
use crate::service::{BuildError, PillarBuildContext, PillarParts};

mod attribution;
mod backend;
mod eventlog;
mod msi_log;
mod msix;
mod registry;
mod reliability;
mod watcher;

pub fn build(
    ctx: &PillarBuildContext,
    store: Arc<dyn InstallsPersistence>,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    backend::build(ctx, store)
}
