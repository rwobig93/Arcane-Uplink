//! Resources pillar (item 2-1). `common` holds cross-platform contracts;
//! `windows` and `linux` hold OS-specific samplers, cfg-gated so each only
//! compiles on its target OS; `service` is the pillar's `build` entry point.

pub mod common;
pub mod service;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "linux")]
pub mod linux;
