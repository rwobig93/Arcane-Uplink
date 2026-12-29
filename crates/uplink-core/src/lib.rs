//! Cross-cutting domain types and traits shared by every Arcane Uplink crate:
//! the [`collector::Collector`] trait collectors implement, the stable
//! [`identity::AppIdentity`] collectors emit, the action-ready
//! [`action::Action`] extension point, IPC [`tier::PermissionTier`]s, the
//! service-check condition DSL in [`checks`], the shared outbound-destination
//! guard in [`net_guard`], the shared CSV/JSON [`export`] utility, the
//! shareable incident [`reports`] renderer, and the shared
//! [`time::Timestamp`] alias.

pub mod action;
pub mod build_identity;
pub mod checks;
pub mod collector;
pub mod display_path;
pub mod dll_search;
pub mod entity_policy;
pub mod export;
pub mod flatpak;
pub mod identity;
pub mod lookup_providers;
pub mod minisign;
pub mod net_guard;
pub mod reports;
pub mod tier;
pub mod time;

pub use display_path::DisplayPath;
pub use lookup_providers::{
    LookupKind, LookupProviders, ProviderChoice, SafeUrl, TemplateError, UrlEncoder, UrlTemplate,
};
