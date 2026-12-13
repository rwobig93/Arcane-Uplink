//! Pure parser for `/proc/self/mountinfo` and the file system classes the
//! Storage tab keeps.

/// Loop devices back disk images (snaps, ISO files mounted by the user).
pub const LOOP_MAJOR: u32 = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    pub mount_id: u32,
    pub parent_id: u32,
    pub major: u32,
    pub minor: u32,
    /// The subtree of the file system this mount shows (btrfs subvolume,
    /// bind mount source directory).
    pub root: String,
    pub mount_point: String,
    pub read_only: bool,
    pub fs_type: String,
    pub source: String,
}

impl MountEntry {
    /// `36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw`
    pub fn parse(line: &str) -> Option<Self> {
        let (left, right) = line.split_once(" - ")?;
        let mut left = left.split(' ');
        let mount_id = left.next()?.parse().ok()?;
        let parent_id = left.next()?.parse().ok()?;
        let (major, minor) = left.next()?.split_once(':')?;
        let root = unescape_mount_field(left.next()?);
        let mount_point = unescape_mount_field(left.next()?);
        let options = left.next()?;
        let mut right = right.split(' ');
        let fs_type = right.next()?.to_string();
        let source = unescape_mount_field(right.next().unwrap_or("none"));
        Some(Self {
            mount_id,
            parent_id,
            major: major.parse().ok()?,
            minor: minor.parse().ok()?,
            root,
            mount_point,
            read_only: options.split(',').any(|option| option == "ro"),
            fs_type,
            source,
        })
    }

    pub fn parse_all(text: &str) -> Vec<Self> {
        text.lines().filter_map(Self::parse).collect()
    }
}

/// Decodes the octal escapes the kernel writes for space, tab, newline and
/// backslash (`\040`, `\011`, `\012`, `\134`).
pub fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let digit = |at: usize| u32::from(bytes[at] - b'0');
            let value = digit(i + 1) * 64 + digit(i + 2) * 8 + digit(i + 3);
            if let Ok(byte) = u8::try_from(value) {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsClass {
    Local,
    Network,
    Optical,
}

/// The class of a file system worth listing, or `None` for pseudo, image
/// and overlay file systems (`proc`, `tmpfs`, `overlay`, `squashfs` ...).
pub fn classify(fs_type: &str) -> Option<FsClass> {
    match fs_type {
        "ext2" | "ext3" | "ext4" | "xfs" | "btrfs" | "f2fs" | "vfat" | "exfat" | "ntfs"
        | "ntfs3" | "fuseblk" | "zfs" | "bcachefs" | "jfs" | "reiserfs" => Some(FsClass::Local),
        "nfs" | "nfs4" | "cifs" | "smb3" | "fuse.sshfs" | "9p" | "ceph" | "glusterfs"
        | "fuse.glusterfs" => Some(FsClass::Network),
        "iso9660" | "udf" => Some(FsClass::Optical),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_with_optional_fields_parses() {
        let line = "36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 shared:2 - ext3 /dev/root rw,errors=continue";
        let entry = MountEntry::parse(line).unwrap();
        assert_eq!(
            (entry.mount_id, entry.parent_id, entry.major, entry.minor),
            (36, 35, 98, 0)
        );
        assert_eq!(
            (entry.root.as_str(), entry.mount_point.as_str()),
            ("/mnt1", "/mnt2")
        );
        assert_eq!(
            (entry.fs_type.as_str(), entry.source.as_str()),
            ("ext3", "/dev/root")
        );
        assert!(!entry.read_only);
        assert!(MountEntry::parse("garbage").is_none());
    }

    #[test]
    fn escapes_decode() {
        assert_eq!(unescape_mount_field("/media/My\\040Disk"), "/media/My Disk");
        assert_eq!(unescape_mount_field("a\\134b\\011c"), "a\\b\tc");
        assert_eq!(unescape_mount_field("trailing\\04"), "trailing\\04");
    }

    #[test]
    fn classes() {
        assert_eq!(classify("btrfs"), Some(FsClass::Local));
        assert_eq!(classify("nfs4"), Some(FsClass::Network));
        assert_eq!(classify("squashfs"), None);
        assert_eq!(classify("overlay"), None);
        assert_eq!(classify("tmpfs"), None);
    }
}
