//! Maps SetupDi device rows (and the installed RAM total) to the
//! [`DeviceInfo`] inventory the diff engine compares.
//!
//! The mapping is pure over [`PnpRow`] so it is testable with fake rows; the
//! live enumeration is [`SetupDiProbe`].

use std::mem::size_of;

use uplink_proto::host_changes::{DeviceClass, DeviceInfo};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceRegistryPropertyW, DIGCF_ALLCLASSES,
    DIGCF_PRESENT, GUID_DEVCLASS_DISKDRIVE, GUID_DEVCLASS_DISPLAY, GUID_DEVCLASS_MONITOR,
    GUID_DEVCLASS_NET, HDEVINFO, SETUP_DI_REGISTRY_PROPERTY, SPDRP_DEVICEDESC, SPDRP_FRIENDLYNAME,
    SP_DEVINFO_DATA,
};

use crate::host_changes::common::SourceError;

/// A device row from SetupDi, reduced to what the mapping needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PnpRow {
    pub instance_id: String,
    pub name: String,
}

impl PnpRow {
    /// The bus enumerator: the instance id up to the first backslash
    /// (`PCI`, `USB`, `ROOT`, `SWD`, ...), upper-cased.
    fn enumerator(&self) -> String {
        self.instance_id
            .split('\\')
            .next()
            .unwrap_or(&self.instance_id)
            .to_ascii_uppercase()
    }
}

/// What to enumerate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PnpQuery {
    /// Every present device under the `USB` enumerator.
    Usb,
    Display,
    DiskDrive,
    Net,
    Monitor,
}

/// The OS facts the inventory is built from.
pub trait HostProbe: Send + Sync {
    fn pnp_rows(&self, query: PnpQuery) -> Result<Vec<PnpRow>, SourceError>;
    fn total_memory_bytes(&self) -> u64;
}

/// Builds the device list of one class from a [`HostProbe`].
pub struct Inventory;

impl Inventory {
    pub fn scan(probe: &dyn HostProbe, class: DeviceClass) -> Result<Vec<DeviceInfo>, SourceError> {
        Ok(match class {
            DeviceClass::Usb => Self::usb(&probe.pnp_rows(PnpQuery::Usb)?),
            DeviceClass::Gpu => Self::gpu(&probe.pnp_rows(PnpQuery::Display)?),
            DeviceClass::Disk => Self::disk(&probe.pnp_rows(PnpQuery::DiskDrive)?),
            DeviceClass::Nic => Self::nic(&probe.pnp_rows(PnpQuery::Net)?),
            DeviceClass::Monitor => Self::monitor(&probe.pnp_rows(PnpQuery::Monitor)?),
            DeviceClass::Ram => vec![Self::ram(probe.total_memory_bytes())],
            DeviceClass::Other => Vec::new(),
        })
    }

    /// USB devices, without the per-function child nodes of a composite
    /// device (`&MI_xx`) and the root hubs: one plugged-in thing is one
    /// device.
    pub fn usb(rows: &[PnpRow]) -> Vec<DeviceInfo> {
        Self::map(rows, DeviceClass::Usb, |row| {
            let id = row.instance_id.to_ascii_uppercase();
            !id.contains("&MI_") && !id.contains("ROOT_HUB")
        })
    }

    /// Physical display adapters. Software adapters (Microsoft Basic Render
    /// Driver) live under the `ROOT` or `SWD` enumerators and are not a GPU
    /// change when they come and go.
    pub fn gpu(rows: &[PnpRow]) -> Vec<DeviceInfo> {
        Self::map(rows, DeviceClass::Gpu, |row| {
            !matches!(row.enumerator().as_str(), "ROOT" | "SWD")
                && !row.name.to_ascii_lowercase().contains("basic render")
        })
    }

    /// Disks other than USB mass storage, which is reported as the USB
    /// device it is. (The removal policy cannot tell them apart: virtual
    /// disks report "orderly removal".)
    pub fn disk(rows: &[PnpRow]) -> Vec<DeviceInfo> {
        Self::map(rows, DeviceClass::Disk, |row| row.enumerator() != "USBSTOR")
    }

    /// Physical network adapters: those on a real bus. Virtual adapters
    /// (VPN, Hyper-V, loopback) live under `ROOT`, `SWD` or vendor
    /// enumerators and come and go on their own.
    pub fn nic(rows: &[PnpRow]) -> Vec<DeviceInfo> {
        Self::map(rows, DeviceClass::Nic, |row| {
            matches!(row.enumerator().as_str(), "PCI" | "USB")
        })
    }

    pub fn monitor(rows: &[PnpRow]) -> Vec<DeviceInfo> {
        Self::map(rows, DeviceClass::Monitor, |_| true)
    }

    /// Installed memory as one item, so a change in the total is a hardware
    /// change of that item.
    pub fn ram(total_bytes: u64) -> DeviceInfo {
        DeviceInfo {
            id: "ram".to_string(),
            class: DeviceClass::Ram,
            name: "System memory".to_string(),
            details: Some(format!(
                "{:.1} GiB",
                total_bytes as f64 / (1u64 << 30) as f64
            )),
        }
    }

    fn map(rows: &[PnpRow], class: DeviceClass, keep: impl Fn(&PnpRow) -> bool) -> Vec<DeviceInfo> {
        rows.iter()
            .filter(|row| keep(row))
            .map(|row| DeviceInfo {
                id: row.instance_id.clone(),
                class,
                name: row.name.clone(),
                details: Some(row.instance_id.clone()),
            })
            .collect()
    }
}

/// Live SetupDi enumeration plus sysinfo for memory.
#[derive(Debug, Default)]
pub struct SetupDiProbe;

impl HostProbe for SetupDiProbe {
    fn pnp_rows(&self, query: PnpQuery) -> Result<Vec<PnpRow>, SourceError> {
        let (class, enumerator): (Option<GUID>, &str) = match query {
            PnpQuery::Usb => (None, "USB"),
            PnpQuery::Display => (Some(GUID_DEVCLASS_DISPLAY), ""),
            PnpQuery::DiskDrive => (Some(GUID_DEVCLASS_DISKDRIVE), ""),
            PnpQuery::Net => (Some(GUID_DEVCLASS_NET), ""),
            PnpQuery::Monitor => (Some(GUID_DEVCLASS_MONITOR), ""),
        };
        let mut flags = DIGCF_PRESENT;
        if class.is_none() {
            flags |= DIGCF_ALLCLASSES;
        }
        let enumerator: Vec<u16> = enumerator.encode_utf16().chain(Some(0)).collect();
        let enumerator_ptr = if enumerator.len() > 1 {
            PCWSTR(enumerator.as_ptr())
        } else {
            PCWSTR::null()
        };
        let set = unsafe {
            SetupDiGetClassDevsW(
                class.as_ref().map(|guid| guid as *const GUID),
                enumerator_ptr,
                None,
                flags,
            )
        }
        .map_err(|err| SourceError(format!("SetupDiGetClassDevsW failed: {err}")))?;
        let set = DeviceInfoSet(set);

        let mut rows = Vec::new();
        for index in 0u32.. {
            let mut data = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            // Ends with ERROR_NO_MORE_ITEMS; any error stops the walk.
            if unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut data) }.is_err() {
                break;
            }
            let Some(instance_id) = set.instance_id(&data) else {
                continue;
            };
            let name = set
                .string_property(&data, SPDRP_FRIENDLYNAME)
                .or_else(|| set.string_property(&data, SPDRP_DEVICEDESC))
                .unwrap_or_else(|| instance_id.clone());
            rows.push(PnpRow { instance_id, name });
        }
        Ok(rows)
    }

    fn total_memory_bytes(&self) -> u64 {
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        system.total_memory()
    }
}

/// Owns an `HDEVINFO` and destroys it on drop.
struct DeviceInfoSet(HDEVINFO);

impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

impl DeviceInfoSet {
    fn instance_id(&self, data: &SP_DEVINFO_DATA) -> Option<String> {
        let mut buffer = [0u16; 512];
        unsafe { SetupDiGetDeviceInstanceIdW(self.0, data, Some(&mut buffer), None) }.ok()?;
        utf16_to_string(&buffer)
    }

    fn string_property(
        &self,
        data: &SP_DEVINFO_DATA,
        property: SETUP_DI_REGISTRY_PROPERTY,
    ) -> Option<String> {
        let mut buffer = [0u8; 1024];
        unsafe {
            SetupDiGetDeviceRegistryPropertyW(self.0, data, property, None, Some(&mut buffer), None)
        }
        .ok()?;
        let wide: Vec<u16> = buffer
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        utf16_to_string(&wide)
    }
}

/// Reads up to the first NUL; `None` for an empty string.
fn utf16_to_string(wide: &[u16]) -> Option<String> {
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    let text = String::from_utf16_lossy(&wide[..len]);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn row(id: &str, name: &str) -> PnpRow {
        PnpRow {
            instance_id: id.to_string(),
            name: name.to_string(),
        }
    }

    #[test]
    fn software_adapters_are_not_gpus() {
        let rows = [
            row("PCI\\VEN_10DE&DEV_2B85\\4&1", "NVIDIA GeForce RTX 5090"),
            row("ROOT\\BASICRENDER\\0000", "Microsoft Basic Render Driver"),
            row("SWD\\BASICRENDER\\1", "Microsoft Basic Render Driver"),
        ];
        let gpus = Inventory::gpu(&rows);
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].class, DeviceClass::Gpu);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 5090");
    }

    #[test]
    fn usb_drops_composite_children_and_root_hubs() {
        let rows = [
            row("USB\\VID_0781&PID_5581\\ABC", "USB Mass Storage Device"),
            row("USB\\VID_046D&PID_C52B&MI_00\\7&1", "USB Input Device"),
            row("USB\\ROOT_HUB30\\4&2", "USB Root Hub (USB 3.0)"),
        ];
        let usb = Inventory::usb(&rows);
        assert_eq!(usb.len(), 1);
        assert_eq!(usb[0].id, "USB\\VID_0781&PID_5581\\ABC");
        assert_eq!(usb[0].class, DeviceClass::Usb);
    }

    #[test]
    fn usb_mass_storage_is_left_to_usb() {
        let rows = [
            row("SCSI\\DISK&VEN_NVME\\1", "Samsung SSD"),
            row("USBSTOR\\DISK&VEN_SANDISK\\2", "SanDisk Ultra"),
            row("SCSI\\DISK&VEN_X\\3", "Virtual disk"),
        ];
        let names: Vec<_> = Inventory::disk(&rows).into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["Samsung SSD", "Virtual disk"]);
    }

    #[test]
    fn only_bus_attached_adapters_are_nics() {
        let rows = [
            row("PCI\\VEN_8086&DEV_15F3\\1", "Intel I225-V"),
            row("USB\\VID_0BDA&PID_8153\\2", "Realtek USB GbE"),
            row("ROOT\\VMS_MP\\0001", "Hyper-V Virtual Ethernet Adapter"),
            row("SWD\\WAN\\1", "WAN Miniport"),
        ];
        let names: Vec<_> = Inventory::nic(&rows).into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["Intel I225-V", "Realtek USB GbE"]);
    }

    #[test]
    fn ram_is_one_item_that_changes_with_the_total() {
        let before = Inventory::ram(32 << 30);
        let after = Inventory::ram(64 << 30);
        assert_eq!(before.id, after.id);
        assert_ne!(before, after);
        assert_eq!(before.details.as_deref(), Some("32.0 GiB"));
    }

    #[test]
    fn utf16_stops_at_nul_and_rejects_blank() {
        assert_eq!(utf16_to_string(&[0x48, 0x69, 0, 0x58]), Some("Hi".into()));
        assert_eq!(utf16_to_string(&[0, 0]), None);
    }

    #[test]
    #[ignore = "prints the live inventory; run manually"]
    fn print_live_inventory() {
        let probe = SetupDiProbe;
        for class in [
            DeviceClass::Usb,
            DeviceClass::Gpu,
            DeviceClass::Disk,
            DeviceClass::Nic,
            DeviceClass::Monitor,
            DeviceClass::Ram,
        ] {
            for device in Inventory::scan(&probe, class).unwrap() {
                println!("{:?} | {} | {}", class, device.id, device.name);
            }
        }
    }
}
