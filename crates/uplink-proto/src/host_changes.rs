//! `host_changes` pillar: devices, hardware and system files that changed on
//! this machine. The pillar's collectors feed [`HostChange`] into the alert
//! input channel as `AlertInput::HostChange`; the agent turns each into an
//! entry of the event log. The command surface only exposes the last
//! inventory.

use serde::{Deserialize, Serialize};
use uplink_core::tier::PermissionTier;

use crate::events::HardwareClass;
use crate::pillar::{NoTopic, PillarCommand};
use crate::query::UnixMs;

pub const PILLAR: &str = "host_changes";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DeviceClass {
    Usb,
    Gpu,
    Disk,
    Nic,
    Monitor,
    Ram,
    Other,
}

impl DeviceClass {
    /// Stable lowercase id, stored as the baseline `class` column.
    pub fn id(self) -> &'static str {
        match self {
            DeviceClass::Usb => "usb",
            DeviceClass::Gpu => "gpu",
            DeviceClass::Disk => "disk",
            DeviceClass::Nic => "nic",
            DeviceClass::Monitor => "monitor",
            DeviceClass::Ram => "ram",
            DeviceClass::Other => "other",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        [
            DeviceClass::Usb,
            DeviceClass::Gpu,
            DeviceClass::Disk,
            DeviceClass::Nic,
            DeviceClass::Monitor,
            DeviceClass::Ram,
            DeviceClass::Other,
        ]
        .into_iter()
        .find(|class| class.id() == id)
    }

    /// The event-log hardware class, `None` for plug-in devices
    /// ([`DeviceClass::Usb`], [`DeviceClass::Other`]) that are reported as
    /// added or removed instead of as hardware changes.
    pub fn hardware(self) -> Option<HardwareClass> {
        match self {
            DeviceClass::Gpu => Some(HardwareClass::Gpu),
            DeviceClass::Disk => Some(HardwareClass::Disk),
            DeviceClass::Nic => Some(HardwareClass::Nic),
            DeviceClass::Monitor => Some(HardwareClass::Monitor),
            DeviceClass::Ram => Some(HardwareClass::Ram),
            DeviceClass::Usb | DeviceClass::Other => None,
        }
    }
}

/// One device as an OS source sees it. `id` is stable across scans and
/// reboots (hardware id, serial or instance path); `details` is free text
/// for the event body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub class: DeviceClass,
    pub name: String,
    #[serde(default)]
    pub details: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileChangeKind {
    Created,
    Modified,
    Removed,
    Renamed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostChange {
    DeviceAdded {
        device: DeviceInfo,
        ts_unix_ms: UnixMs,
    },
    DeviceRemoved {
        device: DeviceInfo,
        ts_unix_ms: UnixMs,
    },
    /// A hardware-class device appeared (`before: None`), disappeared
    /// (`after: None`) or changed its description (both set).
    HardwareChanged {
        class: DeviceClass,
        before: Option<DeviceInfo>,
        after: Option<DeviceInfo>,
        ts_unix_ms: UnixMs,
    },
    FileChanged {
        path: String,
        change: FileChangeKind,
        ts_unix_ms: UnixMs,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Read(ReadCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadCommand {
    /// Devices seen by the latest scan, ordered by id.
    Inventory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Inventory(Vec<DeviceInfo>),
}

impl PillarCommand for Command {
    const PILLAR: &'static str = PILLAR;
    type Response = Response;

    fn tier(&self) -> PermissionTier {
        match self {
            Command::Read(_) => PermissionTier::Read,
        }
    }
}

/// The pillar has no subscriptions; changes reach clients as events.
pub type Topic = NoTopic;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::test_support::assert_round_trip;

    fn device() -> DeviceInfo {
        DeviceInfo {
            id: "usb:046d:c52b".into(),
            class: DeviceClass::Usb,
            name: "Receiver".into(),
            details: Some("Logitech".into()),
        }
    }

    #[test]
    fn changes_round_trip() {
        for change in [
            HostChange::DeviceAdded {
                device: device(),
                ts_unix_ms: 1,
            },
            HostChange::DeviceRemoved {
                device: device(),
                ts_unix_ms: 2,
            },
            HostChange::HardwareChanged {
                class: DeviceClass::Gpu,
                before: None,
                after: Some(device()),
                ts_unix_ms: 3,
            },
            HostChange::FileChanged {
                path: "/etc/hosts".into(),
                change: FileChangeKind::Renamed,
                ts_unix_ms: 4,
            },
        ] {
            assert_round_trip(&change);
        }
        assert_round_trip(&Command::Read(ReadCommand::Inventory));
        assert_round_trip(&Response::Inventory(vec![device()]));
    }

    #[test]
    fn class_ids_round_trip_and_map_to_hardware() {
        for class in [
            DeviceClass::Usb,
            DeviceClass::Gpu,
            DeviceClass::Disk,
            DeviceClass::Nic,
            DeviceClass::Monitor,
            DeviceClass::Ram,
            DeviceClass::Other,
        ] {
            assert_eq!(DeviceClass::from_id(class.id()), Some(class));
        }
        assert_eq!(
            DeviceClass::Monitor.hardware(),
            Some(HardwareClass::Monitor)
        );
        assert_eq!(DeviceClass::Usb.hardware(), None);
    }
}
