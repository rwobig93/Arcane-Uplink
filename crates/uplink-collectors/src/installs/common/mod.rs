//! Cross-platform installs contracts shared by `installs::windows`
//! and `installs::linux`. Frozen for OS items: implement
//! these traits in your OS module; do not edit files in `common/`.
//!
//! - [`source::PackageSource`] - one implementation per backend (registry,
//!   MSI, MSIX, dpkg, dnf, pacman ...), registered only when detected.
//! - [`diff::InventoryDiff`] - OS-agnostic snapshot diff + attribution merge
//!   producing deduplicated [`InstallEvent`]s.
//! - [`persist::InstallsPersistence`] - inventory, cursor and event storage.
//! - [`identity::PackageIdentity`] - version-independent product identity
//!   stored in `PackageRecord::extra["identity"]`, used to pair removals
//!   and installs into updates.
//! - [`version`] - version ordering for merges and pairing.
//! - [`settle::Settle`] - change-signal debounce before a scan.
//! - [`pending::PendingRemovals`] - removals held back until a matching
//!   reinstall turns them into an update or the hold expires.
//! - [`repair::RepairPlanner`] - finds stored removal plus install pairs that
//!   are one update, for the one-time history repair.
//!
//! Wire types are defined once in `uplink_proto::installs` and re-exported.

pub mod diff;
pub mod identity;
#[cfg(test)]
pub(crate) mod memory;
pub mod pending;
pub mod persist;
pub mod repair;
pub mod settle;
pub mod source;
pub mod version;

pub use diff::InventoryDiff;
pub use identity::PackageIdentity;
pub use pending::{PendingRemovals, RemovalHold};
pub use persist::InstallsPersistence;
pub use repair::{RepairPairing, RepairPlanner};
pub use settle::Settle;
pub use source::{ChangeStrategy, JournalBatch, PackageSource};
pub use uplink_proto::installs::{
    InstallChangeKind, InstallEvent, InstallEventKind, InstallScope, InstallsCapabilities,
    InstallsSettings, PackageKey, PackageRecord, PackageSourceKind, SourceAvailability,
    SourceStatus, TimestampPrecision,
};
