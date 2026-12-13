//! Deletion against real scratch trees under `temp/osops-tests/`.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::{link_dir, scratch, write};
use uplink_osops::delete::{schedule_at_restart, DeleteProgress, Deleter};
use uplink_osops::path::{EntryKind, LocalPath, PathError, SafeRoot};
use uplink_osops::ErrorCode;

fn local(path: &std::path::Path) -> LocalPath {
    LocalPath::parse(&path.to_string_lossy()).expect("valid local path")
}

fn remove(path: &std::path::Path) -> uplink_osops::delete::DeleteReport {
    let root = SafeRoot::open(&local(path)).expect("open target");
    let cancel = AtomicBool::new(false);
    let progress = |_: DeleteProgress| {};
    Deleter::new(&cancel, &progress)
        .with_retry_delays(vec![Duration::from_millis(10); 3])
        .remove(&root)
}

#[test]
fn a_nested_tree_with_a_read_only_file_is_removed() {
    let dir = scratch("nested");
    let target = dir.join("tree");
    write(&target.join("a/b/c/deep.bin"), 10_000);
    write(&target.join("a/top.txt"), 10);
    let read_only = target.join("a/b/locked.txt");
    write(&read_only, 5);
    let mut permissions = std::fs::metadata(&read_only).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&read_only, permissions).unwrap();

    let report = remove(&target);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.items, 7);
    assert!(report.bytes >= 10_000);
    assert!(!target.exists());
    assert!(dir.exists());
}

#[test]
fn a_link_inside_the_tree_is_removed_as_a_link() {
    let dir = scratch("inner-link");
    let outside = dir.join("outside");
    write(&outside.join("keep.txt"), 100);
    let target = dir.join("tree");
    write(&target.join("file.txt"), 1);
    if !link_dir(&outside, &target.join("escape")) {
        eprintln!("skipped: could not create a directory link");
        return;
    }
    let report = remove(&target);
    assert!(report.is_complete(), "{report:?}");
    assert!(!target.exists());
    assert!(
        outside.join("keep.txt").exists(),
        "the link target must survive"
    );
}

#[test]
fn a_link_in_an_ancestor_is_refused() {
    let dir = scratch("ancestor-link");
    let real = dir.join("real");
    write(&real.join("child.txt"), 1);
    let link = dir.join("via");
    if !link_dir(&real, &link) {
        eprintln!("skipped: could not create a directory link");
        return;
    }
    let error = SafeRoot::open(&local(&link.join("child.txt")))
        .err()
        .expect("must refuse");
    assert!(matches!(error, PathError::LinkInPath { .. }), "{error:?}");
    assert_eq!(error.code(), ErrorCode::Unsupported);
    assert!(real.join("child.txt").exists());
}

#[test]
fn a_link_as_the_target_is_opened_and_removed_as_the_link() {
    let dir = scratch("final-link");
    let real = dir.join("real");
    write(&real.join("keep.txt"), 1);
    let link = dir.join("link");
    if !link_dir(&real, &link) {
        eprintln!("skipped: could not create a directory link");
        return;
    }
    let root = SafeRoot::open(&local(&link)).expect("open link");
    assert_eq!(root.kind(), EntryKind::Link);
    let report = remove(&link);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.items, 1);
    assert!(std::fs::symlink_metadata(&link).is_err());
    assert!(real.join("keep.txt").exists());
}

#[test]
fn cancel_stops_with_partial_counts() {
    let dir = scratch("cancel");
    let target = dir.join("tree");
    for n in 0..40 {
        write(&target.join(format!("f{n:02}.txt")), 1);
    }
    let root = SafeRoot::open(&local(&target)).unwrap();
    let cancel = AtomicBool::new(false);
    let progress = |_: DeleteProgress| cancel.store(true, Ordering::Relaxed);
    let report = Deleter::new(&cancel, &progress).remove(&root);
    assert!(report.cancelled);
    assert!(report.items >= 1 && report.items < 40, "{report:?}");
    assert!(target.exists());
}

#[test]
fn a_missing_target_cannot_be_opened() {
    let dir = scratch("missing");
    let error = SafeRoot::open(&local(&dir.join("nothing-here")))
        .err()
        .unwrap();
    assert_eq!(error, PathError::NotFound);
}

#[cfg(windows)]
#[test]
fn a_file_held_without_delete_sharing_fails_in_use_while_the_rest_goes() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = scratch("held");
    let target = dir.join("tree");
    write(&target.join("free.txt"), 1);
    let held = target.join("sub/held.txt");
    write(&held, 1);
    // FILE_SHARE_READ only.
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&held)
        .unwrap();

    let report = remove(&target);
    assert_eq!(report.failures.total, 1, "{report:?}");
    let failure = &report.failures.items[0];
    assert_eq!(failure.code, ErrorCode::InUse);
    assert!(failure.path.ends_with("held.txt"), "{}", failure.path);
    assert!(!target.join("free.txt").exists());
    assert!(held.exists());
    drop(handle);
    let report = remove(&target);
    assert!(report.is_complete(), "{report:?}");
}

#[cfg(windows)]
#[test]
fn a_short_name_alias_does_not_match_the_requested_path() {
    // The policy normaliser refuses `PROGRA~1`-shaped names outright.
    let error = LocalPath::parse(r"C:\PROGRA~1\x").unwrap_err();
    assert_eq!(error.code(), ErrorCode::Unsupported);
}

#[cfg(target_os = "linux")]
#[test]
fn removal_at_restart_is_unsupported_on_linux() {
    let dir = scratch("restart");
    write(&dir.join("x.txt"), 1);
    let root = SafeRoot::open(&local(&dir.join("x.txt"))).unwrap();
    let error = schedule_at_restart(&root, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::Unsupported);
    assert!(
        error.message().contains("end the process") || error.message().contains("End the process")
    );
}

#[cfg(windows)]
#[test]
fn removal_at_restart_needs_an_elevated_caller() {
    // Scheduling writes PendingFileRenameOperations, which needs administrator
    // rights; unelevated it must fail per item without touching the files.
    let dir = scratch("restart");
    write(&dir.join("tree/x.txt"), 1);
    let root = SafeRoot::open(&local(&dir.join("tree"))).unwrap();
    let report = schedule_at_restart(&root, &AtomicBool::new(false)).expect("walk succeeds");
    if report.failures.total == 0 {
        eprintln!(
            "running elevated: scheduled {} entries; they are removed at the next restart",
            report.scheduled
        );
        return;
    }
    assert_eq!(report.scheduled, 0);
    assert_eq!(report.failures.items[0].code, ErrorCode::AccessDenied);
    assert!(dir.join("tree/x.txt").exists());
}
