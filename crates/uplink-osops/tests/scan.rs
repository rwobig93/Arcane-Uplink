//! The walker on a real folder tree under `<repo>/temp/osops-tests/`.
#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;

use uplink_osops::scan::{
    no_progress, CancelToken, DirFlags, NodeRef, ScanOptions, ScanRoot, ScanTree, Scanner,
};

fn scan(root: &Path) -> ScanTree {
    let options = ScanOptions {
        notable_file_min: 1,
        background_priority: false,
        ..ScanOptions::for_roots(vec![ScanRoot::new(root, "test")])
    };
    Scanner::scan(options, CancelToken::new(), no_progress())
        .expect("scan")
        .tree
}

fn child(tree: &ScanTree, name: &str) -> uplink_osops::scan::DirId {
    let root = tree.root_ids()[0];
    tree.children(root)
        .into_iter()
        .find(|id| tree.display_name(*id) == name)
        .unwrap_or_else(|| panic!("no folder {name}"))
}

#[test]
fn totals_match_the_files_created() {
    let root = common::scratch("scan-totals");
    let sizes = [5000usize, 12_000, 70_000, 4096];
    common::write(&root.join("a").join("one.bin"), sizes[0]);
    common::write(&root.join("a").join("deep").join("two.bin"), sizes[1]);
    common::write(&root.join("b").join("three.log"), sizes[2]);
    common::write(&root.join("four.txt"), sizes[3]);
    let tree = scan(&root);
    let totals = tree.totals();
    let logical: u64 = sizes.iter().map(|s| *s as u64).sum();
    assert_eq!(totals.logical, logical);
    assert_eq!(totals.files, 4);
    assert_eq!(totals.dirs, 4);
    // Allocation rounds each file up to the cluster size (at most 64 KiB).
    let ceiling: u64 = sizes
        .iter()
        .map(|s| (*s as u64).next_multiple_of(64 * 1024))
        .sum();
    assert!(
        totals.alloc >= logical && totals.alloc <= ceiling,
        "{totals:?}"
    );
    let a = child(&tree, "a");
    assert_eq!(tree.node(a).logical, (sizes[0] + sizes[1]) as u64);
    assert_eq!(tree.node(a).dirs, 1);
}

#[test]
fn a_link_out_of_the_tree_adds_nothing() {
    let root = common::scratch("scan-link");
    let outside = common::scratch("scan-link-target");
    common::write(&outside.join("big.bin"), 200_000);
    common::write(&root.join("own.bin"), 10_000);
    if !common::link_dir(&outside, &root.join("link")) {
        eprintln!("skipped: the link could not be created");
        return;
    }
    let tree = scan(&root);
    assert_eq!(tree.totals().logical, 10_000);
    let link_flags = tree
        .children(tree.root_ids()[0])
        .into_iter()
        .map(|id| tree.node(id).flags)
        .collect::<Vec<_>>();
    if cfg!(windows) {
        assert_eq!(link_flags, [DirFlags::LINK_SKIPPED]);
    } else {
        // A Linux symlink is counted as a zero-byte file.
        assert!(link_flags.is_empty());
        assert_eq!(tree.totals().files, 2);
    }
}

#[test]
fn a_hard_link_pair_counts_once() {
    let root = common::scratch("scan-hardlink");
    common::write(&root.join("a").join("data.bin"), 100_000);
    std::fs::create_dir_all(root.join("b")).unwrap();
    std::fs::hard_link(
        root.join("a").join("data.bin"),
        root.join("b").join("same.bin"),
    )
    .expect("hard link");
    let tree = scan(&root);
    assert_eq!(tree.totals().logical, 100_000);
    assert_eq!(tree.totals().files, 2);
}

#[test]
fn a_sparse_file_allocates_far_below_its_length() {
    let root = common::scratch("scan-sparse");
    let path = root.join("sparse.bin");
    let file = std::fs::File::create(&path).unwrap();
    if !make_sparse(&file) {
        eprintln!("skipped: the file system refused sparse files");
        return;
    }
    file.set_len(64 * 1024 * 1024).unwrap();
    drop(file);
    if !kept_sparse(&path) {
        eprintln!("skipped: the file system did not keep the file sparse");
        return;
    }
    let tree = scan(&root);
    let totals = tree.totals();
    assert_eq!(totals.logical, 64 * 1024 * 1024);
    assert!(totals.alloc < 1024 * 1024, "{totals:?}");
}

#[cfg(windows)]
fn make_sparse(file: &std::fs::File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    use windows::Win32::System::IO::DeviceIoControl;
    let mut returned = 0u32;
    // SAFETY: the handle is open for the duration of the call; no buffers.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            FSCTL_SET_SPARSE,
            None,
            0,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .is_ok()
}

#[cfg(not(windows))]
fn make_sparse(_file: &std::fs::File) -> bool {
    true
}

/// Whether the file system kept the file sparse; some (bind mounts and
/// network or overlay volumes) allocate the full length on `set_len`.
#[cfg(unix)]
fn kept_sparse(path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).unwrap();
    meta.blocks() * 512 < meta.len() / 2
}

#[cfg(not(unix))]
fn kept_sparse(_path: &std::path::Path) -> bool {
    true
}

#[test]
fn subtract_after_a_delete_matches_a_fresh_scan() {
    let root = common::scratch("scan-subtract");
    common::write(&root.join("keep").join("k.bin"), 30_000);
    common::write(&root.join("drop").join("inner").join("d.bin"), 50_000);
    common::write(&root.join("drop").join("e.bin"), 7_000);
    let mut tree = scan(&root);
    let gone = child(&tree, "drop");
    std::fs::remove_dir_all(root.join("drop")).unwrap();
    tree.subtract(NodeRef::Dir(gone));
    let fresh = scan(&root);
    assert_eq!(tree.snapshot().dirs, fresh.snapshot().dirs);
    assert_eq!(tree.totals(), fresh.totals());
}

#[test]
fn rescan_merges_a_changed_folder() {
    let root = common::scratch("scan-rescan");
    common::write(&root.join("sub").join("old.bin"), 10_000);
    common::write(&root.join("other.bin"), 1_000);
    let mut tree = scan(&root);
    common::write(&root.join("sub").join("new.bin"), 40_000);
    let sub = child(&tree, "sub");
    Scanner::rescan(
        &mut tree,
        sub,
        ScanOptions {
            notable_file_min: 1,
            ..ScanOptions::default()
        },
        CancelToken::new(),
        no_progress(),
    )
    .unwrap();
    assert_eq!(tree.node(sub).logical, 50_000);
    assert_eq!(tree.totals().logical, 51_000);
    assert_eq!(tree.snapshot().dirs, scan(&root).snapshot().dirs);
}
