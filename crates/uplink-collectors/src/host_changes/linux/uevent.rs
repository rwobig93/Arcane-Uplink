//! Kernel uevent messages: parsing and the decision whether one is worth a
//! rescan. The socket that delivers them lives in `netlink`.

/// A kernel uevent datagram: `action@devpath` followed by NUL-separated
/// `KEY=VALUE` pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uevent {
    pub action: String,
    pub devpath: String,
    pub subsystem: String,
}

/// Subsystems whose events can change the inventory.
const WATCHED_SUBSYSTEMS: &[&str] = &["usb", "drm", "net", "block", "memory"];

impl Uevent {
    /// `None` for anything that is not a kernel uevent: the udev
    /// re-broadcast envelope (`libudev` header), or a message missing its
    /// action, devpath or subsystem.
    pub fn parse(datagram: &[u8]) -> Option<Self> {
        if datagram.starts_with(b"libudev\0") {
            return None;
        }
        let mut parts = datagram.split(|&b| b == 0);
        let header = std::str::from_utf8(parts.next()?).ok()?;
        if !header.contains('@') {
            return None;
        }
        let (mut action, mut devpath, mut subsystem) = (None, None, None);
        for part in parts {
            let Ok(pair) = std::str::from_utf8(part) else {
                continue;
            };
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            match key {
                "ACTION" => action = Some(value),
                "DEVPATH" => devpath = Some(value),
                "SUBSYSTEM" => subsystem = Some(value),
                _ => {}
            }
        }
        Some(Self {
            action: action?.to_owned(),
            devpath: devpath?.to_owned(),
            subsystem: subsystem?.to_owned(),
        })
    }

    /// Whether the event can alter the device inventory. Virtual devices
    /// (veth, bridges, loop and zram disks) churn constantly and are never
    /// inventoried, so they do not trigger a scan.
    pub fn warrants_rescan(&self) -> bool {
        matches!(
            self.action.as_str(),
            "add" | "remove" | "change" | "online" | "offline"
        ) && WATCHED_SUBSYSTEMS.contains(&self.subsystem.as_str())
            && !self.devpath.starts_with("/devices/virtual/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(bytes: &[u8]) -> Option<Uevent> {
        Uevent::parse(bytes)
    }

    #[test]
    fn parses_usb_add_and_remove() {
        let add = parse(include_bytes!(
            "../../../tests/fixtures/host_changes/linux/usb_add.uevent"
        ))
        .expect("add");
        assert_eq!(add.action, "add");
        assert_eq!(add.subsystem, "usb");
        assert_eq!(add.devpath, "/devices/pci0000:00/0000:00:14.0/usb1/1-2");
        assert!(add.warrants_rescan());

        let remove = parse(include_bytes!(
            "../../../tests/fixtures/host_changes/linux/usb_remove.uevent"
        ))
        .expect("remove");
        assert_eq!(remove.action, "remove");
        assert!(remove.warrants_rescan());
    }

    #[test]
    fn drm_change_and_physical_block_add_rescan() {
        let drm = parse(include_bytes!(
            "../../../tests/fixtures/host_changes/linux/drm_change.uevent"
        ))
        .expect("drm");
        assert_eq!(
            (drm.action.as_str(), drm.subsystem.as_str()),
            ("change", "drm")
        );
        assert!(drm.warrants_rescan());

        let block = parse(include_bytes!(
            "../../../tests/fixtures/host_changes/linux/block_add.uevent"
        ))
        .expect("block");
        assert!(block.warrants_rescan());
    }

    #[test]
    fn virtual_devices_and_other_subsystems_are_ignored() {
        for bytes in [
            &include_bytes!("../../../tests/fixtures/host_changes/linux/net_virtual_add.uevent")[..],
            &include_bytes!("../../../tests/fixtures/host_changes/linux/block_loop_add.uevent")[..],
            &include_bytes!("../../../tests/fixtures/host_changes/linux/cpu_add.uevent")[..],
        ] {
            let event = parse(bytes).expect("kernel message parses");
            assert!(!event.warrants_rescan(), "{event:?}");
        }
    }

    #[test]
    fn udev_envelope_and_garbage_are_rejected() {
        assert!(parse(include_bytes!(
            "../../../tests/fixtures/host_changes/linux/udev_envelope.uevent"
        ))
        .is_none());
        assert!(parse(b"").is_none());
        assert!(parse(b"no header here\0ACTION=add\0").is_none());
        assert!(parse(b"add@/devices/x\0ACTION=add\0").is_none());
    }
}
