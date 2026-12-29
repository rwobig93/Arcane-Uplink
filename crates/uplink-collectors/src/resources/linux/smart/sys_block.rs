//! Block devices as `/sys` describes them: which disks a volume lies on and
//! which of them can report their health. Reads only `/sys`, so it works in
//! the agent's service, which has no disk devices in its `/dev`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use uplink_proto::resources::SmartUnknownReason;

use crate::resources::linux::sampler::kernel_device_name;

/// Vendor or model text of disks a hypervisor or cloud provides.
const VIRTUAL_DISKS: [&str; 8] = [
    "QEMU",
    "VBOX",
    "VMWARE",
    "VIRTUAL",
    "MSFT",
    "MICROSOFT",
    "AMAZON",
    "NVME_CARD",
];

/// `proc_name` of SCSI drivers whose disks are arrays or sit behind one. A
/// status they return can describe the array instead of a disk.
const RAID_DRIVERS: [&str; 10] = [
    "megaraid_sas",
    "megaraid",
    "hpsa",
    "smartpqi",
    "aacraid",
    "arcmsr",
    "hptiop",
    "ips",
    "ipr",
    "stex",
];

#[derive(Debug, Clone)]
pub struct SysBlock {
    root: PathBuf,
}

impl SysBlock {
    /// `root` is `/sys` outside tests.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn device(&self, name: &str) -> PathBuf {
        self.root.join("class/block").join(name)
    }

    /// Kernel names of the disks that hold the volume mounted from `device`
    /// (`/dev/sda2`, `/dev/mapper/vg-root`). Empty when `/sys` does not know
    /// the device.
    pub fn disks_of(&self, device: &str) -> BTreeSet<String> {
        let mut disks = BTreeSet::new();
        if let Some(name) = self.kernel_name(device) {
            for member in self.btrfs_members(&name).unwrap_or(vec![name]) {
                self.collect_disks(&member, &mut disks);
            }
        }
        disks
    }

    fn kernel_name(&self, device: &str) -> Option<String> {
        let name = kernel_device_name(device)?;
        // The service's `/dev` has no mapper links to follow.
        if let Some(mapped) = name.strip_prefix("mapper/") {
            return names_in(&self.root.join("class/block"))
                .into_iter()
                .find(|dm| read(&self.device(dm).join("dm/name")) == mapped);
        }
        Some(name.replace('/', "!"))
    }

    /// Every device of the btrfs file system `name` belongs to; the mount
    /// table names only one of them.
    fn btrfs_members(&self, name: &str) -> Option<Vec<String>> {
        let btrfs = self.root.join("fs/btrfs");
        names_in(&btrfs)
            .into_iter()
            .map(|uuid| names_in(&btrfs.join(uuid).join("devices")))
            .find(|members| members.iter().any(|member| member == name))
    }

    fn collect_disks(&self, name: &str, disks: &mut BTreeSet<String>) {
        let device = self.device(name);
        if device.join("partition").exists() {
            // `/sys/class/block/sda2` links to `.../block/sda/sda2`.
            if let Some(disk) = device.canonicalize().ok().as_deref().and_then(parent_name) {
                self.collect_disks(&disk, disks);
            }
            return;
        }
        let below = names_in(&device.join("slaves"));
        for lower in &below {
            self.collect_disks(lower, disks);
        }
        if below.is_empty() && device.exists() {
            disks.insert(name.to_owned());
        }
    }

    /// The disks that can be asked for their health, with the `smartctl`
    /// device type of each.
    pub fn readable_disks(&self) -> Vec<(String, &'static str)> {
        names_in(&self.root.join("block"))
            .into_iter()
            // A path of an NVMe multipath disk, without a device node.
            .filter(|name| read(&self.device(name).join("hidden")) != "1")
            .filter_map(|name| self.device_type(&name).ok().map(|kind| (name, kind)))
            .collect()
    }

    /// The `smartctl` device type of `disk`, or why it is never asked. Naming
    /// the type keeps `smartctl` from probing, which can wake a disk.
    pub fn device_type(&self, disk: &str) -> Result<&'static str, SmartUnknownReason> {
        let device = self.device(disk);
        let vendor = read(&device.join("device/vendor"));
        let model = read(&device.join("device/model"));
        let identity = format!("{vendor} {model}").to_uppercase();
        if !device.join("device").exists()
            || disk.starts_with("vd")
            || disk.starts_with("xvd")
            || VIRTUAL_DISKS.iter().any(|name| identity.contains(name))
        {
            return Err(SmartUnknownReason::VirtualDisk);
        }
        if disk.starts_with("nvme") {
            return Ok("nvme");
        }
        if !disk.starts_with("sd") {
            return Err(SmartUnknownReason::Unsupported);
        }
        let path = device.canonicalize().unwrap_or(device);
        let above = |prefix: &str| {
            path.ancestors().find(|dir| {
                dir.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(prefix))
            })
        };
        if above("usb").is_some() {
            return Err(SmartUnknownReason::UsbBridge);
        }
        let driver = above("host").and_then(|host| {
            let name = host.file_name()?;
            Some(read(&host.join("scsi_host").join(name).join("proc_name")))
        });
        if driver.is_some_and(|driver| RAID_DRIVERS.contains(&driver.as_str())) {
            return Err(SmartUnknownReason::RaidController);
        }
        if vendor == "ATA" {
            Ok("sat")
        } else if above("end_device-").is_some() {
            Ok("scsi")
        } else {
            Err(SmartUnknownReason::Unsupported)
        }
    }

    /// The kernel stopped the disk itself, and opening it would start it.
    pub fn is_suspended(&self, disk: &str) -> bool {
        read(&self.device(disk).join("device/power/runtime_status")) == "suspended"
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

fn parent_name(path: &Path) -> Option<String> {
    Some(path.parent()?.file_name()?.to_str()?.to_owned())
}

#[cfg(test)]
pub(super) mod tests {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const AHCI: &str = "pci0000:00/0000:00:17.0/ata1/host0/target0:0:0/0:0:0:0";

    /// A `/sys` built from the parts [`SysBlock`] reads.
    pub(in crate::resources::linux) struct FakeSys {
        dir: PathBuf,
    }

    impl Drop for FakeSys {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl FakeSys {
        pub fn new() -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "uplink-sys-block-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            ));
            for sub in ["class/block", "block", "fs/btrfs"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            Self { dir }
        }

        pub fn sys(&self) -> SysBlock {
            SysBlock::new(self.root())
        }

        pub fn root(&self) -> PathBuf {
            self.dir.clone()
        }

        pub fn write(&self, path: &str, value: &str) {
            let path = self.dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("{value}\n")).unwrap();
        }

        fn link(&self, target: &str, link: &str) {
            let link = self.dir.join(link);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(self.dir.join(target), link).unwrap();
        }

        /// A whole device at `devices/<parent>/block/<name>`.
        fn block(&self, parent: &str, name: &str) {
            let path = format!("devices/{parent}/block/{name}");
            std::fs::create_dir_all(self.dir.join(&path)).unwrap();
            self.link(&path, &format!("class/block/{name}"));
            self.link(&path, &format!("block/{name}"));
        }

        pub fn disk(&self, parent: &str, name: &str, vendor: &str, model: &str) {
            self.block(parent, name);
            self.write(&format!("devices/{parent}/vendor"), vendor);
            self.write(&format!("devices/{parent}/model"), model);
            self.link(
                &format!("devices/{parent}"),
                &format!("devices/{parent}/block/{name}/device"),
            );
        }

        pub fn sata(&self, name: &str) {
            self.disk(&format!("{AHCI}/{name}"), name, "ATA", "ST4000VN008-2DR1");
        }

        pub fn partition(&self, disk: &str, name: &str) {
            let disk = std::fs::canonicalize(self.dir.join("class/block").join(disk));
            let path = disk.unwrap().join(name);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("partition"), "1\n").unwrap();
            symlink(path, self.dir.join("class/block").join(name)).unwrap();
        }

        pub fn mapped(&self, dm: &str, name: &str, below: &[&str]) {
            self.block("virtual", dm);
            self.write(&format!("devices/virtual/block/{dm}/dm/name"), name);
            for lower in below {
                self.link(
                    &format!("class/block/{lower}"),
                    &format!("devices/virtual/block/{dm}/slaves/{lower}"),
                );
            }
        }
    }

    fn disks(sys: &FakeSys, device: &str) -> Vec<String> {
        sys.sys().disks_of(device).into_iter().collect()
    }

    #[test]
    fn partitions_map_to_their_disk() {
        let sys = FakeSys::new();
        sys.sata("sda");
        sys.partition("sda", "sda2");
        sys.disk("pci0/nvme/nvme0", "nvme0n1", "", "Samsung SSD 990 PRO");
        sys.partition("nvme0n1", "nvme0n1p3");
        assert_eq!(disks(&sys, "/dev/sda2"), ["sda"]);
        assert_eq!(disks(&sys, "/dev/nvme0n1p3"), ["nvme0n1"]);
        assert_eq!(disks(&sys, "/dev/sda"), ["sda"]);
    }

    #[test]
    fn lvm_on_luks_maps_through_every_layer_to_all_disks() {
        let sys = FakeSys::new();
        for (disk, part) in [("sda", "sda3"), ("sdb", "sdb1")] {
            sys.sata(disk);
            sys.partition(disk, part);
        }
        sys.mapped("dm-0", "luks-1234", &["sda3"]);
        sys.mapped("dm-1", "fedora-root", &["dm-0", "sdb1"]);
        assert_eq!(disks(&sys, "/dev/mapper/fedora-root"), ["sda", "sdb"]);
        assert_eq!(disks(&sys, "/dev/mapper/luks-1234"), ["sda"]);
    }

    #[test]
    fn a_btrfs_volume_lists_every_member_disk() {
        let sys = FakeSys::new();
        for disk in ["sda", "sdb", "sdc"] {
            sys.sata(disk);
        }
        sys.partition("sda", "sda1");
        for member in ["sda1", "sdb"] {
            sys.link(
                &format!("class/block/{member}"),
                &format!("fs/btrfs/0ed1/devices/{member}"),
            );
        }
        assert_eq!(disks(&sys, "/dev/sda1"), ["sda", "sdb"]);
        assert_eq!(disks(&sys, "/dev/sdc"), ["sdc"]);
    }

    #[test]
    fn an_unknown_device_has_no_disk() {
        let sys = FakeSys::new();
        assert!(disks(&sys, "/dev/root").is_empty());
        assert!(disks(&sys, "/dev/mapper/gone").is_empty());
        assert!(disks(&sys, "").is_empty());
    }

    #[test]
    fn sata_sas_and_nvme_disks_are_asked_with_their_type() {
        let sys = FakeSys::new();
        sys.sata("sda");
        sys.disk(
            "pci0/host4/port-4:0/end_device-4:0/target4:0:0/4:0:0:0",
            "sdb",
            "SEAGATE",
            "ST1200MM0088",
        );
        sys.disk("pci0/nvme/nvme0", "nvme0n1", "", "Samsung SSD 990 PRO");
        sys.disk("pci0/nvme/nvme1", "nvme0c0n1", "", "Samsung SSD 990 PRO");
        sys.write("block/nvme0c0n1/hidden", "1");
        assert_eq!(
            sys.sys().readable_disks(),
            [
                ("nvme0n1".to_owned(), "nvme"),
                ("sda".to_owned(), "sat"),
                ("sdb".to_owned(), "scsi"),
            ]
        );
    }

    #[test]
    fn disks_without_a_health_of_their_own_are_never_asked() {
        use SmartUnknownReason::{RaidController, Unsupported, UsbBridge, VirtualDisk};
        let sys = FakeSys::new();
        sys.disk("vmbus/host1/target1", "sda", "Msft", "Virtual Disk");
        sys.disk(&format!("{AHCI}/vm"), "sdb", "ATA", "VBOX HARDDISK");
        sys.disk("pci0/virtio1", "vda", "", "");
        sys.disk(
            "pci0/nvme/nvme0",
            "nvme0n1",
            "",
            "Amazon Elastic Block Store",
        );
        sys.mapped("zram0", "", &[]);
        sys.disk("pci0/usb2/2-1/host6/6:0:0:0", "sdc", "ATA", "WDC WD40EZAZ");
        for (host, disk, driver) in [
            ("host7", "sdd", "megaraid_sas"),
            ("host8", "sde", "smartpqi"),
        ] {
            sys.write(
                &format!("devices/pci0/{host}/scsi_host/{host}/proc_name"),
                driver,
            );
            sys.disk(&format!("pci0/{host}/{disk}"), disk, "ATA", "ST4000NM");
        }
        sys.disk("pci0/host9/9:0:0:0", "sdf", "LIO-ORG", "iscsi");
        sys.disk("platform/mmc0", "mmcblk0", "", "");
        for (disk, reason) in [
            ("sda", VirtualDisk),
            ("sdb", VirtualDisk),
            ("vda", VirtualDisk),
            ("nvme0n1", VirtualDisk),
            ("zram0", VirtualDisk),
            ("sdc", UsbBridge),
            ("sdd", RaidController),
            ("sde", RaidController),
            ("sdf", Unsupported),
            ("mmcblk0", Unsupported),
        ] {
            assert_eq!(sys.sys().device_type(disk), Err(reason), "{disk}");
        }
        assert!(sys.sys().readable_disks().is_empty());
    }
}
