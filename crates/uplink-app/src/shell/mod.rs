//! Application shell: windows, routing, sidebar and host bridge.
//!
//! Feature screens never touch `app.rs`: lifecycle behaviour plugs in through [`startup`],
//! window chrome through [`chrome`], and platform integrations through the
//! `subscription`/`update` pairs in `crate::platform`.

pub mod app;
pub mod bridge;
pub mod chrome;
pub mod ctx;
pub mod degraded;
pub mod destination;
pub mod entity_actions;
pub mod entity_menu;
pub mod events_feed;
pub mod features;
pub mod pillar;
pub mod popup;
pub mod rounded_surface;
pub mod routing;
pub mod scope;
pub mod selection;
pub mod sidebar;
pub mod startup;
pub mod theming;

pub use app::{App, Message, WindowKind};
