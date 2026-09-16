//! Installs pillar entry point. FROZEN: owned by the contracts step, edited by
//! neither OS item. It only dispatches to the compiled OS module, which must
//! export exactly:
//!
//! ```ignore
//! pub fn build(
//!     ctx: &PillarBuildContext,
//!     store: Arc<dyn InstallsPersistence>,
//! ) -> Result<PillarParts<Command, Topic>, BuildError>;
//! ```
//!
//! from `installs/windows/mod.rs` (item 2-2) and `installs/linux/mod.rs`
//! (item 2-3).

use std::sync::Arc;

use uplink_proto::installs::{Command, Topic};

use super::common::InstallsPersistence;
use crate::service::{BuildError, PillarBuildContext, PillarParts};

#[cfg(target_os = "linux")]
use super::linux as platform;
#[cfg(target_os = "windows")]
use super::windows as platform;

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
mod platform {
    use super::*;

    pub fn build(
        _ctx: &PillarBuildContext,
        _store: Arc<dyn InstallsPersistence>,
    ) -> Result<PillarParts<Command, Topic>, BuildError> {
        Err(BuildError::UnsupportedPlatform)
    }
}

pub fn build(
    ctx: &PillarBuildContext,
    store: Arc<dyn InstallsPersistence>,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    platform::build(ctx, store)
}
