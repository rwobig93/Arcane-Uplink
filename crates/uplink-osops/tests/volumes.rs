//! Mount grouping over recorded `/proc/self/mountinfo` files.

use std::path::Path;

use uplink_osops::volumes::{group_mounts, MountEntry, MountFacts, Volume, VolumeKind};

struct Facts;

impl MountFacts for Facts {
    fn is_removable(&self, major: u32, minor: u32) -> bool {
        (major, minor) == (8, 17)
    }

    fn uuid(&self, source: &str) -> Option<String> {
        (source == "/dev/nvme0n1p3").then(|| "0b1f-btrfs".to_string())
    }

    fn label(&self, _source: &str) -> Option<String> {
        None
    }
}

fn volumes(fixture: &str) -> Vec<Volume> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mountinfo")
        .join(fixture);
    let text = std::fs::read_to_string(path).expect("fixture");
    group_mounts(&MountEntry::parse_all(&text), &Facts)
}

fn find<'a>(volumes: &'a [Volume], primary: &str) -> &'a Volume {
    volumes
        .iter()
        .find(|v| v.primary_path() == Some(primary))
        .unwrap_or_else(|| panic!("no volume at {primary}: {volumes:#?}"))
}

#[test]
fn btrfs_subvolumes_form_one_volume_with_a_scan_root_each() {
    let list = volumes("fedora-btrfs.txt");
    let btrfs = find(&list, "/");
    assert_eq!(btrfs.mount_paths, ["/", "/home", "/mnt/home-bind"]);
    assert_eq!(btrfs.scan_roots(), ["/", "/home"]);
    assert_eq!(btrfs.id.0, "uuid:0b1f-btrfs");
    assert!(btrfs.is_system);
    assert_eq!(
        list.len(),
        2,
        "the overlay and proc mounts are dropped: {list:#?}"
    );
    assert!(!find(&list, "/boot").is_system);
}

#[test]
fn a_bind_mount_adds_no_volume_and_no_scan_root() {
    let list = volumes("ubuntu-ext4.txt");
    let root = find(&list, "/");
    assert_eq!(root.mount_paths, ["/", "/srv/home-bind"]);
    assert_eq!(root.scan_roots(), ["/"]);
    assert_eq!(root.id.0, "dev:259:2:/");
}

#[test]
fn snaps_overlays_and_pseudo_file_systems_are_dropped() {
    let list = volumes("ubuntu-ext4.txt");
    let mut paths: Vec<&str> = list.iter().filter_map(Volume::primary_path).collect();
    paths.sort_unstable();
    assert_eq!(paths, ["/", "/boot/efi", "/media/user/My Disk", "/mnt/nas"]);
}

#[test]
fn network_and_removable_kinds() {
    let list = volumes("ubuntu-ext4.txt");
    let nas = find(&list, "/mnt/nas");
    assert_eq!(nas.kind, VolumeKind::Network);
    assert_eq!(nas.id.0, "net:nas.local:/export");
    let disk = find(&list, "/media/user/My Disk");
    assert_eq!(disk.kind, VolumeKind::Removable);
    assert_eq!(disk.fs_type, "exfat");
    assert_eq!(find(&list, "/boot/efi").kind, VolumeKind::Fixed);
}
