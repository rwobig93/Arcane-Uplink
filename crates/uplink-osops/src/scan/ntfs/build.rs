//! Turns MFT facts into the same [`ScanTree`] the walker builds.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::time::Instant;

use super::attr::NAMESPACE_DOS;
use super::facts::{MftFact, MftFactBatch};
use crate::scan::model::{
    units_from_str, units_from_utf16, BuildLimits, DirFlags, DirId, FileFlags, NameUnit, ScanTree,
    ScanTreeBuilder,
};
use crate::scan::progress::{MftStats, ScanReport, ScanSource};
use crate::scan::reparse::{is_name_surrogate, IO_REPARSE_TAG_WOF};

/// The root folder's record number.
pub const ROOT_RECORD: u64 = 5;
/// `$Extend`, whose contents are metadata.
pub const EXTEND_RECORD: u64 = 11;
/// Records below this are reserved for the file system.
pub const FIRST_USER_RECORD: u64 = 24;
/// `$BadClus`: its `$Bad` stream spans the volume without using space.
const BAD_CLUS_RECORD: u64 = 8;
/// Volumes with more records than this are refused.
pub const MAX_RECORDS: u64 = 64 * 1024 * 1024;

pub const METADATA_FOLDER: &str = "NTFS metadata";
pub const UNPLACED_FOLDER: &str = "Unplaced files";

const ATTR_HIDDEN: u32 = 0x2;
const ATTR_SYSTEM: u32 = 0x4;
const ATTR_SPARSE: u32 = 0x200;
const ATTR_COMPRESSED: u32 = 0x800;
const ATTR_RECALL_ON_OPEN: u32 = 0x0004_0000;
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

const IN_USE: u8 = 1;
const DIR: u8 = 1 << 1;
const VOLUME_MOUNT: u8 = 1 << 2;
const HAS_SI: u8 = 1 << 3;
const HAS_UNNAMED: u8 = 1 << 4;
const HAS_TAG: u8 = 1 << 5;

const NONE: u32 = u32::MAX;
/// Placement markers in the directory map.
const META: u32 = u32::MAX - 1;
const SKIP: u32 = u32::MAX - 2;

/// One record in the compact table (40 bytes).
#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    alloc: u64,
    logical: u64,
    named_alloc: u64,
    si_attrs: u32,
    reparse_tag: u32,
    first_name: u32,
    seq: u16,
    state: u8,
}

/// A name waiting for placement; names of one record form a list.
#[derive(Debug, Clone, Copy)]
struct PendingName {
    parent: u32,
    start: u32,
    next: u32,
    parent_seq: u16,
    namespace: u8,
    len: u8,
}

struct Extension {
    base: (u64, u16),
    fact: MftFact,
}

const PAGE_UNITS: usize = 1 << 20;

/// Name storage in fixed pages, so growth never doubles a huge buffer.
#[derive(Debug, Default)]
struct PagedUnits {
    pages: Vec<Vec<u16>>,
}

impl PagedUnits {
    fn push(&mut self, name: &[u16]) -> u32 {
        let full = self
            .pages
            .last()
            .is_none_or(|page| page.len() + name.len() > PAGE_UNITS);
        if full {
            self.pages.push(Vec::with_capacity(PAGE_UNITS));
        }
        let page = self.pages.len() - 1;
        let last = &mut self.pages[page];
        let offset = last.len();
        last.extend_from_slice(name);
        (page * PAGE_UNITS + offset) as u32
    }

    fn get(&self, start: u32, len: u8) -> &[u16] {
        let start = start as usize;
        let (page, offset) = (start / PAGE_UNITS, start % PAGE_UNITS);
        self.pages
            .get(page)
            .and_then(|page| page.get(offset..offset + usize::from(len)))
            .unwrap_or(&[])
    }
}

/// Grows by a quarter at a time instead of doubling.
fn grow<T>(vec: &mut Vec<T>, needed: usize) {
    if needed > vec.capacity() {
        let extra = (needed - vec.len()).max(vec.len() / 4).max(1024);
        vec.reserve_exact(extra);
    }
}

/// Collects fact batches and builds the tree once all have arrived.
pub struct MftTreeBuilder {
    root_path: PathBuf,
    volume_id: String,
    limits: BuildLimits,
    slots: Vec<Slot>,
    names: Vec<PendingName>,
    units: PagedUnits,
    extensions: Vec<Extension>,
    stats: MftStats,
    started: Instant,
    refused: bool,
}

impl MftTreeBuilder {
    pub fn new(root_path: &Path, volume_id: &str, limits: BuildLimits) -> Self {
        Self {
            root_path: root_path.to_path_buf(),
            volume_id: volume_id.to_string(),
            limits,
            slots: Vec::new(),
            names: Vec::new(),
            units: PagedUnits::default(),
            extensions: Vec::new(),
            stats: MftStats::default(),
            started: Instant::now(),
            refused: false,
        }
    }

    pub fn stats(&self) -> MftStats {
        self.stats
    }

    /// Sizes the record table up front when the record count is known, so
    /// it never over-allocates while growing.
    pub fn reserve_records(&mut self, records: u64) {
        let records = records.min(MAX_RECORDS) as usize;
        self.slots
            .reserve_exact(records.saturating_sub(self.slots.len()));
        self.names
            .reserve_exact(records.saturating_sub(self.names.len()));
    }

    pub fn push(&mut self, batch: MftFactBatch) {
        self.stats.records_read += u64::from(batch.records_read);
        self.stats.corrupt += u64::from(batch.corrupt);
        self.stats.torn += u64::from(batch.torn);
        for fact in batch.facts {
            self.push_fact(fact);
        }
    }

    fn push_fact(&mut self, fact: MftFact) {
        if fact.frn >= MAX_RECORDS {
            self.refused = true;
            return;
        }
        self.stats.records_in_use += 1;
        if let Some(base) = fact.base {
            self.extensions.push(Extension { base, fact });
            return;
        }
        let index = fact.frn as usize;
        if index >= self.slots.len() {
            grow(&mut self.slots, index + 1);
            self.slots.resize(index + 1, Slot::default());
        }
        let mut slot = Slot {
            seq: fact.seq,
            state: IN_USE,
            first_name: NONE,
            ..Slot::default()
        };
        if fact.is_dir {
            slot.state |= DIR;
        }
        self.slots[index] = slot;
        self.merge(index, &fact);
    }

    /// Adds a fact's names, sizes and attributes to a slot.
    fn merge(&mut self, index: usize, fact: &MftFact) {
        for name in &fact.names {
            if name.name.is_empty() || name.name.len() > 255 || name.parent >= MAX_RECORDS {
                continue;
            }
            let start = self.units.push(&name.name);
            let pending = PendingName {
                parent: name.parent as u32,
                start,
                next: self.slots[index].first_name,
                parent_seq: name.parent_seq,
                namespace: name.namespace,
                len: name.name.len() as u8,
            };
            self.slots[index].first_name = self.names.len() as u32;
            let needed = self.names.len() + 1;
            grow(&mut self.names, needed);
            self.names.push(pending);
        }
        let slot = &mut self.slots[index];
        if let (Some(sizes), false) = (fact.unnamed, slot.state & HAS_UNNAMED != 0) {
            slot.alloc += sizes.alloc;
            slot.logical = sizes.logical;
            slot.state |= HAS_UNNAMED;
        }
        if let (Some(tag), false) = (fact.reparse_tag, slot.state & HAS_TAG != 0) {
            slot.reparse_tag = tag;
            slot.state |= HAS_TAG;
            if fact.volume_mount {
                slot.state |= VOLUME_MOUNT;
            }
        }
        if let (Some(attrs), false) = (fact.si_attrs, slot.state & HAS_SI != 0) {
            slot.si_attrs = attrs;
            slot.state |= HAS_SI;
        }
        slot.named_alloc += fact.named_alloc;
        // The compressed copy of a WOF file is its size on disk.
        if slot.reparse_tag == IO_REPARSE_TAG_WOF {
            slot.alloc += fact.wof_alloc;
        } else {
            slot.named_alloc += fact.wof_alloc;
        }
    }

    fn slot(&self, record: u64) -> Option<&Slot> {
        self.slots
            .get(usize::try_from(record).ok()?)
            .filter(|slot| slot.state & IN_USE != 0)
    }

    /// Names of a record, DOS-only names left out, in (parent, name) order.
    fn names_of(&self, record: usize) -> Vec<PendingName> {
        let mut out = Vec::new();
        let mut index = self.slots[record].first_name;
        while index != NONE && out.len() < 1024 {
            let name = self.names[index as usize];
            if name.namespace != NAMESPACE_DOS {
                out.push(name);
            }
            index = name.next;
        }
        out.sort_by(|a, b| {
            a.parent
                .cmp(&b.parent)
                .then_with(|| self.name_units(a).cmp(self.name_units(b)))
        });
        out
    }

    fn name_units(&self, name: &PendingName) -> &[u16] {
        self.units.get(name.start, name.len)
    }

    /// Whether `name` points at an in-use directory with the right
    /// sequence number.
    fn parent_valid(&self, name: &PendingName) -> bool {
        self.slot(u64::from(name.parent))
            .is_some_and(|slot| slot.state & DIR != 0 && slot.seq == name.parent_seq)
    }

    /// Builds the tree. Extension records whose base is gone are dropped
    /// and counted; names that cannot be placed go under "Unplaced files".
    pub fn finish(mut self) -> (ScanTree, ScanReport) {
        let extensions = std::mem::take(&mut self.extensions);
        for extension in extensions {
            let (base, sequence) = extension.base;
            let valid = self.slot(base).is_some_and(|slot| slot.seq == sequence);
            if valid {
                self.merge(base as usize, &extension.fact);
            } else {
                self.stats.dropped_extensions += 1;
            }
        }

        let mut placer = Placer::new(&self);
        placer.place_dirs(&self);
        placer.place_files(&self);
        let Placer {
            builder,
            metadata_bytes,
            alternate_bytes,
            unplaced,
            ..
        } = placer;
        self.stats.unplaced = unplaced;
        let tree = builder.finish();
        let totals = tree.totals();
        let report = ScanReport {
            source: ScanSource::NtfsMft,
            elevated: true,
            alternate_stream_bytes: Some(alternate_bytes),
            metadata_bytes: Some(metadata_bytes),
            entries: totals.files + totals.dirs,
            elapsed: self.started.elapsed(),
            mft: Some(self.stats),
            ..ScanReport::default()
        };
        (tree, report)
    }

    /// True when a fact referred past the record limit.
    pub fn refused_records(&self) -> bool {
        self.refused
    }
}

struct Placer {
    builder: ScanTreeBuilder,
    root: DirId,
    dir_ids: Vec<u32>,
    metadata: Option<DirId>,
    unplaced_dir: Option<DirId>,
    metadata_bytes: u64,
    alternate_bytes: u64,
    unplaced: u64,
}

fn is_metadata_record(record: u64) -> bool {
    record < FIRST_USER_RECORD && record != ROOT_RECORD
}

fn file_flags(attrs: u32) -> FileFlags {
    let mut flags = FileFlags::empty();
    for (bit, flag) in [
        (ATTR_RECALL_ON_DATA_ACCESS, FileFlags::CLOUD),
        (ATTR_SPARSE, FileFlags::SPARSE),
        (ATTR_COMPRESSED, FileFlags::COMPRESSED),
        (ATTR_HIDDEN, FileFlags::HIDDEN),
        (ATTR_SYSTEM, FileFlags::SYSTEM),
    ] {
        if attrs & bit != 0 {
            flags.insert(flag);
        }
    }
    flags
}

impl Placer {
    fn new(source: &MftTreeBuilder) -> Self {
        let mut builder = ScanTreeBuilder::new(source.limits);
        let root = builder.add_root(&source.root_path, &source.volume_id);
        let mut dir_ids = vec![NONE; source.slots.len()];
        if let Some(slot) = dir_ids.get_mut(ROOT_RECORD as usize) {
            *slot = root.0;
        }
        for record in 0..FIRST_USER_RECORD.min(source.slots.len() as u64) {
            if record != ROOT_RECORD {
                dir_ids[record as usize] = META;
            }
        }
        Self {
            builder,
            root,
            dir_ids,
            metadata: None,
            unplaced_dir: None,
            metadata_bytes: 0,
            alternate_bytes: 0,
            unplaced: 0,
        }
    }

    fn metadata_dir(&mut self) -> DirId {
        if let Some(dir) = self.metadata {
            return dir;
        }
        let dir = self.builder.add_dir(
            self.root,
            &units_from_str(METADATA_FOLDER),
            DirFlags::SYSTEM_METADATA,
        );
        self.metadata = Some(dir);
        dir
    }

    fn unplaced_dir(&mut self) -> DirId {
        if let Some(dir) = self.unplaced_dir {
            return dir;
        }
        let dir = self.builder.add_dir(
            self.root,
            &units_from_str(UNPLACED_FOLDER),
            DirFlags::UNPLACED,
        );
        self.unplaced_dir = Some(dir);
        dir
    }

    /// Placement of a folder's children given the folder's map value.
    fn child_target(&self, value: u32) -> u32 {
        match value {
            META | SKIP | NONE => value,
            dir => {
                let flags = self.builder.flags(DirId(dir));
                if flags.intersects(DirFlags::LINK_SKIPPED | DirFlags::MOUNT_SKIPPED) {
                    SKIP
                } else {
                    dir
                }
            }
        }
    }

    fn place_dirs(&mut self, source: &MftTreeBuilder) {
        let mut visiting = vec![false; source.slots.len()];
        for record in 0..source.slots.len() {
            let slot = &source.slots[record];
            if slot.state & (IN_USE | DIR) != (IN_USE | DIR) || self.dir_ids[record] != NONE {
                continue;
            }
            // Walk up until a placed folder, an invalid parent or a cycle.
            let mut stack: Vec<(usize, PendingName)> = Vec::new();
            let mut current = record;
            let base = loop {
                if self.dir_ids[current] != NONE {
                    break Some(self.dir_ids[current]);
                }
                if visiting[current] {
                    break None;
                }
                visiting[current] = true;
                let Some(name) = source.names_of(current).into_iter().next() else {
                    stack.push((current, unnamed()));
                    break None;
                };
                stack.push((current, name));
                if !source.parent_valid(&name) {
                    break None;
                }
                current = name.parent as usize;
            };
            // `None`: the topmost folder goes under "Unplaced files".
            let mut parent = match base {
                Some(value) => self.child_target(value),
                None => {
                    self.unplaced += 1;
                    self.unplaced_dir().0
                }
            };
            while let Some((dir_record, name)) = stack.pop() {
                if self.dir_ids[dir_record] != NONE {
                    parent = self.child_target(self.dir_ids[dir_record]);
                    continue;
                }
                let value = match parent {
                    META | SKIP | NONE => parent,
                    dir => {
                        let slot = &source.slots[dir_record];
                        let mut flags = DirFlags::empty();
                        if slot.reparse_tag != 0 && is_name_surrogate(slot.reparse_tag) {
                            flags = if slot.state & VOLUME_MOUNT != 0 {
                                DirFlags::MOUNT_SKIPPED
                            } else {
                                DirFlags::LINK_SKIPPED
                            };
                        } else if slot.si_attrs & ATTR_RECALL_ON_OPEN != 0 {
                            flags = DirFlags::CLOUD_SKIPPED;
                        }
                        let units = name_for_tree(source, &name, dir_record);
                        self.builder.add_dir(DirId(dir), &units, flags).0
                    }
                };
                self.dir_ids[dir_record] = value;
                parent = self.child_target(value);
            }
        }
    }

    fn place_files(&mut self, source: &MftTreeBuilder) {
        for record in 0..source.slots.len() {
            let slot = source.slots[record];
            if slot.state & IN_USE == 0 {
                continue;
            }
            let is_dir = slot.state & DIR != 0;
            if record as u64 == BAD_CLUS_RECORD {
                continue;
            }
            if is_metadata_record(record as u64) {
                if is_dir {
                    continue;
                }
                self.add_metadata(source, record, &slot);
                continue;
            }
            if is_dir {
                // Streams on folders are alternate data streams, except
                // under `$Extend`, which is all metadata.
                if self.dir_ids[record] == META {
                    self.add_metadata_bytes(slot.named_alloc);
                } else {
                    self.alternate_bytes += slot.named_alloc;
                }
                continue;
            }
            let names = source.names_of(record);
            let link = slot.reparse_tag != 0 && is_name_surrogate(slot.reparse_tag);
            let (alloc, logical) = if link {
                (0, 0)
            } else {
                (slot.alloc, slot.logical)
            };
            let flags = file_flags(slot.si_attrs);
            if names.is_empty() {
                self.unplaced += 1;
                let dir = self.unplaced_dir();
                let units = name_for_tree(source, &unnamed(), record);
                self.builder.add_file(dir, &units, alloc, logical, flags);
                self.alternate_bytes += slot.named_alloc;
                continue;
            }
            let mut owner_done = false;
            let mut counted_streams = false;
            for name in &names {
                let target = if source.parent_valid(name) {
                    self.child_target(self.dir_ids[name.parent as usize])
                } else {
                    NONE
                };
                if target == SKIP {
                    continue;
                }
                if target == META {
                    if !owner_done {
                        let total = alloc + slot.named_alloc;
                        let dir = self.metadata_dir();
                        let units = name_for_tree(source, name, record);
                        self.builder
                            .add_file(dir, &units, total, total, flags | FileFlags::SYSTEM);
                        self.metadata_bytes += total;
                        owner_done = true;
                        counted_streams = true;
                    }
                    continue;
                }
                let dir = if target == NONE {
                    self.unplaced += 1;
                    self.unplaced_dir()
                } else {
                    DirId(target)
                };
                let units = name_for_tree(source, name, record);
                if owner_done {
                    self.builder
                        .add_file(dir, &units, 0, 0, flags | FileFlags::HARDLINKED);
                } else {
                    self.builder.add_file(dir, &units, alloc, logical, flags);
                    owner_done = true;
                }
            }
            if owner_done && !counted_streams {
                self.alternate_bytes += slot.named_alloc;
            }
        }
    }

    fn add_metadata(&mut self, source: &MftTreeBuilder, record: usize, slot: &Slot) {
        let total = slot.alloc + slot.named_alloc;
        let name = source
            .names_of(record)
            .into_iter()
            .next()
            .unwrap_or_else(unnamed);
        let units = name_for_tree(source, &name, record);
        let dir = self.metadata_dir();
        self.builder.add_file(
            dir,
            &units,
            total,
            total,
            file_flags(slot.si_attrs) | FileFlags::SYSTEM,
        );
        self.metadata_bytes += total;
    }

    fn add_metadata_bytes(&mut self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let dir = self.metadata_dir();
        self.builder.add_dir_totals(dir, bytes, bytes, 0);
        self.metadata_bytes += bytes;
    }
}

/// A stand-in for a record without a usable name; [`name_for_tree`] names
/// it after the record number.
fn unnamed() -> PendingName {
    PendingName {
        parent: NONE,
        start: NONE,
        next: NONE,
        parent_seq: 0,
        namespace: 0,
        len: 0,
    }
}

fn name_for_tree(source: &MftTreeBuilder, name: &PendingName, record: usize) -> Vec<NameUnit> {
    if name.start == NONE {
        return units_from_str(&format!("record {record}"));
    }
    units_from_utf16(source.name_units(name))
}

#[cfg(test)]
mod tests {
    use super::super::facts::{FactName, Sizes};
    use super::*;
    use crate::scan::model::TreeSnapshot;

    fn name(parent: u64, parent_seq: u16, text: &str) -> FactName {
        FactName {
            parent,
            parent_seq,
            namespace: 1,
            name: text.encode_utf16().collect(),
        }
    }

    fn dir(frn: u64, parent: u64, text: &str) -> MftFact {
        MftFact {
            frn,
            seq: 1,
            is_dir: true,
            names: vec![name(parent, if parent == 5 { 5 } else { 1 }, text)],
            si_attrs: Some(0x10),
            ..MftFact::default()
        }
    }

    fn file(frn: u64, parent: u64, text: &str, alloc: u64, logical: u64) -> MftFact {
        MftFact {
            frn,
            seq: 1,
            names: vec![name(parent, if parent == 5 { 5 } else { 1 }, text)],
            unnamed: Some(Sizes { alloc, logical }),
            si_attrs: Some(0x20),
            ..MftFact::default()
        }
    }

    fn root() -> MftFact {
        MftFact {
            frn: 5,
            seq: 5,
            is_dir: true,
            names: vec![name(5, 5, ".")],
            ..MftFact::default()
        }
    }

    fn build(facts: Vec<MftFact>) -> (ScanTree, ScanReport) {
        let mut builder = MftTreeBuilder::new(
            Path::new("C:\\"),
            "vol",
            BuildLimits {
                notable_file_min: 1,
                ..BuildLimits::default()
            },
        );
        builder.push(MftFactBatch {
            records_read: facts.len() as u32,
            facts,
            ..MftFactBatch::default()
        });
        builder.finish()
    }

    fn snap(tree: &ScanTree) -> TreeSnapshot {
        tree.snapshot()
    }

    fn dir_named<'a>(
        snapshot: &'a TreeSnapshot,
        suffix: &str,
    ) -> &'a crate::scan::model::DirSnapshot {
        snapshot
            .dirs
            .iter()
            .find(|(path, _)| path.ends_with(suffix))
            .map(|(_, dir)| dir)
            .unwrap_or_else(|| panic!("no folder ending {suffix}: {:?}", snapshot.dirs.keys()))
    }

    #[test]
    fn folders_and_files_are_placed_under_their_parents() {
        let (tree, report) = build(vec![
            root(),
            dir(30, 5, "Users"),
            dir(31, 30, "me"),
            file(40, 31, "a.bin", 8192, 8000),
            file(41, 5, "top.txt", 4096, 10),
        ]);
        let snapshot = snap(&tree);
        assert_eq!(dir_named(&snapshot, "me").alloc, 8192);
        assert_eq!(dir_named(&snapshot, "Users").alloc, 8192);
        assert_eq!(tree.totals().alloc, 8192 + 4096);
        assert_eq!(report.source, ScanSource::NtfsMft);
        assert!(report.elevated);
        assert_eq!(tree.unreadable_count(), 0);
    }

    #[test]
    fn hard_links_count_once_with_a_deterministic_owner() {
        let mut linked = file(50, 31, "z.dll", 4096, 4000);
        linked.names.push(name(30, 1, "a.dll"));
        let (tree, _) = build(vec![root(), dir(30, 5, "A"), dir(31, 5, "B"), linked]);
        assert_eq!(tree.totals().alloc, 4096);
        assert_eq!(tree.totals().files, 2);
        let snapshot = snap(&tree);
        // Record 30 sorts before record 31, so A owns the bytes.
        assert_eq!(dir_named(&snapshot, "A").alloc, 4096);
        assert_eq!(dir_named(&snapshot, "B").alloc, 0);
        assert_eq!(dir_named(&snapshot, "B").files, 1);
        // The zero-byte second name is below the notable threshold.
        assert!(snapshot.files.iter().all(|f| f.path.ends_with("a.dll")));
    }

    #[test]
    fn mismatched_parents_and_cycles_land_in_unplaced() {
        let mut stale = file(60, 30, "orphan.txt", 4096, 1);
        stale.names[0].parent_seq = 9;
        let (tree, report) = build(vec![
            root(),
            dir(30, 5, "Live"),
            stale,
            dir(70, 71, "loopA"),
            dir(71, 70, "loopB"),
            file(72, 70, "inside.bin", 4096, 1),
        ]);
        let snapshot = snap(&tree);
        let unplaced = dir_named(&snapshot, UNPLACED_FOLDER);
        assert_eq!(unplaced.flags, DirFlags::UNPLACED.bits());
        assert_eq!(unplaced.alloc, 8192);
        assert_eq!(unplaced.dirs, 2);
        assert!(report.mft.unwrap().unplaced >= 2);
        assert_eq!(tree.totals().alloc, 8192);
    }

    #[test]
    fn links_are_skipped_and_their_children_dropped() {
        let mut junction = dir(30, 5, "Junction");
        junction.reparse_tag = Some(0xA000_0003);
        let mut mount = dir(31, 5, "Mounted");
        mount.reparse_tag = Some(0xA000_0003);
        mount.volume_mount = true;
        let mut symlink = file(32, 5, "link.txt", 4096, 4096);
        symlink.reparse_tag = Some(0xA000_000C);
        let (tree, _) = build(vec![
            root(),
            junction,
            mount,
            symlink,
            file(33, 30, "ghost.bin", 1 << 20, 1 << 20),
        ]);
        let snapshot = snap(&tree);
        assert_eq!(
            dir_named(&snapshot, "Junction").flags,
            DirFlags::LINK_SKIPPED.bits()
        );
        assert_eq!(
            dir_named(&snapshot, "Mounted").flags,
            DirFlags::MOUNT_SKIPPED.bits()
        );
        assert_eq!(tree.totals().alloc, 0);
        assert_eq!(tree.totals().files, 1);
    }

    #[test]
    fn metadata_goes_to_its_pseudo_folder_at_allocated_size() {
        let mut mft = file(0, 5, "$MFT", 1 << 20, 1 << 20);
        mft.si_attrs = Some(0x6);
        let mut bad_clus = file(8, 5, "$BadClus", 0, 0);
        bad_clus.named_alloc = 1 << 40;
        bad_clus.unnamed = Some(Sizes {
            alloc: 1 << 40,
            logical: 1 << 40,
        });
        let extend = dir(11, 5, "$Extend");
        let mut usn = file(40, 11, "$UsnJrnl", 0, 0);
        usn.names[0].parent_seq = 1;
        usn.named_alloc = 32 << 20;
        let (tree, report) = build(vec![
            root(),
            mft,
            bad_clus,
            extend,
            usn,
            file(41, 5, "user.txt", 4096, 1),
        ]);
        let snapshot = snap(&tree);
        let meta = dir_named(&snapshot, METADATA_FOLDER);
        assert_eq!(meta.flags, DirFlags::SYSTEM_METADATA.bits());
        assert_eq!(meta.alloc, (1 << 20) + (32 << 20));
        assert_eq!(meta.logical, meta.alloc);
        assert!(!snapshot.files.iter().any(|f| f.path.ends_with("$BadClus")));
        assert_eq!(report.metadata_bytes, Some(meta.alloc));
        assert_eq!(report.alternate_stream_bytes, Some(0));
        assert_eq!(tree.totals().alloc, meta.alloc + 4096);
    }

    #[test]
    fn dos_names_never_appear_and_streams_go_to_the_report() {
        let mut fact = file(30, 5, "LONGFI~1.TXT", 4096, 4000);
        fact.names[0].namespace = 2;
        fact.names.push(name(5, 5, "long file name.txt"));
        fact.named_alloc = 8192;
        let (tree, report) = build(vec![root(), fact]);
        let snapshot = snap(&tree);
        assert_eq!(snapshot.files.len(), 1);
        assert!(snapshot.files[0].path.ends_with("long file name.txt"));
        assert_eq!(report.alternate_stream_bytes, Some(8192));
        assert_eq!(tree.totals().alloc, 4096);
    }

    #[test]
    fn extensions_merge_into_their_base_or_are_dropped() {
        let base = MftFact {
            frn: 40,
            seq: 3,
            names: vec![name(5, 5, "frag.bin")],
            si_attrs: Some(0),
            ..MftFact::default()
        };
        let extension = MftFact {
            frn: 41,
            seq: 1,
            base: Some((40, 3)),
            unnamed: Some(Sizes {
                alloc: 1 << 20,
                logical: 1 << 20,
            }),
            names: vec![name(5, 5, "second name.bin")],
            ..MftFact::default()
        };
        let stale = MftFact {
            frn: 42,
            seq: 1,
            base: Some((40, 2)),
            unnamed: Some(Sizes {
                alloc: 99,
                logical: 99,
            }),
            ..MftFact::default()
        };
        let (tree, report) = build(vec![extension, stale, root(), base]);
        assert_eq!(tree.totals().alloc, 1 << 20);
        assert_eq!(tree.totals().files, 2);
        assert_eq!(report.mft.unwrap().dropped_extensions, 1);
    }

    #[test]
    fn cloud_wof_sparse_and_compressed_follow_the_walker_rules() {
        let mut cloud_dir = dir(30, 5, "OneDrive");
        cloud_dir.si_attrs = Some(ATTR_RECALL_ON_OPEN | 0x10);
        let mut placeholder = file(31, 30, "remote.docx", 0, 1 << 20);
        placeholder.si_attrs = Some(ATTR_RECALL_ON_DATA_ACCESS);
        let mut wof = file(32, 5, "app.exe", 0, 1 << 20);
        wof.reparse_tag = Some(IO_REPARSE_TAG_WOF);
        wof.wof_alloc = 300_000;
        let (tree, _) = build(vec![root(), cloud_dir, placeholder, wof]);
        let snapshot = snap(&tree);
        assert_eq!(
            dir_named(&snapshot, "OneDrive").flags,
            DirFlags::CLOUD_SKIPPED.bits()
        );
        let remote = snapshot
            .files
            .iter()
            .find(|f| f.path.ends_with("remote.docx"))
            .unwrap();
        assert_eq!(
            remote.flags & FileFlags::CLOUD.bits(),
            FileFlags::CLOUD.bits()
        );
        assert_eq!(remote.alloc, 0);
        let app = snapshot
            .files
            .iter()
            .find(|f| f.path.ends_with("app.exe"))
            .unwrap();
        assert_eq!(app.alloc, 300_000);
    }
}
