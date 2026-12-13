//! Captures a synthetic NTFS volume's raw `$MFT` records and the walker's
//! per-folder totals as a test fixture. Run from an elevated console by
//! `scripts/fixtures/New-NtfsMftFixtures.ps1`, only on the fixture VHDX,
//! never on a real user volume.
//!
//! ```text
//! mft_capture <drive letter> <output path without extension>
//! ```

#[cfg(windows)]
fn main() {
    use std::path::Path;

    use uplink_osops::scan::ntfs::volume::NtfsVolume;
    use uplink_osops::scan::{
        no_progress, CancelToken, DirFlags, FileFlags, ScanOptions, ScanRoot, Scanner,
    };

    const MAX_RECORDS: u64 = 200_000;

    let mut args = std::env::args().skip(1);
    let (Some(letter), Some(out)) = (args.next(), args.next()) else {
        eprintln!("usage: mft_capture <drive letter> <output path without extension>");
        std::process::exit(2);
    };
    let letter = letter.trim_end_matches([':', '\\']).to_uppercase();
    let root = format!("{letter}:\\");
    let device = format!(r"\\.\{letter}:");
    let volume = match NtfsVolume::open_device(&device, Path::new(&root), "fixture") {
        Ok(volume) => volume,
        Err(error) => {
            eprintln!("{}", error.reason());
            std::process::exit(1);
        }
    };
    let layout = volume.layout();
    if layout.record_count > MAX_RECORDS {
        eprintln!("{} records is too many for a fixture", layout.record_count);
        std::process::exit(1);
    }
    let raw = volume
        .read_records(0, layout.record_count)
        .unwrap_or_else(|error| {
            eprintln!("{}", error.reason());
            std::process::exit(1);
        });
    std::fs::write(format!("{out}.mft"), &raw).expect("write records");

    let walked = Scanner::scan(
        ScanOptions {
            notable_file_min: 1,
            ..ScanOptions::for_roots(vec![ScanRoot::new(&root, "fixture")])
        },
        CancelToken::new(),
        no_progress(),
    )
    .expect("walk the fixture volume");
    let snapshot = walked.tree.snapshot();
    // Left out, as documented differences between the sources: folders
    // holding a hard link (the bytes may sit under another name), folders
    // above anything the walker could not read or did not descend, and the
    // root, which the MFT source also gives the metadata pseudo-folder.
    let skipped =
        (DirFlags::UNREADABLE | DirFlags::CLOUD_SKIPPED | DirFlags::PARTIAL | DirFlags::ERROR)
            .bits();
    let mut excluded: Vec<&str> = snapshot
        .files
        .iter()
        .filter(|file| file.flags & FileFlags::HARDLINKED.bits() != 0)
        .map(|file| file.path.as_str())
        .collect();
    excluded.extend(
        snapshot
            .dirs
            .iter()
            .filter(|(_, dir)| dir.flags & skipped != 0)
            .map(|(path, _)| path.as_str()),
    );
    let dirs: serde_json::Map<String, serde_json::Value> = snapshot
        .dirs
        .iter()
        .filter(|(path, _)| path.as_str() != root)
        .filter(|(path, _)| !excluded.iter().any(|item| item.starts_with(path.as_str())))
        .map(|(path, dir)| {
            (
                path.clone(),
                serde_json::json!([dir.alloc, dir.logical, dir.files]),
            )
        })
        .collect();
    let expected = serde_json::json!({
        "record_size": layout.record_size,
        "root": root,
        "dirs": dirs,
    });
    std::fs::write(
        format!("{out}.json"),
        serde_json::to_vec_pretty(&expected).expect("encode"),
    )
    .expect("write expected tree");
    println!("captured {} records to {out}.mft", layout.record_count);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("mft_capture runs on Windows only");
    std::process::exit(2);
}
