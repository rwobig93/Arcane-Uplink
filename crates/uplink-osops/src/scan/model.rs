//! The compact, arena-based scan model and its only constructor,
//! [`ScanTreeBuilder`], shared by the directory walker and the NTFS MFT
//! source so both produce the same [`ScanTree`].

use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::ffi::OsString;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// One unit of a native file name: UTF-16 on Windows, bytes elsewhere.
#[cfg(windows)]
pub type NameUnit = u16;
#[cfg(not(windows))]
pub type NameUnit = u8;

const NONE: u32 = u32::MAX;

/// Extensions longer than this are not tracked as a type.
pub const MAX_EXT_LEN: usize = 16;

/// Error messages kept per tree; the count keeps going past it.
pub const MAX_ERROR_MESSAGES: usize = 1_000;

macro_rules! flag_set {
    ($name:ident, $bits:ty, { $($(#[$doc:meta])* $flag:ident = $value:expr),* $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
        pub struct $name($bits);

        impl $name {
            $($(#[$doc])* pub const $flag: Self = Self($value);)*

            pub const fn empty() -> Self {
                Self(0)
            }

            pub const fn bits(self) -> $bits {
                self.0
            }

            pub const fn from_bits(bits: $bits) -> Self {
                Self(bits)
            }

            pub const fn contains(self, other: Self) -> bool {
                self.0 & other.0 == other.0
            }

            pub const fn intersects(self, other: Self) -> bool {
                self.0 & other.0 != 0
            }

            pub fn insert(&mut self, other: Self) {
                self.0 |= other.0;
            }

            pub fn remove(&mut self, other: Self) {
                self.0 &= !other.0;
            }

            pub const fn is_empty(self) -> bool {
                self.0 == 0
            }
        }

        impl std::ops::BitOr for $name {
            type Output = Self;
            fn bitor(self, rhs: Self) -> Self {
                Self(self.0 | rhs.0)
            }
        }

        impl std::ops::BitOrAssign for $name {
            fn bitor_assign(&mut self, rhs: Self) {
                self.0 |= rhs.0;
            }
        }
    };
}

flag_set!(DirFlags, u16, {
    /// Access was denied; the folder's contents are not counted.
    UNREADABLE = 1,
    /// Listing stopped partway; the totals are a lower bound.
    PARTIAL = 1 << 1,
    /// A cloud folder whose contents are not local; not descended so the
    /// sync provider does not download it.
    CLOUD_SKIPPED = 1 << 2,
    /// A symlink or junction; never followed.
    LINK_SKIPPED = 1 << 3,
    /// Another volume is mounted here; scanned as its own volume.
    MOUNT_SKIPPED = 1 << 4,
    /// A btrfs subvolume that is not separately mounted; snapshots may
    /// share data with other subvolumes.
    SUBVOLUME = 1 << 5,
    /// Listing failed for a reason other than access.
    ERROR = 1 << 6,
    /// The MFT source's "NTFS metadata" pseudo-folder.
    SYSTEM_METADATA = 1 << 7,
    /// The MFT source's "Unplaced files" pseudo-folder.
    UNPLACED = 1 << 8,
    /// Removed by `subtract` or replaced by `replace_subtree`.
    REMOVED = 1 << 15,
});

flag_set!(FileFlags, u8, {
    /// Content is not local (`RECALL_ON_DATA_ACCESS`).
    CLOUD = 1,
    SPARSE = 1 << 1,
    COMPRESSED = 1 << 2,
    /// Another name of the same file owns the bytes; this one counts 0.
    HARDLINKED = 1 << 3,
    HIDDEN = 1 << 4,
    SYSTEM = 1 << 5,
    /// Removed by `subtract`.
    REMOVED = 1 << 7,
});

/// Which size orders children and lists. Both are always collected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeMode {
    /// Bytes on disk.
    #[default]
    Allocated,
    /// File lengths.
    Logical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DirId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FileId(pub u32);

/// A folder or a notable file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeRef {
    Dir(DirId),
    File(FileId),
}

/// Where a name lives in the [`NameArena`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NameRef {
    start: u32,
    len: u16,
}

/// Every name in a tree, stored losslessly in native units.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameArena {
    units: Vec<NameUnit>,
}

impl NameArena {
    /// Stores `name`; names longer than `u16::MAX` units are cut (no file
    /// system allows them).
    pub fn push(&mut self, name: &[NameUnit]) -> NameRef {
        let len = name.len().min(usize::from(u16::MAX));
        let start = u32::try_from(self.units.len()).unwrap_or(u32::MAX);
        self.units.extend_from_slice(&name[..len]);
        NameRef {
            start,
            len: len as u16,
        }
    }

    pub fn get(&self, name: NameRef) -> &[NameUnit] {
        let start = name.start as usize;
        self.units
            .get(start..start + usize::from(name.len))
            .unwrap_or(&[])
    }

    pub fn memory_bytes(&self) -> usize {
        self.units.capacity() * std::mem::size_of::<NameUnit>()
    }
}

/// Native units of an OS string.
pub fn native_units(name: &std::ffi::OsStr) -> Vec<NameUnit> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        name.encode_wide().collect()
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes().to_vec()
    }
}

/// Native units of a UTF-16 name. Lossless on Windows; elsewhere unpaired
/// surrogates become U+FFFD (NTFS names are only read on Windows).
pub fn units_from_utf16(name: &[u16]) -> Vec<NameUnit> {
    #[cfg(windows)]
    {
        name.to_vec()
    }
    #[cfg(not(windows))]
    {
        String::from_utf16_lossy(name).into_bytes()
    }
}

/// Native units of a UTF-8 name.
pub fn units_from_str(name: &str) -> Vec<NameUnit> {
    native_units(std::ffi::OsStr::new(name))
}

pub fn units_to_os(units: &[NameUnit]) -> OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(units)
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(units.to_vec())
    }
}

/// Display text; invalid sequences become U+FFFD.
pub fn units_display(units: &[NameUnit]) -> String {
    #[cfg(windows)]
    {
        String::from_utf16_lossy(units)
    }
    #[cfg(not(windows))]
    {
        String::from_utf8_lossy(units).into_owned()
    }
}

/// `None` when the name is not valid Unicode.
pub fn units_to_utf8(units: &[NameUnit]) -> Option<String> {
    #[cfg(windows)]
    {
        String::from_utf16(units).ok()
    }
    #[cfg(not(windows))]
    {
        String::from_utf8(units.to_vec()).ok()
    }
}

/// Lowercase extension of a name, `None` for no extension, a leading-dot
/// name or an extension longer than [`MAX_EXT_LEN`].
pub fn extension_of(name: &[NameUnit]) -> Option<String> {
    let dot = name
        .iter()
        .rposition(|&unit| unit == NameUnit::from(b'.'))?;
    if dot == 0 {
        return None;
    }
    let ext = &name[dot + 1..];
    if ext.is_empty() || ext.len() > MAX_EXT_LEN {
        return None;
    }
    let text = units_to_utf8(ext)?;
    Some(text.to_lowercase())
}

/// A folder; sizes and counts are subtree totals once the tree is built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirNode {
    pub(crate) parent: u32,
    pub(crate) name: NameRef,
    pub(crate) first_child: u32,
    pub(crate) next_sibling: u32,
    pub alloc: u64,
    pub logical: u64,
    pub files: u32,
    pub dirs: u32,
    pub flags: DirFlags,
}

impl DirNode {
    pub fn parent(&self) -> Option<DirId> {
        (self.parent != NONE).then_some(DirId(self.parent))
    }

    pub fn size(&self, mode: SizeMode) -> u64 {
        match mode {
            SizeMode::Allocated => self.alloc,
            SizeMode::Logical => self.logical,
        }
    }
}

/// A file large enough to keep by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileNode {
    pub(crate) dir: u32,
    pub(crate) name: NameRef,
    pub alloc: u64,
    pub logical: u64,
    pub(crate) ext: u16,
    pub flags: FileFlags,
}

impl FileNode {
    pub fn dir(&self) -> DirId {
        DirId(self.dir)
    }

    pub fn size(&self, mode: SizeMode) -> u64 {
        match mode {
            SizeMode::Allocated => self.alloc,
            SizeMode::Logical => self.logical,
        }
    }
}

/// Count and bytes of one file type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtStat {
    /// Lowercase extension; empty for files without one.
    pub ext: String,
    pub count: u64,
    pub alloc: u64,
    pub logical: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ExtCounts {
    count: u64,
    alloc: u64,
    logical: u64,
}

/// Interned extensions with whole-tree counts. Id 0 is "no extension" and
/// also absorbs types past the `u16` id space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ExtTable {
    names: Vec<String>,
    counts: Vec<ExtCounts>,
    #[serde(skip)]
    index: HashMap<String, u16>,
}

impl Default for ExtTable {
    fn default() -> Self {
        Self {
            names: vec![String::new()],
            counts: vec![ExtCounts::default()],
            index: HashMap::new(),
        }
    }
}

impl ExtTable {
    fn intern(&mut self, ext: Option<String>) -> u16 {
        let Some(ext) = ext else { return 0 };
        if let Some(&id) = self.index.get(&ext) {
            return id;
        }
        let Ok(id) = u16::try_from(self.names.len()) else {
            return 0;
        };
        if id == u16::MAX {
            return 0;
        }
        self.index.insert(ext.clone(), id);
        self.names.push(ext);
        self.counts.push(ExtCounts::default());
        id
    }

    fn add(&mut self, id: u16, alloc: u64, logical: u64) {
        if let Some(counts) = self.counts.get_mut(usize::from(id)) {
            counts.count += 1;
            counts.alloc += alloc;
            counts.logical += logical;
        }
    }

    fn sub(&mut self, id: u16, alloc: u64, logical: u64) {
        if let Some(counts) = self.counts.get_mut(usize::from(id)) {
            counts.count = counts.count.saturating_sub(1);
            counts.alloc = counts.alloc.saturating_sub(alloc);
            counts.logical = counts.logical.saturating_sub(logical);
        }
    }

    fn rebuild_index(&mut self) {
        self.index = self
            .names
            .iter()
            .enumerate()
            .skip(1)
            .map(|(id, name)| (name.clone(), id as u16))
            .collect();
    }

    fn memory_bytes(&self) -> usize {
        self.names.capacity() * std::mem::size_of::<String>()
            + self.names.iter().map(String::capacity).sum::<usize>()
            + self.counts.capacity() * std::mem::size_of::<ExtCounts>()
            + self.index.capacity() * (std::mem::size_of::<(String, u16)>() + 1)
    }
}

/// One scanned root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootInfo {
    pub dir: DirId,
    pub volume_id: String,
}

/// A listing failure kept for the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanFailure {
    pub dir: DirId,
    pub message: String,
}

/// Whole-tree totals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub alloc: u64,
    pub logical: u64,
    pub files: u64,
    pub dirs: u64,
}

/// A finished scan: folders with subtree totals, the notable files, file
/// type statistics and what could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanTree {
    dirs: Vec<DirNode>,
    /// Sorted by `dir`, so the files of one folder are contiguous.
    files: Vec<FileNode>,
    names: NameArena,
    exts: ExtTable,
    roots: Vec<RootInfo>,
    size_mode: SizeMode,
    failures: Vec<ScanFailure>,
    failure_count: u64,
    notable_min: u64,
}

impl ScanTree {
    pub fn root_ids(&self) -> Vec<DirId> {
        self.roots.iter().map(|root| root.dir).collect()
    }

    pub fn roots(&self) -> &[RootInfo] {
        &self.roots
    }

    pub fn dir_count(&self) -> usize {
        self.dirs.len()
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn node(&self, id: DirId) -> &DirNode {
        &self.dirs[id.0 as usize]
    }

    pub fn file(&self, id: FileId) -> &FileNode {
        &self.files[id.0 as usize]
    }

    pub fn contains(&self, id: DirId) -> bool {
        self.dirs
            .get(id.0 as usize)
            .is_some_and(|node| !node.flags.contains(DirFlags::REMOVED))
    }

    pub fn size_mode(&self) -> SizeMode {
        self.size_mode
    }

    pub fn set_size_mode(&mut self, mode: SizeMode) {
        self.size_mode = mode;
    }

    /// The smallest file size still kept by name.
    pub fn notable_min(&self) -> u64 {
        self.notable_min
    }

    pub fn name(&self, id: DirId) -> &[NameUnit] {
        self.names.get(self.node(id).name)
    }

    pub fn file_name(&self, id: FileId) -> &[NameUnit] {
        self.names.get(self.file(id).name)
    }

    /// Lossy, for display only.
    pub fn display_name(&self, id: DirId) -> String {
        units_display(self.name(id))
    }

    pub fn file_display_name(&self, id: FileId) -> String {
        units_display(self.file_name(id))
    }

    /// The exact path of a folder. Pseudo-folders return a path that does
    /// not exist on disk; check their flags first.
    pub fn path(&self, id: DirId) -> PathBuf {
        let mut chain = Vec::new();
        let mut current = id.0;
        while current != NONE {
            chain.push(current);
            current = self.dirs[current as usize].parent;
        }
        let mut path = PathBuf::new();
        for index in chain.into_iter().rev() {
            path.push(units_to_os(self.names.get(self.dirs[index as usize].name)));
        }
        path
    }

    pub fn file_path(&self, id: FileId) -> PathBuf {
        let file = self.file(id);
        let mut path = self.path(DirId(file.dir));
        path.push(units_to_os(self.names.get(file.name)));
        path
    }

    /// `None` when any component is not valid Unicode, so callers can
    /// refuse actions they could not express.
    pub fn utf8_path(&self, id: DirId) -> Option<String> {
        let mut current = id.0;
        while current != NONE {
            let node = &self.dirs[current as usize];
            units_to_utf8(self.names.get(node.name))?;
            current = node.parent;
        }
        self.path(id).to_str().map(str::to_string)
    }

    pub fn utf8_file_path(&self, id: FileId) -> Option<String> {
        let file = self.file(id);
        units_to_utf8(self.names.get(file.name))?;
        self.utf8_path(DirId(file.dir))?;
        self.file_path(id).to_str().map(str::to_string)
    }

    /// Children of a folder, largest first by the active size mode, then
    /// by name.
    pub fn children(&self, id: DirId) -> Vec<DirId> {
        let mut children = self.raw_children(id.0);
        let mode = self.size_mode;
        children.sort_by(|a, b| {
            let (na, nb) = (&self.dirs[a.0 as usize], &self.dirs[b.0 as usize]);
            nb.size(mode)
                .cmp(&na.size(mode))
                .then_with(|| self.names.get(na.name).cmp(self.names.get(nb.name)))
        });
        children
    }

    fn raw_children(&self, id: u32) -> Vec<DirId> {
        let mut children = Vec::new();
        let mut child = self.dirs[id as usize].first_child;
        while child != NONE {
            let node = &self.dirs[child as usize];
            if !node.flags.contains(DirFlags::REMOVED) {
                children.push(DirId(child));
            }
            child = node.next_sibling;
        }
        children
    }

    /// Notable files directly in a folder, largest first.
    pub fn files_in(&self, id: DirId) -> Vec<FileId> {
        let start = self.files.partition_point(|file| file.dir < id.0);
        let end = self.files.partition_point(|file| file.dir <= id.0);
        let mut ids: Vec<FileId> = (start..end)
            .filter(|&index| !self.files[index].flags.contains(FileFlags::REMOVED))
            .map(|index| FileId(index as u32))
            .collect();
        let mode = self.size_mode;
        ids.sort_by_key(|id| std::cmp::Reverse(self.file(*id).size(mode)));
        ids
    }

    /// Marks every live folder in the subtree (or the whole tree).
    fn subtree_mask(&self, under: Option<DirId>) -> Vec<bool> {
        let mut mask = vec![false; self.dirs.len()];
        let starts: Vec<u32> = match under {
            Some(id) => vec![id.0],
            None => self.roots.iter().map(|root| root.dir.0).collect(),
        };
        let mut stack = starts;
        while let Some(index) = stack.pop() {
            let node = &self.dirs[index as usize];
            if node.flags.contains(DirFlags::REMOVED) {
                continue;
            }
            mask[index as usize] = true;
            let mut child = node.first_child;
            while child != NONE {
                stack.push(child);
                child = self.dirs[child as usize].next_sibling;
            }
        }
        mask
    }

    /// The `n` largest folders strictly below `under` (or below the roots).
    pub fn largest_dirs(&self, n: usize, under: Option<DirId>) -> Vec<DirId> {
        let mask = self.subtree_mask(under);
        let excluded: Vec<u32> = match under {
            Some(id) => vec![id.0],
            None => self.roots.iter().map(|root| root.dir.0).collect(),
        };
        let mode = self.size_mode;
        top_n(
            n,
            (0..self.dirs.len())
                .filter(|&index| mask[index] && !excluded.contains(&(index as u32)))
                .map(|index| (self.dirs[index].size(mode), DirId(index as u32))),
        )
    }

    /// The `n` largest notable files in the subtree (or the whole tree).
    pub fn largest_files(&self, n: usize, under: Option<DirId>) -> Vec<FileId> {
        let mask = under.map(|id| self.subtree_mask(Some(id)));
        let mode = self.size_mode;
        top_n(
            n,
            self.files
                .iter()
                .enumerate()
                .filter(|(_, file)| {
                    !file.flags.contains(FileFlags::REMOVED)
                        && mask.as_ref().is_none_or(|mask| mask[file.dir as usize])
                })
                .map(|(index, file)| (file.size(mode), FileId(index as u32))),
        )
    }

    /// File types, largest first by the active size mode. The whole tree
    /// counts every file; a subtree counts only its notable files, and
    /// after `subtract` or `replace_subtree` the small-file part of the
    /// whole-tree counts reflects the original scan.
    pub fn ext_stats(&self, under: Option<DirId>) -> Vec<ExtStat> {
        let mut stats: Vec<ExtStat> = match under {
            None => self
                .exts
                .names
                .iter()
                .zip(&self.exts.counts)
                .filter(|(_, counts)| counts.count > 0)
                .map(|(ext, counts)| ExtStat {
                    ext: ext.clone(),
                    count: counts.count,
                    alloc: counts.alloc,
                    logical: counts.logical,
                })
                .collect(),
            Some(id) => {
                let mask = self.subtree_mask(Some(id));
                let mut counts: BTreeMap<u16, ExtCounts> = BTreeMap::new();
                for file in &self.files {
                    if file.flags.contains(FileFlags::REMOVED) || !mask[file.dir as usize] {
                        continue;
                    }
                    let entry = counts.entry(file.ext).or_default();
                    entry.count += 1;
                    entry.alloc += file.alloc;
                    entry.logical += file.logical;
                }
                counts
                    .into_iter()
                    .map(|(ext, counts)| ExtStat {
                        ext: self.exts.names[usize::from(ext)].clone(),
                        count: counts.count,
                        alloc: counts.alloc,
                        logical: counts.logical,
                    })
                    .collect()
            }
        };
        let mode = self.size_mode;
        stats.sort_by(|a, b| {
            let (sa, sb) = match mode {
                SizeMode::Allocated => (a.alloc, b.alloc),
                SizeMode::Logical => (a.logical, b.logical),
            };
            sb.cmp(&sa).then_with(|| a.ext.cmp(&b.ext))
        });
        stats
    }

    /// The extension of a notable file (empty when none).
    pub fn file_ext(&self, id: FileId) -> &str {
        &self.exts.names[usize::from(self.file(id).ext)]
    }

    /// Up to `n` unreadable folders, shallowest first, then by path.
    pub fn unreadable(&self, n: usize) -> Vec<DirId> {
        let mask = self.subtree_mask(None);
        let mut found: Vec<(usize, String, DirId)> = self
            .dirs
            .iter()
            .enumerate()
            .filter(|(index, node)| mask[*index] && node.flags.contains(DirFlags::UNREADABLE))
            .map(|(index, _)| {
                let id = DirId(index as u32);
                (
                    self.depth(id),
                    self.path(id).to_string_lossy().into_owned(),
                    id,
                )
            })
            .collect();
        found.sort();
        found.into_iter().take(n).map(|(_, _, id)| id).collect()
    }

    /// Unreadable folders in the whole tree.
    pub fn unreadable_count(&self) -> usize {
        let mask = self.subtree_mask(None);
        self.dirs
            .iter()
            .enumerate()
            .filter(|(index, node)| mask[*index] && node.flags.contains(DirFlags::UNREADABLE))
            .count()
    }

    fn depth(&self, id: DirId) -> usize {
        let mut depth = 0;
        let mut current = self.dirs[id.0 as usize].parent;
        while current != NONE {
            depth += 1;
            current = self.dirs[current as usize].parent;
        }
        depth
    }

    /// Listing failures other than access denied (first
    /// [`MAX_ERROR_MESSAGES`]) and how many there were in total.
    pub fn failures(&self) -> (&[ScanFailure], u64) {
        (&self.failures, self.failure_count)
    }

    pub fn totals(&self) -> Totals {
        let mut totals = Totals::default();
        for root in &self.roots {
            let node = &self.dirs[root.dir.0 as usize];
            totals.alloc += node.alloc;
            totals.logical += node.logical;
            totals.files += u64::from(node.files);
            totals.dirs += u64::from(node.dirs) + 1;
        }
        totals
    }

    /// Removes a folder or file after it was deleted and fixes every
    /// ancestor's totals. Removing a root clears it but keeps the node.
    pub fn subtract(&mut self, target: NodeRef) {
        match target {
            NodeRef::File(id) => {
                let Some(file) = self.files.get(id.0 as usize).copied() else {
                    return;
                };
                if file.flags.contains(FileFlags::REMOVED) {
                    return;
                }
                self.files[id.0 as usize].flags.insert(FileFlags::REMOVED);
                self.exts.sub(file.ext, file.alloc, file.logical);
                self.adjust_ancestors(file.dir, file.alloc, file.logical, 1, 0);
            }
            NodeRef::Dir(id) => {
                if !self.contains(id) {
                    return;
                }
                let node = self.dirs[id.0 as usize];
                let mask = self.subtree_mask(Some(id));
                self.remove_files_where(|dir| mask[dir as usize]);
                for (index, inside) in mask.iter().enumerate() {
                    if *inside && index != id.0 as usize {
                        self.dirs[index].flags.insert(DirFlags::REMOVED);
                    }
                }
                if node.parent == NONE {
                    let root = &mut self.dirs[id.0 as usize];
                    root.alloc = 0;
                    root.logical = 0;
                    root.files = 0;
                    root.dirs = 0;
                    root.first_child = NONE;
                    return;
                }
                self.dirs[id.0 as usize].flags.insert(DirFlags::REMOVED);
                self.unlink(id.0);
                self.adjust_ancestors(
                    node.parent,
                    node.alloc,
                    node.logical,
                    node.files,
                    node.dirs + 1,
                );
            }
        }
    }

    fn remove_files_where(&mut self, inside: impl Fn(u32) -> bool) {
        for file in &mut self.files {
            if !file.flags.contains(FileFlags::REMOVED) && inside(file.dir) {
                file.flags.insert(FileFlags::REMOVED);
                self.exts.sub(file.ext, file.alloc, file.logical);
            }
        }
    }

    fn unlink(&mut self, id: u32) {
        let parent = self.dirs[id as usize].parent;
        if parent == NONE {
            return;
        }
        let next = self.dirs[id as usize].next_sibling;
        if self.dirs[parent as usize].first_child == id {
            self.dirs[parent as usize].first_child = next;
            return;
        }
        let mut child = self.dirs[parent as usize].first_child;
        while child != NONE {
            if self.dirs[child as usize].next_sibling == id {
                self.dirs[child as usize].next_sibling = next;
                return;
            }
            child = self.dirs[child as usize].next_sibling;
        }
    }

    fn adjust_ancestors(&mut self, from: u32, alloc: u64, logical: u64, files: u32, dirs: u32) {
        let mut current = from;
        while current != NONE {
            let node = &mut self.dirs[current as usize];
            node.alloc = node.alloc.saturating_sub(alloc);
            node.logical = node.logical.saturating_sub(logical);
            node.files = node.files.saturating_sub(files);
            node.dirs = node.dirs.saturating_sub(dirs);
            current = node.parent;
        }
    }

    fn grow_ancestors(&mut self, from: u32, alloc: u64, logical: u64, files: u32, dirs: u32) {
        let mut current = from;
        while current != NONE {
            let node = &mut self.dirs[current as usize];
            node.alloc += alloc;
            node.logical += logical;
            node.files += files;
            node.dirs += dirs;
            current = node.parent;
        }
    }

    /// Replaces a folder's contents with a rescan rooted at that folder
    /// (`other` must have exactly one root). The folder keeps its id and
    /// name; ids of other folders are unchanged; file ids are renumbered.
    pub fn replace_subtree(&mut self, id: DirId, other: ScanTree) -> Result<(), ReplaceError> {
        if !self.contains(id) {
            return Err(ReplaceError::UnknownNode);
        }
        let [other_root] = other.roots.as_slice() else {
            return Err(ReplaceError::NotOneRoot);
        };
        let other_root = other_root.dir.0;
        let old = self.dirs[id.0 as usize];

        let mask = self.subtree_mask(Some(id));
        self.remove_files_where(|dir| mask[dir as usize]);
        for (index, inside) in mask.iter().enumerate() {
            if *inside && index != id.0 as usize {
                self.dirs[index].flags.insert(DirFlags::REMOVED);
            }
        }

        let mut map = vec![NONE; other.dirs.len()];
        map[other_root as usize] = id.0;
        let replacement = other.dirs[other_root as usize];
        {
            let node = &mut self.dirs[id.0 as usize];
            node.first_child = NONE;
            node.alloc = replacement.alloc;
            node.logical = replacement.logical;
            node.files = replacement.files;
            node.dirs = replacement.dirs;
            node.flags = replacement.flags;
        }
        // Parents precede children in every arena, so one forward pass
        // maps each parent before its children.
        for (index, node) in other.dirs.iter().enumerate() {
            if index as u32 == other_root || node.flags.contains(DirFlags::REMOVED) {
                continue;
            }
            let parent = match node.parent {
                NONE => continue,
                parent => map[parent as usize],
            };
            if parent == NONE {
                continue;
            }
            let new_id = self.dirs.len() as u32;
            let name = self.names.push(other.names.get(node.name));
            self.dirs.push(DirNode {
                parent,
                name,
                first_child: NONE,
                next_sibling: self.dirs[parent as usize].first_child,
                ..*node
            });
            self.dirs[parent as usize].first_child = new_id;
            map[index] = new_id;
        }
        for file in &other.files {
            let dir = map[file.dir as usize];
            if dir == NONE || file.flags.contains(FileFlags::REMOVED) {
                continue;
            }
            let ext = self.exts.intern(
                Some(other.exts.names[usize::from(file.ext)].clone()).filter(|e| !e.is_empty()),
            );
            self.exts.add(ext, file.alloc, file.logical);
            let name = self.names.push(other.names.get(file.name));
            self.files.push(FileNode {
                dir,
                name,
                ext,
                ..*file
            });
        }
        self.files
            .retain(|file| !file.flags.contains(FileFlags::REMOVED));
        self.files.sort_by_key(|file| file.dir);
        for failure in other.failures {
            let dir = map[failure.dir.0 as usize];
            if dir != NONE && self.failures.len() < MAX_ERROR_MESSAGES {
                self.failures.push(ScanFailure {
                    dir: DirId(dir),
                    message: failure.message,
                });
            }
        }
        self.failure_count += other.failure_count;

        if old.parent != NONE {
            self.adjust_ancestors(old.parent, old.alloc, old.logical, old.files, old.dirs);
            self.grow_ancestors(
                old.parent,
                replacement.alloc,
                replacement.logical,
                replacement.files,
                replacement.dirs,
            );
        }
        Ok(())
    }

    /// Bytes the tree holds on the heap plus its own size.
    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.dirs.capacity() * std::mem::size_of::<DirNode>()
            + self.files.capacity() * std::mem::size_of::<FileNode>()
            + self.names.memory_bytes()
            + self.exts.memory_bytes()
            + self.roots.capacity() * std::mem::size_of::<RootInfo>()
            + self
                .failures
                .iter()
                .map(|failure| failure.message.capacity() + std::mem::size_of::<ScanFailure>())
                .sum::<usize>()
    }

    /// Order-independent view for comparing trees built by different
    /// sources or in different orders.
    pub fn snapshot(&self) -> TreeSnapshot {
        let mask = self.subtree_mask(None);
        let dirs = (0..self.dirs.len())
            .filter(|&index| mask[index])
            .map(|index| {
                let node = &self.dirs[index];
                (
                    self.path(DirId(index as u32))
                        .to_string_lossy()
                        .into_owned(),
                    DirSnapshot {
                        alloc: node.alloc,
                        logical: node.logical,
                        files: node.files,
                        dirs: node.dirs,
                        flags: node.flags.bits(),
                    },
                )
            })
            .collect();
        let mut files: Vec<FileSnapshot> = (0..self.files.len())
            .filter(|&index| {
                let file = &self.files[index];
                !file.flags.contains(FileFlags::REMOVED) && mask[file.dir as usize]
            })
            .map(|index| {
                let id = FileId(index as u32);
                let file = self.file(id);
                FileSnapshot {
                    path: self.file_path(id).to_string_lossy().into_owned(),
                    alloc: file.alloc,
                    logical: file.logical,
                    ext: self.file_ext(id).to_string(),
                    flags: file.flags.bits(),
                }
            })
            .collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let exts = self
            .exts
            .names
            .iter()
            .zip(&self.exts.counts)
            .filter(|(_, counts)| counts.count > 0)
            .map(|(name, counts)| (name.clone(), (counts.count, counts.alloc, counts.logical)))
            .collect();
        TreeSnapshot {
            dirs,
            files,
            exts,
            totals: self.totals(),
        }
    }

    /// Restores lookup state skipped by serialisation.
    pub(crate) fn after_deserialize(&mut self) {
        self.exts.rebuild_index();
    }

    /// Checks the internal links of a tree read from untrusted bytes.
    pub(crate) fn validate(&self) -> bool {
        let n = self.dirs.len() as u32;
        let link_ok = |value: u32| value == NONE || value < n;
        let names_len = self.names.units.len();
        let name_ok = |name: NameRef| name.start as usize + usize::from(name.len) <= names_len;
        let dirs_ok = self.dirs.iter().enumerate().all(|(index, node)| {
            (node.parent == NONE || node.parent < index as u32)
                && link_ok(node.first_child)
                && link_ok(node.next_sibling)
                && name_ok(node.name)
                && node.dirs < n
        });
        if !dirs_ok {
            return false;
        }
        let files_ok = self.files.iter().all(|file| {
            file.dir < n && name_ok(file.name) && usize::from(file.ext) < self.exts.names.len()
        }) && self.files.windows(2).all(|pair| pair[0].dir <= pair[1].dir);
        let roots_ok = self
            .roots
            .iter()
            .all(|root| root.dir.0 < n && self.dirs[root.dir.0 as usize].parent == NONE);
        let failures_ok = self.failures.iter().all(|failure| failure.dir.0 < n);
        // Child lists must not loop: each node is listed at most once, and
        // only under its own parent, which precedes it.
        let mut seen = vec![false; self.dirs.len()];
        let mut lists_ok = true;
        'outer: for (index, node) in self.dirs.iter().enumerate() {
            let mut child = node.first_child;
            while child != NONE {
                if seen[child as usize] || self.dirs[child as usize].parent != index as u32 {
                    lists_ok = false;
                    break 'outer;
                }
                seen[child as usize] = true;
                child = self.dirs[child as usize].next_sibling;
            }
        }
        files_ok
            && roots_ok
            && failures_ok
            && lists_ok
            && self.exts.names.len() == self.exts.counts.len()
            && !self.exts.names.is_empty()
    }
}

fn top_n<T: Ord + Copy>(n: usize, items: impl Iterator<Item = (u64, T)>) -> Vec<T> {
    if n == 0 {
        return Vec::new();
    }
    let mut heap = BinaryHeap::with_capacity(n + 1);
    for (size, id) in items {
        heap.push(std::cmp::Reverse((size, std::cmp::Reverse(id))));
        if heap.len() > n {
            heap.pop();
        }
    }
    let mut out: Vec<(u64, T)> = heap
        .into_iter()
        .map(|std::cmp::Reverse((size, std::cmp::Reverse(id)))| (size, id))
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out.into_iter().map(|(_, id)| id).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReplaceError {
    #[error("the folder is no longer part of the scan")]
    UnknownNode,
    #[error("a rescan must have exactly one root")]
    NotOneRoot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirSnapshot {
    pub alloc: u64,
    pub logical: u64,
    pub files: u32,
    pub dirs: u32,
    pub flags: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    pub path: String,
    pub alloc: u64,
    pub logical: u64,
    pub ext: String,
    pub flags: u8,
}

/// Paths, totals, notable files and file types of a tree, independent of
/// node order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeSnapshot {
    pub dirs: BTreeMap<String, DirSnapshot>,
    pub files: Vec<FileSnapshot>,
    pub exts: BTreeMap<String, (u64, u64, u64)>,
    pub totals: Totals,
}

/// Limits the builder applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildLimits {
    pub notable_file_min: u64,
    pub notable_file_cap: usize,
    pub max_dir_nodes: usize,
    pub size_mode: SizeMode,
}

impl Default for BuildLimits {
    fn default() -> Self {
        Self {
            notable_file_min: 1024 * 1024,
            notable_file_cap: 250_000,
            max_dir_nodes: 2_000_000,
            size_mode: SizeMode::Allocated,
        }
    }
}

/// The only way to construct a [`ScanTree`]. Parents are added before
/// their children; sizes added here are a folder's own, and
/// [`ScanTreeBuilder::finish`] rolls them up into subtree totals.
#[derive(Debug)]
pub struct ScanTreeBuilder {
    tree: ScanTree,
    limits: BuildLimits,
}

impl ScanTreeBuilder {
    pub fn new(limits: BuildLimits) -> Self {
        Self {
            tree: ScanTree {
                dirs: Vec::new(),
                files: Vec::new(),
                names: NameArena::default(),
                exts: ExtTable::default(),
                roots: Vec::new(),
                size_mode: limits.size_mode,
                failures: Vec::new(),
                failure_count: 0,
                notable_min: limits.notable_file_min,
            },
            limits,
        }
    }

    /// Adds a scan root; its name is the whole root path.
    pub fn add_root(&mut self, path: &std::path::Path, volume_id: &str) -> DirId {
        let name = self.tree.names.push(&native_units(path.as_os_str()));
        let id = self.push_dir(NONE, name, DirFlags::empty());
        self.tree.roots.push(RootInfo {
            dir: id,
            volume_id: volume_id.to_string(),
        });
        id
    }

    /// True once `max_dir_nodes` folders exist; callers then count deeper
    /// contents into the nearest existing folder with
    /// [`Self::add_dir_totals`].
    pub fn is_full(&self) -> bool {
        self.tree.dirs.len() >= self.limits.max_dir_nodes
    }

    pub fn dir_count(&self) -> usize {
        self.tree.dirs.len()
    }

    /// Adds a folder under `parent`. Past the folder cap it returns
    /// `parent` itself, marked partial.
    pub fn add_dir(&mut self, parent: DirId, name: &[NameUnit], flags: DirFlags) -> DirId {
        if self.is_full() {
            self.mark(parent, DirFlags::PARTIAL);
            return parent;
        }
        let name = self.tree.names.push(name);
        let id = self.push_dir(parent.0, name, flags);
        let parent_node = &mut self.tree.dirs[parent.0 as usize];
        let previous = parent_node.first_child;
        parent_node.first_child = id.0;
        self.tree.dirs[id.0 as usize].next_sibling = previous;
        id
    }

    fn push_dir(&mut self, parent: u32, name: NameRef, flags: DirFlags) -> DirId {
        let id = self.tree.dirs.len() as u32;
        self.tree.dirs.push(DirNode {
            parent,
            name,
            first_child: NONE,
            next_sibling: NONE,
            alloc: 0,
            logical: 0,
            files: 0,
            dirs: 0,
            flags,
        });
        DirId(id)
    }

    /// Counts one file in `dir` and keeps it by name when it is notable
    /// (the larger of its two sizes at least the current threshold). When
    /// more than `notable_file_cap` files are kept, the threshold doubles
    /// and smaller entries are dropped (they stay in folder totals).
    pub fn add_file(
        &mut self,
        dir: DirId,
        name: &[NameUnit],
        alloc: u64,
        logical: u64,
        flags: FileFlags,
    ) {
        let ext = self.tree.exts.intern(extension_of(name));
        self.tree.exts.add(ext, alloc, logical);
        let node = &mut self.tree.dirs[dir.0 as usize];
        node.alloc += alloc;
        node.logical += logical;
        node.files += 1;
        if alloc.max(logical) < self.tree.notable_min {
            return;
        }
        let name = self.tree.names.push(name);
        self.tree.files.push(FileNode {
            dir: dir.0,
            name,
            alloc,
            logical,
            ext,
            flags,
        });
        if self.tree.files.len() > self.limits.notable_file_cap {
            self.raise_notable_min();
        }
    }

    /// Doubles the threshold, but never past the size that keeps half the
    /// cap, so sizes clustered below twice the old threshold cannot empty
    /// the list; ties at that size go too if they would overflow it.
    fn raise_notable_min(&mut self) {
        let key = |file: &FileNode| file.alloc.max(file.logical);
        let mut keys: Vec<u64> = self.tree.files.iter().map(key).collect();
        let keep = (self.limits.notable_file_cap / 2).max(1);
        let index = keys.len() - keep;
        let (_, kth, _) = keys.select_nth_unstable(index);
        let kth = *kth;
        let current = self.tree.notable_min;
        let mut min = current.saturating_mul(2).min(kth).max(current + 1);
        let kept = self
            .tree
            .files
            .iter()
            .filter(|file| key(file) >= min)
            .count();
        if kept > self.limits.notable_file_cap {
            min = kth.saturating_add(1);
        }
        self.tree.notable_min = min;
        self.tree.files.retain(|file| key(file) >= min);
    }

    /// Counts files that are not kept by name (contents of folders past
    /// the folder cap).
    pub fn add_dir_totals(&mut self, dir: DirId, alloc: u64, logical: u64, files: u32) {
        let node = &mut self.tree.dirs[dir.0 as usize];
        node.alloc += alloc;
        node.logical += logical;
        node.files += files;
    }

    pub fn mark(&mut self, dir: DirId, flags: DirFlags) {
        self.tree.dirs[dir.0 as usize].flags.insert(flags);
    }

    pub fn flags(&self, dir: DirId) -> DirFlags {
        self.tree.dirs[dir.0 as usize].flags
    }

    /// Records a listing failure; the message is kept for the first
    /// [`MAX_ERROR_MESSAGES`].
    pub fn record_failure(&mut self, dir: DirId, message: String) {
        self.tree.failure_count += 1;
        if self.tree.failures.len() < MAX_ERROR_MESSAGES {
            self.tree.failures.push(ScanFailure { dir, message });
        }
    }

    /// The path of a folder added so far.
    pub fn path(&self, dir: DirId) -> PathBuf {
        self.tree.path(dir)
    }

    /// Own (not yet rolled up) bytes counted in the tree so far.
    pub fn counted_alloc(&self) -> u64 {
        self.tree.dirs.iter().map(|node| node.alloc).sum()
    }

    /// Rolls sizes up into subtree totals and sorts the notable files.
    pub fn finish(mut self) -> ScanTree {
        let tree = &mut self.tree;
        for index in (0..tree.dirs.len()).rev() {
            let node = tree.dirs[index];
            if node.parent == NONE {
                continue;
            }
            let parent = &mut tree.dirs[node.parent as usize];
            parent.alloc += node.alloc;
            parent.logical += node.logical;
            parent.files += node.files;
            parent.dirs += node.dirs + 1;
        }
        tree.files.sort_by_key(|file| file.dir);
        tree.files.shrink_to_fit();
        tree.dirs.shrink_to_fit();
        tree.names.units.shrink_to_fit();
        self.tree
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(text: &str) -> Vec<NameUnit> {
        units_from_str(text)
    }

    fn limits() -> BuildLimits {
        BuildLimits {
            notable_file_min: 100,
            ..BuildLimits::default()
        }
    }

    /// root/{a/{x.txt 300, y.bin 50}, b/{c/{z.TXT 1000}}, top.log 200}
    fn sample() -> (ScanTree, DirId, DirId, DirId, DirId) {
        let mut builder = ScanTreeBuilder::new(limits());
        let root = builder.add_root(std::path::Path::new("root"), "vol");
        let a = builder.add_dir(root, &n("a"), DirFlags::empty());
        let b = builder.add_dir(root, &n("b"), DirFlags::empty());
        let c = builder.add_dir(b, &n("c"), DirFlags::empty());
        builder.add_file(a, &n("x.txt"), 300, 290, FileFlags::empty());
        builder.add_file(a, &n("y.bin"), 50, 40, FileFlags::empty());
        builder.add_file(c, &n("z.TXT"), 1000, 999, FileFlags::empty());
        builder.add_file(root, &n("top.log"), 200, 150, FileFlags::empty());
        (builder.finish(), root, a, b, c)
    }

    #[test]
    fn damaged_saved_scans_are_rejected_and_deleted() {
        use crate::scan::persist::{PersistError, ScanCache};

        type Damage = fn(&mut ScanTree);
        let cases: [(&str, Damage); 6] = [
            ("child out of range", |t| t.dirs[0].first_child = 999),
            ("sibling out of range", |t| t.dirs[1].next_sibling = 999),
            ("root is its own child", |t| t.dirs[0].first_child = 0),
            ("child of another folder", |t| t.dirs[3].parent = 1),
            ("parent out of range", |t| t.dirs[1].parent = 999),
            ("more folders than exist", |t| t.dirs[1].dirs = u32::MAX),
        ];
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../temp/osops-tests/model/damaged");
        let _ = std::fs::remove_dir_all(&dir);
        let cache = ScanCache::new(&dir, "u", false);
        let mut accepted = Vec::new();
        for (case, damage) in cases {
            let mut tree = sample().0;
            damage(&mut tree);
            cache
                .save("vol", &tree, &crate::scan::ScanReport::default())
                .unwrap();
            let loaded = std::panic::catch_unwind(|| cache.load("vol"));
            if !matches!(loaded, Ok(Err(PersistError::Corrupt))) || cache.file_for("vol").exists() {
                accepted.push(case);
            }
        }
        assert!(accepted.is_empty(), "not rejected: {accepted:?}");
    }

    #[test]
    fn sizes_roll_up_to_every_ancestor() {
        let (tree, root, a, b, c) = sample();
        assert_eq!(tree.node(root).alloc, 1550);
        assert_eq!(tree.node(root).logical, 1479);
        assert_eq!(tree.node(root).files, 4);
        assert_eq!(tree.node(root).dirs, 3);
        assert_eq!(tree.node(a).alloc, 350);
        assert_eq!(tree.node(b).alloc, 1000);
        assert_eq!(tree.node(b).dirs, 1);
        assert_eq!(tree.node(c).files, 1);
        assert_eq!(
            tree.totals(),
            Totals {
                alloc: 1550,
                logical: 1479,
                files: 4,
                dirs: 4
            }
        );
        assert_eq!(tree.children(root), vec![b, a]);
    }

    #[test]
    fn small_files_count_in_totals_and_types_but_are_not_kept_by_name() {
        let (tree, _, a, _, _) = sample();
        let names: Vec<String> = tree
            .files_in(a)
            .into_iter()
            .map(|id| tree.file_display_name(id))
            .collect();
        assert_eq!(names, ["x.txt"]);
        let stats = tree.ext_stats(None);
        let txt = stats.iter().find(|stat| stat.ext == "txt").unwrap();
        assert_eq!((txt.count, txt.alloc), (2, 1300));
        let bin = stats.iter().find(|stat| stat.ext == "bin").unwrap();
        assert_eq!((bin.count, bin.alloc), (1, 50));
        assert_eq!(stats[0].ext, "txt");
    }

    #[test]
    fn largest_lists_respect_the_subtree() {
        let (tree, root, a, b, c) = sample();
        let all: Vec<String> = tree
            .largest_files(10, None)
            .into_iter()
            .map(|id| tree.file_display_name(id))
            .collect();
        assert_eq!(all, ["z.TXT", "x.txt", "top.log"]);
        let under_a: Vec<String> = tree
            .largest_files(10, Some(a))
            .into_iter()
            .map(|id| tree.file_display_name(id))
            .collect();
        assert_eq!(under_a, ["x.txt"]);
        assert_eq!(tree.largest_dirs(10, None), vec![b, c, a]);
        assert_eq!(tree.largest_dirs(1, Some(root)), vec![b]);
        assert_eq!(tree.largest_dirs(10, Some(b)), vec![c]);
    }

    #[test]
    fn paths_are_rebuilt_exactly() {
        let (tree, _, _, _, c) = sample();
        assert_eq!(tree.path(c), PathBuf::from("root").join("b").join("c"));
        assert_eq!(
            tree.utf8_path(c).unwrap(),
            PathBuf::from("root").join("b").join("c").to_string_lossy()
        );
        let file = tree.largest_files(1, None)[0];
        assert_eq!(
            tree.file_path(file),
            PathBuf::from("root").join("b").join("c").join("z.TXT")
        );
    }

    #[cfg(windows)]
    #[test]
    fn unpaired_surrogates_survive_and_have_no_utf8_path() {
        let mut builder = ScanTreeBuilder::new(limits());
        let root = builder.add_root(std::path::Path::new("r"), "v");
        let odd: Vec<u16> = vec![b'a' as u16, 0xD800, b'b' as u16];
        let dir = builder.add_dir(root, &odd, DirFlags::empty());
        let tree = builder.finish();
        assert_eq!(tree.name(dir), odd.as_slice());
        assert!(tree.utf8_path(dir).is_none());
        assert_eq!(tree.display_name(dir), "a\u{FFFD}b");
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = tree.path(dir).as_os_str().encode_wide().collect();
        assert!(wide.ends_with(&odd));
    }

    #[cfg(not(windows))]
    #[test]
    fn invalid_utf8_names_survive_and_have_no_utf8_path() {
        let mut builder = ScanTreeBuilder::new(limits());
        let root = builder.add_root(std::path::Path::new("r"), "v");
        let odd: Vec<u8> = vec![b'a', 0xFF, b'b'];
        let dir = builder.add_dir(root, &odd, DirFlags::empty());
        let tree = builder.finish();
        assert_eq!(tree.name(dir), odd.as_slice());
        assert!(tree.utf8_path(dir).is_none());
        use std::os::unix::ffi::OsStrExt;
        assert!(tree.path(dir).as_os_str().as_bytes().ends_with(&odd));
    }

    #[test]
    fn notable_threshold_doubles_and_keeps_the_top_exact() {
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            notable_file_min: 10,
            notable_file_cap: 8,
            ..BuildLimits::default()
        });
        let root = builder.add_root(std::path::Path::new("r"), "v");
        let mut sizes: Vec<u64> = (1..=200).map(|i| i * 7 % 193 + 5).collect();
        for (i, size) in sizes.iter().enumerate() {
            builder.add_file(root, &n(&format!("f{i}")), *size, *size, FileFlags::empty());
        }
        let tree = builder.finish();
        assert!(tree.files.len() <= 8);
        assert!(tree.notable_min() > 10);
        sizes.sort_unstable_by(|a, b| b.cmp(a));
        let top: Vec<u64> = tree
            .largest_files(5, None)
            .into_iter()
            .map(|id| tree.file(id).alloc)
            .collect();
        assert_eq!(top, sizes[..5]);
        assert_eq!(tree.node(root).files, 200);
        assert_eq!(tree.node(root).alloc, sizes.iter().sum::<u64>());
    }

    #[test]
    fn subtract_keeps_every_ancestor_consistent() {
        let (mut tree, root, a, b, c) = sample();
        let z = tree.largest_files(1, Some(c))[0];
        tree.subtract(NodeRef::File(z));
        assert_eq!(tree.node(c).alloc, 0);
        assert_eq!(tree.node(b).alloc, 0);
        assert_eq!(tree.node(root).alloc, 550);
        assert_eq!(tree.node(root).files, 3);
        tree.subtract(NodeRef::File(z));
        assert_eq!(tree.node(root).alloc, 550);

        tree.subtract(NodeRef::Dir(a));
        assert_eq!(tree.node(root).alloc, 200);
        assert_eq!(tree.node(root).files, 1);
        assert_eq!(tree.node(root).dirs, 2);
        assert_eq!(tree.children(root), vec![b]);
        assert!(!tree.contains(a));
        assert!(tree
            .largest_files(10, None)
            .iter()
            .all(|id| tree.file_display_name(*id) == "top.log"));
        let txt = tree.ext_stats(None).into_iter().find(|s| s.ext == "txt");
        assert!(txt.is_none_or(|s| s.alloc == 0));
    }

    #[test]
    fn replace_subtree_swaps_contents_and_fixes_ancestors() {
        let (mut tree, root, _a, b, c) = sample();
        let mut builder = ScanTreeBuilder::new(limits());
        let new_b = builder.add_root(&tree.path(b), "vol");
        let d = builder.add_dir(new_b, &n("d"), DirFlags::UNREADABLE);
        let e = builder.add_dir(new_b, &n("e"), DirFlags::empty());
        builder.add_file(e, &n("big.iso"), 5000, 5000, FileFlags::empty());
        builder.add_file(new_b, &n("own.dat"), 10, 10, FileFlags::empty());
        let _ = d;
        let sub = builder.finish();

        tree.replace_subtree(b, sub).unwrap();
        assert!(!tree.contains(c));
        assert_eq!(tree.node(b).alloc, 5010);
        assert_eq!(tree.node(b).dirs, 2);
        assert_eq!(tree.node(root).alloc, 550 + 5010);
        assert_eq!(tree.node(root).files, 3 + 2);
        assert_eq!(tree.node(root).dirs, 2 + 2);
        let names: Vec<String> = tree
            .children(b)
            .into_iter()
            .map(|id| tree.display_name(id))
            .collect();
        assert_eq!(names, ["e", "d"]);
        let biggest = tree.largest_files(1, None)[0];
        assert_eq!(
            tree.file_path(biggest),
            PathBuf::from("root").join("b").join("e").join("big.iso")
        );
        assert_eq!(tree.unreadable(10).len(), 1);
        assert!(tree.validate());
        assert_eq!(
            tree.files
                .windows(2)
                .filter(|w| w[0].dir > w[1].dir)
                .count(),
            0
        );
    }

    #[test]
    fn pseudo_folder_flags_are_kept() {
        let mut builder = ScanTreeBuilder::new(limits());
        let root = builder.add_root(std::path::Path::new("C:\\"), "v");
        let meta = builder.add_dir(root, &n("NTFS metadata"), DirFlags::SYSTEM_METADATA);
        let unplaced = builder.add_dir(root, &n("Unplaced files"), DirFlags::UNPLACED);
        builder.add_file(meta, &n("$MFT"), 4096, 4096, FileFlags::SYSTEM);
        let tree = builder.finish();
        assert!(tree.node(meta).flags.contains(DirFlags::SYSTEM_METADATA));
        assert!(tree.node(unplaced).flags.contains(DirFlags::UNPLACED));
        assert_eq!(tree.node(root).alloc, 4096);
    }

    #[test]
    fn folder_cap_collapses_into_the_parent() {
        let mut builder = ScanTreeBuilder::new(BuildLimits {
            max_dir_nodes: 2,
            ..limits()
        });
        let root = builder.add_root(std::path::Path::new("r"), "v");
        let a = builder.add_dir(root, &n("a"), DirFlags::empty());
        let collapsed = builder.add_dir(a, &n("deep"), DirFlags::empty());
        assert_eq!(collapsed, a);
        assert!(builder.flags(a).contains(DirFlags::PARTIAL));
        builder.add_dir_totals(a, 70, 60, 3);
        let tree = builder.finish();
        assert_eq!(tree.node(root).alloc, 70);
        assert_eq!(tree.node(root).files, 3);
    }

    #[test]
    fn extensions_are_lowercase_bounded_and_skip_dotfiles() {
        assert_eq!(extension_of(&n("A.TXT")).as_deref(), Some("txt"));
        assert_eq!(extension_of(&n(".bashrc")), None);
        assert_eq!(extension_of(&n("noext")), None);
        assert_eq!(extension_of(&n("x.")), None);
        assert_eq!(extension_of(&n("x.abcdefghijklmnopq")), None);
        assert_eq!(extension_of(&n("a.tar.gz")).as_deref(), Some("gz"));
    }

    #[test]
    fn snapshots_ignore_insertion_order() {
        let build = |reverse: bool| {
            let mut builder = ScanTreeBuilder::new(limits());
            let root = builder.add_root(std::path::Path::new("r"), "v");
            let mut names = vec!["one", "two", "three"];
            if reverse {
                names.reverse();
            }
            for name in names {
                let dir = builder.add_dir(root, &n(name), DirFlags::empty());
                builder.add_file(dir, &n("f.bin"), 500, 400, FileFlags::empty());
            }
            builder.finish()
        };
        assert_eq!(build(false).snapshot(), build(true).snapshot());
    }

    #[test]
    fn node_sizes_stay_compact() {
        assert!(std::mem::size_of::<DirNode>() <= 48);
        assert!(std::mem::size_of::<FileNode>() <= 40);
    }

    #[test]
    fn a_million_entry_model_fits_the_memory_budget() {
        let mut builder = ScanTreeBuilder::new(BuildLimits::default());
        let root = builder.add_root(std::path::Path::new("r"), "v");
        let mut dirs = vec![root];
        let mut entries = 1u32;
        let mut index = 0usize;
        while entries < 100_000 {
            let parent = dirs[index / 10];
            let dir = builder.add_dir(
                parent,
                &n(&format!("folder-{entries:06}")),
                DirFlags::empty(),
            );
            dirs.push(dir);
            entries += 1;
            index += 1;
        }
        let mut file = 0u64;
        while entries < 1_000_000 {
            let dir = dirs[(file as usize * 7919) % dirs.len()];
            // One in eight files is notable.
            let size = if file.is_multiple_of(8) {
                2 << 20
            } else {
                4096
            };
            let ext = ["txt", "dll", "png", "json", "rs"][file as usize % 5];
            builder.add_file(
                dir,
                &n(&format!("file-{file:07}.{ext}")),
                size,
                size,
                FileFlags::empty(),
            );
            file += 1;
            entries += 1;
        }
        let tree = builder.finish();
        let bytes = tree.memory_bytes();
        assert!(bytes <= 80 * 1024 * 1024, "{bytes} bytes");
        assert_eq!(tree.totals().files, file);
    }
}
