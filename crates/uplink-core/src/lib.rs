//! Cross-cutting domain types and traits shared by every Arcane Uplink crate:
//! the [`collector::Collector`] trait collectors implement, the stable
//! [`identity::AppIdentity`] collectors emit, the action-ready
//! [`action::Action`] extension point, IPC [`tier::PermissionTier`]s, the
//! service-check condition DSL in [`checks`], the shared outbound-destination
//! guard in [`net_guard`], the shared CSV/JSON [`export`] utility, the
//! shareable incident [`reports`] renderer, and the shared
//! [`time::Timestamp`] alias.

pub mod action;
pub mod checks;
pub mod collector;
pub mod dll_search;
pub mod export;
pub mod identity;
pub mod minisign;
pub mod net_guard;
pub mod reports;
pub mod tier;
pub mod time;
