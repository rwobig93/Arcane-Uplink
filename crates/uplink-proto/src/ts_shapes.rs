//! TypeScript-export-only mirrors of `uplink-core` types used as pillar
//! message fields.
//!
//! `ts-rs`'s `#[derive(TS)]` cannot be added to `uplink-core` types from this
//! crate (orphan rule: neither the `TS` trait nor those types are owned
//! here), and `xtask`'s `gen-ts` command owns only `crates/uplink-proto/**`.
//! Each mirror below is a private-to-generation shadow of the real
//! `uplink-core` type's `serde` wire shape (never constructed, only used via
//! `#[ts(as = "...")]` on the real field) - keep it in lockstep with the
//! `uplink-core` type it shadows whenever that type's shape changes.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Mirrors [`uplink_core::collector::PrivilegeMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "core/")]
pub enum TsPrivilegeMode {
    Privileged,
    Degraded,
}

/// Mirrors [`uplink_core::collector::CollectorHealth`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "core/")]
pub enum TsCollectorHealth {
    Healthy,
    Starting,
    Degraded { reason: String },
    Unavailable { reason: String },
}

/// Mirrors [`uplink_core::tier::PermissionTier`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "core/")]
pub enum TsPermissionTier {
    Read,
    Configure,
    Act,
}

/// Mirrors [`uplink_core::action::Action`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "core/")]
pub enum TsAction {
    Notify { channel_id: String },
}

/// Mirrors [`uplink_core::action::ActionOutcome`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "core/")]
pub enum TsActionOutcome {
    Succeeded,
    Failed { reason: String },
}
