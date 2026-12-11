//! Collectors for every pillar (resources, installs, network, reachability).
//!
//! Each pillar is split into:
//! - `common/` - frozen, OS-agnostic contracts (traits, shared logic, wire
//!   type re-exports from `uplink-proto`);
//! - `windows/` and `linux/` - OS implementations;
//! - `service.rs` - the pillar's `build` entry point (see [`service`]).
//!
//! File ownership and shared-file rules: `docs/architecture/contracts.md`.

pub mod error;
pub mod health_window;
pub mod service;

pub mod host_changes;
pub mod installs;
pub mod network;
pub mod reachability;
pub mod resources;
