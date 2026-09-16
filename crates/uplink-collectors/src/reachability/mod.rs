//! Reachability pillar (item 2-6). `common` holds cross-platform contracts;
//! `windows` and `linux` hold OS-specific probers, cfg-gated so each only
//! compiles on its target OS; `service` is the pillar's `build` entry point.

pub mod checks;
pub mod common;
pub mod consent;
pub mod service;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "linux")]
pub mod linux;
