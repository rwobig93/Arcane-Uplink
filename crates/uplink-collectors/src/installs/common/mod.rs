//! Cross-platform installs contracts shared by `installs::windows` (item
//! 2-2) and `installs::linux` (item 2-3). Frozen for OS items: implement
//! these traits in your OS module; do not edit files in `common/`.
//!
//! - [`source::PackageSource`] - one implementation per backend (registry,
//!   MSI, MSIX, dpkg, dnf, pacman ...), registered only when detected.
//! - [`diff::InventoryDiff`] - OS-agnostic snapshot diff + attribution merge
//!   producing deduplicated [`InstallEvent`]s.
//! - [`persist::InstallsPersistence`] - inventory, cursor and event storage.
//!
//! Wire types are defined once in `uplink_proto::installs` and re-exported.

pub mod diff;
pub mod persist;
pub mod source;

pub use diff::InventoryDiff;
pub use persist::InstallsPersistence;
pub use source::{ChangeStrategy, JournalBatch, PackageSource};
pub use uplink_proto::installs::{
    InstallChangeKind, InstallEvent, InstallEventKind, InstallScope, InstallsCapabilities,
    InstallsSettings, PackageKey, PackageRecord, PackageSourceKind, SourceAvailability,
    SourceStatus, TimestampPrecision,
};
