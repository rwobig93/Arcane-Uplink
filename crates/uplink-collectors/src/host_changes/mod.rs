//! Host-changes pillar: devices, hardware and system files that changed on
//! this machine.
//!
//! - `common` - OS-agnostic contracts and logic: the source traits, the
//!   inventory diff against a persisted baseline, flap debouncing and the
//!   watch-list helpers.
//! - `windows` / `linux` - inventory sources for one OS each, cfg-gated here.
//!   Each exposes `sources()`, which the collector calls.
//! - `watch` - the system-file watcher; exposes `source()`.
//! - `service` - the pillar's `build` entry point, the scan loop and the
//!   collector.
//!
//! Wire types live in `uplink_proto::host_changes`.

pub mod common;
pub mod service;
pub mod watch;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "linux")]
pub mod linux;
