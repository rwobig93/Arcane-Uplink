//! Cross-platform host-change contracts. Frozen: OS sources implement the
//! traits in [`source`]; they never edit this module.

pub mod baseline;
pub mod debounce;
pub mod diff;
pub mod source;
pub mod watch_list;

pub use baseline::{Baseline, BaselineEntry, BaselineStore};
pub use debounce::{Debouncer, DEFAULT_DEBOUNCE};
pub use diff::{DiffResult, InventoryDiff, InventorySnapshot};
pub use source::{
    ChangeEmitter, FileChangeSource, InventorySource, ScanWake, Shutdown, ShutdownTrigger,
    SourceError,
};
pub use uplink_proto::host_changes::{
    DeviceClass, DeviceInfo, FileChangeKind, HostChange, ReadCommand, Response,
};
