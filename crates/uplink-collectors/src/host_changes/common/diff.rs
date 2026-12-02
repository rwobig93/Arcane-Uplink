//! Inventory diff: what changed between the baseline and a fresh scan.

use std::collections::{BTreeMap, BTreeSet};

use uplink_proto::host_changes::{DeviceClass, DeviceInfo, HostChange};
use uplink_proto::query::UnixMs;

use super::baseline::Baseline;

/// What the sources reported in one round: the classes that were scanned
/// successfully and every device found in them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InventorySnapshot {
    pub classes: BTreeSet<DeviceClass>,
    pub devices: Vec<DeviceInfo>,
}

/// The outcome of one diff: the changes to report and the baseline writes
/// that make the baseline match the snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffResult {
    pub changes: Vec<HostChange>,
    /// Devices to record as present, including per-class seed markers.
    pub upserts: Vec<DeviceInfo>,
    /// Ids to flag as absent.
    pub absent: Vec<String>,
}

impl DiffResult {
    pub fn is_empty(&self) -> bool {
        self.upserts.is_empty() && self.absent.is_empty()
    }
}

pub struct InventoryDiff;

impl InventoryDiff {
    /// A class seen for the first time seeds the baseline without changes,
    /// so enabling the pillar on an existing machine does not report every
    /// device it has. After that, a device that is new (or back after being
    /// absent) is an addition, one that is gone is a removal, and a hardware
    /// device whose description changed is a hardware change.
    pub fn diff(baseline: &Baseline, current: &InventorySnapshot, now_ms: UnixMs) -> DiffResult {
        let mut result = DiffResult::default();
        let mut seen = BTreeMap::new();
        for device in &current.devices {
            if current.classes.contains(&device.class) {
                seen.entry(device.id.as_str()).or_insert(device);
            }
        }

        for &class in &current.classes {
            if !baseline.is_seeded(class) {
                result.upserts.push(Baseline::seed_marker(class));
                result.upserts.extend(
                    seen.values()
                        .filter(|device| device.class == class)
                        .map(|device| (*device).clone()),
                );
                continue;
            }
            for device in seen.values().filter(|device| device.class == class) {
                match baseline.get(&device.id) {
                    Some(entry) if entry.present && entry.device == **device => {}
                    Some(entry) if entry.present => {
                        if class.hardware().is_some() {
                            result.changes.push(HostChange::HardwareChanged {
                                class,
                                before: Some(entry.device.clone()),
                                after: Some((*device).clone()),
                                ts_unix_ms: now_ms,
                            });
                        }
                        result.upserts.push((*device).clone());
                    }
                    _ => {
                        result.changes.push(Self::added((*device).clone(), now_ms));
                        result.upserts.push((*device).clone());
                    }
                }
            }
            for device in baseline.present(class) {
                if !seen.contains_key(device.id.as_str()) {
                    result.changes.push(Self::removed(device.clone(), now_ms));
                    result.absent.push(device.id.clone());
                }
            }
        }
        result
    }

    pub fn added(device: DeviceInfo, ts_unix_ms: UnixMs) -> HostChange {
        match device.class.hardware() {
            Some(_) => HostChange::HardwareChanged {
                class: device.class,
                before: None,
                after: Some(device),
                ts_unix_ms,
            },
            None => HostChange::DeviceAdded { device, ts_unix_ms },
        }
    }

    pub fn removed(device: DeviceInfo, ts_unix_ms: UnixMs) -> HostChange {
        match device.class.hardware() {
            Some(_) => HostChange::HardwareChanged {
                class: device.class,
                before: Some(device),
                after: None,
                ts_unix_ms,
            },
            None => HostChange::DeviceRemoved { device, ts_unix_ms },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_changes::common::baseline::BaselineEntry;

    fn device(id: &str, class: DeviceClass, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            class,
            name: name.into(),
            details: None,
        }
    }

    fn snapshot(classes: &[DeviceClass], devices: Vec<DeviceInfo>) -> InventorySnapshot {
        InventorySnapshot {
            classes: classes.iter().copied().collect(),
            devices,
        }
    }

    fn seeded(snapshot: &InventorySnapshot) -> Baseline {
        let mut baseline = Baseline::default();
        baseline.apply(&InventoryDiff::diff(&baseline, snapshot, 0));
        baseline
    }

    #[test]
    fn the_first_scan_seeds_without_changes() {
        let snap = snapshot(
            &[DeviceClass::Usb, DeviceClass::Gpu],
            vec![
                device("usb:1", DeviceClass::Usb, "Mouse"),
                device("gpu:0", DeviceClass::Gpu, "Card"),
            ],
        );
        let result = InventoryDiff::diff(&Baseline::default(), &snap, 5);
        assert!(result.changes.is_empty());
        assert!(result.absent.is_empty());
        assert_eq!(result.upserts.len(), 4, "two devices and two seed markers");

        let mut baseline = Baseline::default();
        baseline.apply(&result);
        assert!(InventoryDiff::diff(&baseline, &snap, 6).is_empty());
    }

    #[test]
    fn an_empty_class_still_counts_as_seeded() {
        let empty = snapshot(&[DeviceClass::Usb], Vec::new());
        let baseline = seeded(&empty);
        assert!(baseline.is_seeded(DeviceClass::Usb));
        let plugged = snapshot(
            &[DeviceClass::Usb],
            vec![device("usb:1", DeviceClass::Usb, "Mouse")],
        );
        let result = InventoryDiff::diff(&baseline, &plugged, 9);
        assert_eq!(
            result.changes,
            vec![HostChange::DeviceAdded {
                device: device("usb:1", DeviceClass::Usb, "Mouse"),
                ts_unix_ms: 9
            }]
        );
    }

    #[test]
    fn additions_and_removals_are_detected_and_the_baseline_follows() {
        let mouse = device("usb:1", DeviceClass::Usb, "Mouse");
        let key = device("usb:2", DeviceClass::Usb, "Keyboard");
        let mut baseline = seeded(&snapshot(&[DeviceClass::Usb], vec![mouse.clone()]));

        let with_key = snapshot(&[DeviceClass::Usb], vec![mouse.clone(), key.clone()]);
        let added = InventoryDiff::diff(&baseline, &with_key, 1);
        assert_eq!(
            added.changes,
            vec![HostChange::DeviceAdded {
                device: key.clone(),
                ts_unix_ms: 1
            }]
        );
        baseline.apply(&added);

        let without_mouse = snapshot(&[DeviceClass::Usb], vec![key.clone()]);
        let removed = InventoryDiff::diff(&baseline, &without_mouse, 2);
        assert_eq!(
            removed.changes,
            vec![HostChange::DeviceRemoved {
                device: mouse.clone(),
                ts_unix_ms: 2
            }]
        );
        assert_eq!(removed.absent, vec!["usb:1".to_string()]);
        baseline.apply(&removed);
        assert!(InventoryDiff::diff(&baseline, &without_mouse, 3).is_empty());

        let back = InventoryDiff::diff(&baseline, &with_key, 4);
        assert_eq!(
            back.changes,
            vec![HostChange::DeviceAdded {
                device: mouse,
                ts_unix_ms: 4
            }],
            "a device that returns is an addition again"
        );
    }

    #[test]
    fn hardware_classes_report_hardware_changes() {
        let old = device("mon:1", DeviceClass::Monitor, "Dell 24");
        let new = device("mon:1", DeviceClass::Monitor, "Dell 27");
        let extra = device("mon:2", DeviceClass::Monitor, "LG");
        let baseline = seeded(&snapshot(&[DeviceClass::Monitor], vec![old.clone()]));

        let swapped = snapshot(&[DeviceClass::Monitor], vec![new.clone(), extra.clone()]);
        let result = InventoryDiff::diff(&baseline, &swapped, 7);
        assert_eq!(
            result.changes,
            vec![
                HostChange::HardwareChanged {
                    class: DeviceClass::Monitor,
                    before: Some(old.clone()),
                    after: Some(new),
                    ts_unix_ms: 7
                },
                HostChange::HardwareChanged {
                    class: DeviceClass::Monitor,
                    before: None,
                    after: Some(extra),
                    ts_unix_ms: 7
                },
            ]
        );

        let gone =
            InventoryDiff::diff(&baseline, &snapshot(&[DeviceClass::Monitor], Vec::new()), 8);
        assert_eq!(
            gone.changes,
            vec![HostChange::HardwareChanged {
                class: DeviceClass::Monitor,
                before: Some(old),
                after: None,
                ts_unix_ms: 8
            }]
        );
    }

    #[test]
    fn a_renamed_usb_device_is_not_a_change() {
        let baseline = seeded(&snapshot(
            &[DeviceClass::Usb],
            vec![device("usb:1", DeviceClass::Usb, "Mouse")],
        ));
        let renamed = snapshot(
            &[DeviceClass::Usb],
            vec![device("usb:1", DeviceClass::Usb, "Mouse (HID)")],
        );
        let result = InventoryDiff::diff(&baseline, &renamed, 1);
        assert!(result.changes.is_empty());
        assert_eq!(result.upserts.len(), 1);
    }

    #[test]
    fn classes_that_were_not_scanned_are_left_alone() {
        let baseline = seeded(&snapshot(
            &[DeviceClass::Usb, DeviceClass::Disk],
            vec![
                device("usb:1", DeviceClass::Usb, "Mouse"),
                device("disk:0", DeviceClass::Disk, "SSD"),
            ],
        ));
        let usb_only = snapshot(
            &[DeviceClass::Usb],
            vec![device("usb:1", DeviceClass::Usb, "Mouse")],
        );
        assert!(InventoryDiff::diff(&baseline, &usb_only, 1).is_empty());
    }

    #[test]
    fn baseline_rows_load_with_markers_separated() {
        let marker = Baseline::seed_marker(DeviceClass::Nic);
        let baseline = Baseline::from_entries([
            BaselineEntry {
                device: marker,
                present: true,
            },
            BaselineEntry {
                device: device("nic:1", DeviceClass::Nic, "Ethernet"),
                present: false,
            },
        ]);
        assert!(baseline.is_seeded(DeviceClass::Nic));
        assert_eq!(baseline.present(DeviceClass::Nic).count(), 0);
        assert!(baseline.get("nic:1").is_some());
        assert!(baseline.get("seed:nic").is_none());
    }
}
