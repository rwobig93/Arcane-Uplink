//! Network pillar entry point. FROZEN: owned by the contracts step, edited by
//! neither OS item. It only dispatches to the compiled OS module, which must
//! export exactly:
//!
//! ```ignore
//! pub fn build(
//!     ctx: &PillarBuildContext,
//!     store: Arc<dyn FlowPersistence>,
//! ) -> Result<PillarParts<Command, Topic>, BuildError>;
//! ```
//!
//! from `network/windows/mod.rs` (item 2-4) and `network/linux/mod.rs`
//! (item 2-5).

use std::sync::Arc;

use uplink_proto::network::{Command, Topic};

use super::common::FlowPersistence;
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
        _store: Arc<dyn FlowPersistence>,
    ) -> Result<PillarParts<Command, Topic>, BuildError> {
        Err(BuildError::UnsupportedPlatform)
    }
}

pub fn build(
    ctx: &PillarBuildContext,
    store: Arc<dyn FlowPersistence>,
) -> Result<PillarParts<Command, Topic>, BuildError> {
    platform::build(ctx, store)
}
