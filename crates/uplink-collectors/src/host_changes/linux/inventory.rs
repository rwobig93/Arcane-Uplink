//! Device inventory read from sysfs and procfs. Both roots are parameters so
//! tests run against a generated tree.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use uplink_proto::host_changes::{DeviceClass, DeviceInfo};

/// Block devices that are software constructs, not hardware.
const VIRTUAL_DISK_PREFIXES: &[&str] = &["loop", "ram", "zram", "dm-", "md", "nbd", "sr", "fd"];

/// USB root hubs are named `usbN` and describe the host controller, which
/// the PCI inventory already covers.
const ROOT_HUB_PREFIX: &str = "usb";

#[derive(Debug, Clone)]
pub struct Inventory {
    sys: PathBuf,
    proc: PathBuf,
}

impl Inventory {
    pub fn new(sys: impl Into<PathBuf>, proc: impl Into<PathBuf>) -> Self {
        Self {
            sys: sys.into(),
            proc: proc.into(),
        }
    }

    /// The live system's `/sys` and `/proc`.
    pub fn system() -> Self {
        Self::new("/sys", "/proc")
    }

    /// Every device of the covered classes. A subsystem directory that does
    /// not exist (no DRM on a headless box) contributes nothing; any other
    /// read failure fails the whole scan so it is never read as removals.
    pub fn scan(&self) -> io::Result<Vec<DeviceInfo>> {
        fs::metadata(&self.sys)?;
        let mut devices = Vec::new();
        self.usb(&mut devices)?;
        self.drm(&mut devices)?;
        self.net(&mut devices)?;
        self.block(&mut devices)?;
        self.ram(&mut devices)?;
        Ok(devices)
    }

    fn usb(&self, out: &mut Vec<DeviceInfo>) -> io::Result<()> {
        let root = self.sys.join("bus/usb/devices");
        for name in list_dir(&root)? {
            if name.contains(':') || name.starts_with(ROOT_HUB_PREFIX) {
                continue;
            }
            let dir = root.join(&name);
            let (Some(vendor), Some(product)) = (
                read_attr(&dir.join("idVendor")),
                read_attr(&dir.join("idProduct")),
            ) else {
                continue;
            };
            let serial = read_attr(&dir.join("serial")).unwrap_or_else(|| name.clone());
            out.push(DeviceInfo {
                id: format!("usb:{vendor}:{product}:{serial}"),
                class: DeviceClass::Usb,
                name: read_attr(&dir.join("product"))
                    .unwrap_or_else(|| format!("{vendor}:{product}")),
                details: read_attr(&dir.join("manufacturer")),
            });
        }
        Ok(())
    }

    fn drm(&self, out: &mut Vec<DeviceInfo>) -> io::Result<()> {
        let root = self.sys.join("class/drm");
        for name in list_dir(&root)? {
            let dir = root.join(&name);
            if is_card(&name) {
                out.push(gpu(&name, &dir));
            } else if let Some(connector) = connector_of(&name) {
                if read_attr(&dir.join("status")).as_deref() == Some("connected") {
                    out.push(monitor(connector, &dir));
                }
            }
        }
        Ok(())
    }

    fn net(&self, out: &mut Vec<DeviceInfo>) -> io::Result<()> {
        let root = self.sys.join("class/net");
        for name in list_dir(&root)? {
            let dir = root.join(&name);
            // Physical interfaces hang off a bus device; bridges, veths,
            // tunnels and loopback have none.
            if !dir.join("device").exists() {
                continue;
            }
            let mac = read_attr(&dir.join("address")).filter(|mac| mac != "00:00:00:00:00:00");
            let driver = uevent_value(&dir.join("device/uevent"), "DRIVER");
            let details = match (&mac, driver) {
                (Some(mac), Some(driver)) => Some(format!("{mac}, driver {driver}")),
                (Some(mac), None) => Some(mac.clone()),
                (None, Some(driver)) => Some(format!("driver {driver}")),
                (None, None) => None,
            };
            out.push(DeviceInfo {
                id: format!("nic:{}", mac.as_deref().unwrap_or(&name)),
                class: DeviceClass::Nic,
                name,
                details,
            });
        }
        Ok(())
    }

    fn block(&self, out: &mut Vec<DeviceInfo>) -> io::Result<()> {
        let root = self.sys.join("block");
        for name in list_dir(&root)? {
            if VIRTUAL_DISK_PREFIXES.iter().any(|p| name.starts_with(p)) {
                continue;
            }
            let dir = root.join(&name);
            let serial = ["device/serial", "device/wwid", "wwid"]
                .iter()
                .find_map(|attr| read_attr(&dir.join(attr)));
            let size = read_attr(&dir.join("size"))
                .and_then(|sectors| sectors.parse::<u64>().ok())
                .map(|sectors| format!("{:.1} GiB", sectors as f64 * 512.0 / GIB));
            out.push(DeviceInfo {
                id: format!("disk:{}", serial.as_deref().unwrap_or(&name)),
                class: DeviceClass::Disk,
                name: read_attr(&dir.join("device/model")).unwrap_or_else(|| name.clone()),
                details: size,
            });
        }
        Ok(())
    }

    fn ram(&self, out: &mut Vec<DeviceInfo>) -> io::Result<()> {
        let text = match fs::read_to_string(self.proc.join("meminfo")) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if let Some(kib) = mem_total_kib(&text) {
            out.push(DeviceInfo {
                id: "ram:total".into(),
                class: DeviceClass::Ram,
                name: "System memory".into(),
                details: Some(format!("{} MiB", kib / 1024)),
            });
        }
        Ok(())
    }
}

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

fn gpu(card: &str, dir: &Path) -> DeviceInfo {
    let uevent = dir.join("device/uevent");
    let slot = uevent_value(&uevent, "PCI_SLOT_NAME");
    let pci_id = uevent_value(&uevent, "PCI_ID");
    let driver = uevent_value(&uevent, "DRIVER");
    DeviceInfo {
        id: format!("gpu:{}", slot.as_deref().unwrap_or(card)),
        class: DeviceClass::Gpu,
        name: match (&pci_id, &driver) {
            (Some(pci_id), _) => format!("GPU {}", pci_id.to_ascii_lowercase()),
            (None, Some(driver)) => format!("{driver} GPU"),
            (None, None) => format!("GPU {card}"),
        },
        details: match (driver, slot) {
            (Some(driver), Some(slot)) => Some(format!("driver {driver}, PCI {slot}")),
            (Some(driver), None) => Some(format!("driver {driver}")),
            (None, Some(slot)) => Some(format!("PCI {slot}")),
            (None, None) => None,
        },
    }
}

fn monitor(connector: &str, dir: &Path) -> DeviceInfo {
    let edid = fs::read(dir.join("edid"))
        .ok()
        .and_then(|bytes| Edid::parse(&bytes));
    match edid {
        Some(edid) => DeviceInfo {
            id: format!(
                "monitor:{connector}:{}{:04X}:{:08X}",
                edid.manufacturer, edid.product_code, edid.serial
            ),
            class: DeviceClass::Monitor,
            name: edid.name.unwrap_or_else(|| connector.to_owned()),
            details: Some(format!(
                "{connector}, {} {:04X}",
                edid.manufacturer, edid.product_code
            )),
        },
        None => DeviceInfo {
            id: format!("monitor:{connector}"),
            class: DeviceClass::Monitor,
            name: connector.to_owned(),
            details: None,
        },
    }
}

/// `card0`, `card12`; not connector entries such as `card0-HDMI-A-1`.
fn is_card(name: &str) -> bool {
    name.strip_prefix("card")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// `HDMI-A-1` from `card0-HDMI-A-1`.
fn connector_of(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("card")?;
    let (index, connector) = rest.split_once('-')?;
    (!index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()) && !connector.is_empty())
        .then_some(connector)
}

fn mem_total_kib(meminfo: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let value = line.strip_prefix("MemTotal:")?;
        value.trim().strip_suffix("kB")?.trim().parse().ok()
    })
}

/// The identity fields of a base EDID block.
#[derive(Debug, PartialEq, Eq)]
pub struct Edid {
    pub manufacturer: String,
    pub product_code: u16,
    pub serial: u32,
    pub name: Option<String>,
}

impl Edid {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    const BLOCK_LEN: usize = 128;
    const NAME_TAG: u8 = 0xFC;

    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < Self::BLOCK_LEN || bytes[..8] != Self::HEADER {
            return None;
        }
        let packed = u16::from_be_bytes([bytes[8], bytes[9]]);
        let manufacturer: String = [10, 5, 0]
            .iter()
            .map(|shift| char::from(b'A' - 1 + ((packed >> shift) & 0x1F) as u8))
            .collect();
        let name = [54, 72, 90, 108].iter().find_map(|&at| {
            let d = &bytes[at..at + 18];
            if d[..3] != [0, 0, 0] || d[3] != Self::NAME_TAG {
                return None;
            }
            let text: String = d[5..]
                .iter()
                .take_while(|&&b| b != 0x0A)
                .map(|&b| char::from(b))
                .collect();
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        });
        Some(Self {
            manufacturer,
            product_code: u16::from_le_bytes([bytes[10], bytes[11]]),
            serial: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            name,
        })
    }
}

/// Sorted entry names of `dir`; empty when it does not exist.
fn list_dir(dir: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut names = Vec::new();
    for entry in entries {
        if let Some(name) = entry?.file_name().to_str() {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

fn read_attr(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn uevent_value(path: &Path, key: &str) -> Option<String> {
    fs::read_to_string(path).ok()?.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        (k == key && !v.is_empty()).then(|| v.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Tree(PathBuf);

    impl Tree {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "uplink-hostchanges-linux-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).expect("tree root");
            Self(dir)
        }

        fn file(&self, rel: &str, content: impl AsRef<[u8]>) {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            fs::write(path, content).expect("write");
        }

        fn inventory(&self) -> Inventory {
            Inventory::new(self.0.join("sys"), self.0.join("proc"))
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn edid(name: &str) -> Vec<u8> {
        let mut b = vec![0u8; 128];
        b[..8].copy_from_slice(&Edid::HEADER);
        // "DEL": D=4, E=5, L=12
        let packed: u16 = (4 << 10) | (5 << 5) | 12;
        b[8..10].copy_from_slice(&packed.to_be_bytes());
        b[10..12].copy_from_slice(&0xA0B1u16.to_le_bytes());
        b[12..16].copy_from_slice(&0x0102_0304u32.to_le_bytes());
        b[54 + 3] = Edid::NAME_TAG;
        let text = format!("{name}\n");
        b[59..59 + text.len()].copy_from_slice(text.as_bytes());
        b
    }

    fn populated() -> Tree {
        let t = Tree::new();
        t.file("sys/bus/usb/devices/1-2/idVendor", "046d\n");
        t.file("sys/bus/usb/devices/1-2/idProduct", "c52b\n");
        t.file("sys/bus/usb/devices/1-2/product", "USB Receiver\n");
        t.file("sys/bus/usb/devices/1-2/manufacturer", "Logitech\n");
        // Interface entries contain ':', which Windows cannot create.
        #[cfg(unix)]
        t.file("sys/bus/usb/devices/1-2:1.0/idVendor", "046d\n");
        t.file("sys/bus/usb/devices/usb1/idVendor", "1d6b\n");
        t.file("sys/bus/usb/devices/usb1/idProduct", "0002\n");

        t.file(
            "sys/class/drm/card0/device/uevent",
            "DRIVER=nvidia\nPCI_ID=10DE:2204\nPCI_SLOT_NAME=0000:01:00.0\n",
        );
        t.file("sys/class/drm/card0-HDMI-A-1/status", "connected\n");
        t.file("sys/class/drm/card0-HDMI-A-1/edid", edid("DELL U2720Q"));
        t.file("sys/class/drm/card0-DP-1/status", "disconnected\n");
        t.file("sys/class/drm/version", "drm\n");

        t.file("sys/class/net/eth0/address", "aa:bb:cc:dd:ee:ff\n");
        t.file("sys/class/net/eth0/device/uevent", "DRIVER=e1000e\n");
        t.file("sys/class/net/lo/address", "00:00:00:00:00:00\n");
        t.file("sys/class/net/docker0/address", "02:42:ac:11:00:01\n");
        t.file("sys/class/net/veth1/address", "ca:fe:ba:be:00:01\n");

        t.file("sys/block/nvme0n1/size", "1953525168\n");
        t.file("sys/block/nvme0n1/device/model", "Samsung SSD 980\n");
        t.file("sys/block/nvme0n1/device/serial", "S64ANX0R\n");
        t.file("sys/block/loop0/size", "0\n");
        t.file("sys/block/zram0/size", "100\n");
        t.file("sys/block/dm-0/size", "100\n");
        t.file("sys/block/ram0/size", "100\n");

        t.file(
            "proc/meminfo",
            "MemTotal:       16384000 kB\nMemFree:  100 kB\n",
        );
        t
    }

    fn by_id<'a>(devices: &'a [DeviceInfo], id: &str) -> &'a DeviceInfo {
        devices
            .iter()
            .find(|d| d.id == id)
            .unwrap_or_else(|| panic!("{id} missing from {devices:?}"))
    }

    #[test]
    fn inventory_covers_every_class_and_excludes_virtual_devices() {
        let tree = populated();
        let devices = tree.inventory().scan().expect("scan");

        let mut ids: Vec<&str> = devices.iter().map(|d| d.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            [
                "disk:S64ANX0R",
                "gpu:0000:01:00.0",
                "monitor:HDMI-A-1:DELA0B1:01020304",
                "nic:aa:bb:cc:dd:ee:ff",
                "ram:total",
                "usb:046d:c52b:1-2",
            ]
        );

        let usb = by_id(&devices, "usb:046d:c52b:1-2");
        assert_eq!(usb.class, DeviceClass::Usb);
        assert_eq!(usb.name, "USB Receiver");
        assert_eq!(usb.details.as_deref(), Some("Logitech"));

        let gpu = by_id(&devices, "gpu:0000:01:00.0");
        assert_eq!(gpu.name, "GPU 10de:2204");
        assert_eq!(
            gpu.details.as_deref(),
            Some("driver nvidia, PCI 0000:01:00.0")
        );

        let monitor = by_id(&devices, "monitor:HDMI-A-1:DELA0B1:01020304");
        assert_eq!(monitor.name, "DELL U2720Q");

        let nic = by_id(&devices, "nic:aa:bb:cc:dd:ee:ff");
        assert_eq!(nic.name, "eth0");
        assert_eq!(
            nic.details.as_deref(),
            Some("aa:bb:cc:dd:ee:ff, driver e1000e")
        );

        let disk = by_id(&devices, "disk:S64ANX0R");
        assert_eq!(disk.name, "Samsung SSD 980");
        assert_eq!(disk.details.as_deref(), Some("931.5 GiB"));

        let ram = by_id(&devices, "ram:total");
        assert_eq!(ram.details.as_deref(), Some("16000 MiB"));
    }

    #[test]
    fn missing_subsystems_are_empty_but_missing_sys_is_an_error() {
        let tree = Tree::new();
        tree.file("sys/.keep", "");
        assert!(tree.inventory().scan().expect("empty sys").is_empty());

        let bare = Tree::new();
        assert!(bare.inventory().scan().is_err());
    }

    #[test]
    fn disk_without_serial_falls_back_to_name_and_monitor_without_edid_to_connector() {
        let t = Tree::new();
        t.file("sys/block/sda/size", "2048\n");
        t.file("sys/class/drm/card1-eDP-1/status", "connected\n");
        let devices = t.inventory().scan().expect("scan");
        assert_eq!(by_id(&devices, "disk:sda").name, "sda");
        assert_eq!(by_id(&devices, "monitor:eDP-1").name, "eDP-1");
    }

    #[test]
    fn edid_rejects_short_or_headerless_blocks() {
        assert!(Edid::parse(&[0; 64]).is_none());
        assert!(Edid::parse(&[0; 128]).is_none());
        let parsed = Edid::parse(&edid("Panel")).expect("edid");
        assert_eq!(parsed.manufacturer, "DEL");
        assert_eq!(parsed.name.as_deref(), Some("Panel"));
    }

    #[test]
    fn name_helpers() {
        assert!(is_card("card0"));
        assert!(!is_card("card0-HDMI-A-1"));
        assert!(!is_card("version"));
        assert_eq!(connector_of("card0-HDMI-A-1"), Some("HDMI-A-1"));
        assert_eq!(connector_of("card0"), None);
        assert_eq!(mem_total_kib("MemTotal:  42 kB\n"), Some(42));
        assert_eq!(mem_total_kib("MemFree: 1 kB\n"), None);
    }
}
