//! Robustness and memory tests for the NTFS MFT parser and builder: a
//! seeded mutation harness over synthetic records, a structured attribute
//! header generator, a memory budget check and the captured fixtures.
#![allow(clippy::unwrap_used)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use uplink_osops::scan::ntfs::facts::{fact_from_record, FactName, MftFact, MftFactBatch, Sizes};
use uplink_osops::scan::ntfs::fixture::RecordBuilder;
use uplink_osops::scan::ntfs::record::Geometry;
use uplink_osops::scan::ntfs::MftTreeBuilder;
use uplink_osops::scan::BuildLimits;

/// Counts live heap bytes, their peak and the largest single request.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static LARGEST: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        LARGEST.fetch_max(layout.size(), Ordering::Relaxed);
        // SAFETY: forwards the caller's layout to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: `ptr` came from `alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The counters are process-wide, so tests that read them run one at a
/// time.
static SERIAL: Mutex<()> = Mutex::new(());

/// xorshift64*: deterministic and dependency-free.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn corpus() -> Vec<(usize, Vec<u8>)> {
    let mut records = Vec::new();
    for size in [1024usize, 4096] {
        records.push((
            size,
            RecordBuilder::new(size, 40)
                .standard_info(0x20)
                .file_name(5, 5, 3, "document.txt")
                .resident_data(b"some resident content")
                .build(),
        ));
        records.push((
            size,
            RecordBuilder::new(size, 41)
                .dir()
                .standard_info(0x10)
                .file_name(5, 5, 1, "folder")
                .file_name(5, 5, 2, "FOLDER~1")
                .build(),
        ));
        records.push((
            size,
            RecordBuilder::new(size, 42)
                .standard_info(0x200)
                .file_name(30, 1, 1, "sparse.vhdx")
                .non_resident_data(None, 0, 1 << 30, 1 << 30, Some(1 << 20))
                .non_resident_data(Some("Zone.Identifier"), 0, 4096, 26, None)
                .build(),
        ));
        records.push((
            size,
            RecordBuilder::new(size, 43)
                .base(42, 1)
                .non_resident_data(None, 4096, 1 << 30, 1 << 30, None)
                .build(),
        ));
        records.push((
            size,
            RecordBuilder::new(size, 44)
                .dir()
                .file_name(5, 5, 1, "junction")
                .reparse(0xA000_0003, &[0u8; 24])
                .build(),
        ));
    }
    records
}

fn mutate(rng: &mut Rng, record: &mut Vec<u8>) {
    let len = record.len();
    if len < 0x40 {
        // Already truncated past the header; only flip bits.
        if len > 0 {
            let at = rng.below(len);
            record[at] ^= 1 << rng.below(8);
        }
        return;
    }
    match rng.below(7) {
        0 => {
            let at = rng.below(len);
            record[at] ^= 1 << rng.below(8);
        }
        1 => {
            for _ in 0..1 + rng.below(8) {
                let at = rng.below(len);
                record[at] = rng.next() as u8;
            }
        }
        2 => record.truncate(rng.below(len)),
        3 => {
            // Attribute length or offset fields to extremes.
            let first = u16::from_le_bytes([record[0x14], record[0x15]]) as usize;
            let at = (first + [4, 0x0A, 0x10, 0x14, 0x20][rng.below(5)]).min(len - 4);
            let value: u32 = [0, 1, 7, 0xFFFF, 0xFFFF_FFFF, len as u32][rng.below(6)];
            record[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        4 => {
            // Header size and offset fields.
            let at = [0x04, 0x06, 0x14, 0x18, 0x1C][rng.below(5)];
            let value: u16 = [0, 1, 0xFFFF, 0x30, 0x200][rng.below(5)];
            record[at..at + 2].copy_from_slice(&value.to_le_bytes());
        }
        5 => {
            // Update sequence corruption.
            let at = 0x30 + 2 * rng.below(4);
            record[at] = rng.next() as u8;
        }
        _ => {
            // A block tail no longer matching the sequence number.
            let block = rng.below((len / 512).max(1));
            let at = (block + 1) * 512 - 1;
            if at < len {
                record[at] ^= 0x5A;
            }
        }
    }
}

fn run_mutations(iterations: u64, seed: u64) {
    let corpus = corpus();
    let mut rng = Rng(seed);
    LARGEST.store(0, Ordering::Relaxed);
    for _ in 0..iterations {
        let (size, original) = &corpus[rng.below(corpus.len())];
        let mut record = original.clone();
        for _ in 0..1 + rng.below(3) {
            if record.is_empty() {
                break;
            }
            mutate(&mut rng, &mut record);
        }
        // Every outcome is a value: a fact, `None` or a typed error.
        let _ = fact_from_record(40, &mut record, Geometry::new(*size));
    }
    let largest = LARGEST.load(Ordering::Relaxed);
    assert!(largest <= 64 * 1024, "largest allocation {largest} bytes");
}

#[test]
fn mutated_records_never_panic_or_allocate_past_the_cap() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let started = Instant::now();
    run_mutations(100_000, 0x5EED_1234_ABCD_0001);
    let budget = if cfg!(debug_assertions) {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(5)
    };
    assert!(started.elapsed() < budget, "{:?}", started.elapsed());
}

#[test]
#[ignore = "long run for release candidates"]
fn mutated_records_long_run() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    run_mutations(10_000_000, 0x0DDB_A11C_0FFE_E002);
}

#[test]
fn generated_attribute_headers_are_handled() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rng = Rng(0xA77E_0003);
    for _ in 0..20_000 {
        let mut attribute = vec![0u8; 8 * (3 + rng.below(30))];
        let len = attribute.len();
        let kind: u32 =
            [0x10, 0x20, 0x30, 0x80, 0xB0, 0xC0, 0x100, rng.next() as u32][rng.below(8)];
        attribute[0..4].copy_from_slice(&kind.to_le_bytes());
        let declared: u32 = [len as u32, (len + 8) as u32, rng.next() as u32 & 0x3F8][rng.below(3)];
        attribute[4..8].copy_from_slice(&declared.to_le_bytes());
        attribute[8] = (rng.below(2)) as u8;
        attribute[9] = rng.next() as u8;
        let name_offset = rng.next() as u16 & 0x1FF;
        attribute[0x0A..0x0C].copy_from_slice(&name_offset.to_le_bytes());
        attribute[0x0C..0x0E].copy_from_slice(&(rng.next() as u16).to_le_bytes());
        for byte in attribute.iter_mut().skip(0x10) {
            *byte = rng.next() as u8;
        }
        let size = [1024, 4096][rng.below(2)];
        let mut record = RecordBuilder::new(size, 50)
            .file_name(5, 5, 1, "x")
            .raw_attribute(attribute)
            .build();
        let _ = fact_from_record(50, &mut record, Geometry::new(size));
    }
}

#[test]
fn a_million_record_fact_stream_builds_within_the_memory_budget() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let mut builder = MftTreeBuilder::new(Path::new("C:\\"), "vol", BuildLimits::default());
    builder.reserve_records(1_000_000);
    let dirs = 100_000u64;
    let total = 1_000_000u64;
    let mut batch = MftFactBatch::default();
    for frn in 0..total {
        let is_dir = frn < dirs + 24 && frn >= 24 || frn == 5;
        let parent = if frn == 5 || frn < 24 {
            5
        } else if is_dir {
            if frn < 24 + 10 {
                5
            } else {
                24 + (frn - 24) / 10 - 1
            }
        } else {
            24 + frn % dirs
        };
        let parent_seq = if parent == 5 { 5 } else { 1 };
        let name = if is_dir {
            format!("folder-{frn:07}")
        } else {
            format!("file-{frn:07}.dat")
        };
        batch.facts.push(MftFact {
            frn,
            seq: if frn == 5 { 5 } else { 1 },
            is_dir,
            names: vec![FactName {
                parent,
                parent_seq,
                namespace: 1,
                name: name.encode_utf16().collect(),
            }],
            unnamed: (!is_dir).then_some(Sizes {
                alloc: if frn % 8 == 0 { 2 << 20 } else { 4096 },
                logical: 4000,
            }),
            si_attrs: Some(0x20),
            ..MftFact::default()
        });
        if batch.facts.len() == 4096 {
            builder.push(std::mem::take(&mut batch));
        }
    }
    builder.push(batch);
    let (tree, _) = builder.finish();
    let peak = PEAK.load(Ordering::Relaxed) - baseline;
    assert!(peak <= 150 * 1024 * 1024, "builder peak {peak} bytes");
    assert!(
        tree.memory_bytes() <= 80 * 1024 * 1024,
        "{}",
        tree.memory_bytes()
    );
    assert!(tree.totals().files >= 890_000, "{:?}", tree.totals());
}

/// Captured fixtures (`tests/fixtures/mft/<name>.mft` raw records plus
/// `<name>.json` with the walker's per-folder totals) must build the same
/// totals. Skips when no fixtures have been captured yet.
#[test]
fn captured_fixtures_match_the_walker() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mft");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        eprintln!("skipped: no captured MFT fixtures in {}", dir.display());
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "mft") {
            continue;
        }
        let expected: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path.with_extension("json")).unwrap()).unwrap();
        let record_size = expected["record_size"].as_u64().unwrap() as usize;
        let mut raw = std::fs::read(&path).unwrap();
        let mut builder = MftTreeBuilder::new(
            Path::new(expected["root"].as_str().unwrap()),
            "fixture",
            BuildLimits::default(),
        );
        let batch = uplink_osops::scan::ntfs::facts::parse_chunk(
            &mut raw,
            0,
            Geometry::new(record_size),
            &[],
        );
        builder.push(batch);
        let (tree, _) = builder.finish();
        let snapshot = tree.snapshot();
        let mut differences = Vec::new();
        for (folder, totals) in expected["dirs"].as_object().unwrap() {
            let alloc = totals[0].as_u64().unwrap();
            let logical = totals[1].as_u64().unwrap();
            let files = totals[2].as_u64().unwrap();
            match snapshot.dirs.get(folder) {
                Some(dir)
                    if dir.alloc == alloc
                        && dir.logical == logical
                        && u64::from(dir.files) == files => {}
                other => differences.push(format!(
                    "{folder}: walker {alloc}/{logical}/{files}, mft {other:?}"
                )),
            }
        }
        assert!(
            differences.is_empty(),
            "{}: {differences:#?}",
            path.display()
        );
    }
}
