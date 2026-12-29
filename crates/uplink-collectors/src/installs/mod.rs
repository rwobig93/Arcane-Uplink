//! Installs pillar. `common` holds
//! cross-platform contracts; `windows` and `linux` hold OS-specific
//! implementations, cfg-gated so each only compiles on its target OS;
//! `service` is a frozen cfg-dispatch to the OS module's `build`.

#[cfg(any(target_os = "linux", test))]
mod command;
pub mod common;
#[cfg(any(target_os = "linux", test))]
mod log_text;
pub mod service;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "linux")]
pub mod linux;
