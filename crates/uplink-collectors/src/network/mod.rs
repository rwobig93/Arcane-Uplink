//! Network pillar. `common` holds
//! cross-platform contracts; `windows` and `linux` hold OS-specific
//! implementations, cfg-gated so each only compiles on its target OS;
//! `service` is a frozen cfg-dispatch to the OS module's `build`.

pub mod common;
pub mod enrich_worker;
pub(crate) mod live_slot;
pub mod service;
pub mod throughput_watch;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "linux")]
pub mod linux;
