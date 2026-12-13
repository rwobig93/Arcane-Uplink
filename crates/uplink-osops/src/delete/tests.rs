//! The OS-neutral walk, driven by an in-memory file system.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dir,
    File(u64),
    /// Held open by another program: every removal fails `InUse`.
    Locked,
    /// Held briefly: the first `n` removals fail `InUse`.
    Busy(u32),
}

struct FakeFs<'c> {
    nodes: BTreeMap<String, Kind>,
    cancel_after: Option<(u64, &'c AtomicBool)>,
    removed: u64,
}

impl<'c> FakeFs<'c> {
    fn new(paths: &[(&str, Kind)]) -> Self {
        Self {
            nodes: paths.iter().map(|(p, k)| (p.to_string(), *k)).collect(),
            cancel_after: None,
            removed: 0,
        }
    }

    fn open(&self, path: &str) -> Result<Opened<String, String>, OpFailure> {
        Ok(match self.nodes.get(path) {
            None => Opened::Gone,
            Some(Kind::Dir) => Opened::Dir(path.to_string()),
            Some(Kind::File(bytes)) => Opened::Leaf(path.to_string(), *bytes),
            Some(Kind::Locked | Kind::Busy(_)) => Opened::Leaf(path.to_string(), 1),
        })
    }

    fn note_removed(&mut self) {
        self.removed += 1;
        if let Some((after, flag)) = self.cancel_after {
            if self.removed >= after {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }
}

impl Backend for RefCell<FakeFs<'_>> {
    type Dir = String;
    type Leaf = String;
    type Name = String;

    fn open_root(&mut self) -> Result<Opened<String, String>, OpFailure> {
        self.borrow().open("/t")
    }

    fn list(&mut self, dir: &String) -> Result<Vec<String>, OpFailure> {
        let prefix = format!("{dir}/");
        Ok(self
            .borrow()
            .nodes
            .keys()
            .filter_map(|p| p.strip_prefix(&prefix))
            .filter(|rest| !rest.contains('/'))
            .map(str::to_string)
            .collect())
    }

    fn open_child(
        &mut self,
        dir: &String,
        name: &String,
    ) -> Result<Opened<String, String>, OpFailure> {
        self.borrow().open(&format!("{dir}/{name}"))
    }

    fn remove_leaf(&mut self, _parent: Option<&String>, leaf: &String) -> Result<(), OpFailure> {
        let mut fs = self.borrow_mut();
        match fs.nodes.get(leaf).copied() {
            Some(Kind::Locked) => return Err(OpFailure::of(ErrorCode::InUse)),
            Some(Kind::Busy(n)) if n > 0 => {
                fs.nodes.insert(leaf.clone(), Kind::Busy(n - 1));
                return Err(OpFailure::of(ErrorCode::InUse));
            }
            _ => {}
        }
        fs.nodes.remove(leaf);
        fs.note_removed();
        Ok(())
    }

    fn remove_dir(&mut self, _parent: Option<&String>, dir: &String) -> Result<(), DirRemoveError> {
        let mut fs = self.borrow_mut();
        let prefix = format!("{dir}/");
        if fs.nodes.keys().any(|p| p.starts_with(&prefix)) {
            return Err(DirRemoveError::NotEmpty);
        }
        fs.nodes.remove(dir);
        fs.note_removed();
        Ok(())
    }

    fn child_path(&self, dir_path: &str, name: &String) -> String {
        format!("{dir_path}/{name}")
    }
}

fn run(fs: &mut RefCell<FakeFs<'_>>, cancel: &AtomicBool) -> (DeleteReport, Vec<DeleteProgress>) {
    let seen = RefCell::new(Vec::new());
    let progress = |p: DeleteProgress| seen.borrow_mut().push(p);
    let deleter =
        Deleter::new(cancel, &progress).with_retry_delays(vec![Duration::from_millis(1); 3]);
    let report = Walker::new(&deleter).run(fs, "/t");
    (report, seen.into_inner())
}

#[test]
fn a_nested_tree_is_removed_depth_first() {
    let mut fs = RefCell::new(FakeFs::new(&[
        ("/t", Kind::Dir),
        ("/t/a", Kind::Dir),
        ("/t/a/b", Kind::Dir),
        ("/t/a/b/f1", Kind::File(4096)),
        ("/t/a/f2", Kind::File(8192)),
        ("/t/f3", Kind::File(0)),
    ]));
    let cancel = AtomicBool::new(false);
    let (report, progress) = run(&mut fs, &cancel);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.items, 6);
    assert_eq!(report.bytes, 12_288);
    assert!(fs.borrow().nodes.is_empty());
    let last = progress.last().unwrap();
    assert_eq!((last.items, last.current.as_deref()), (6, None));
}

#[test]
fn a_single_file_target_is_removed() {
    let mut fs = RefCell::new(FakeFs::new(&[("/t", Kind::File(512))]));
    let (report, _) = run(&mut fs, &AtomicBool::new(false));
    assert_eq!((report.items, report.bytes), (1, 512));
}

#[test]
fn a_missing_target_is_not_a_failure() {
    let mut fs = RefCell::new(FakeFs::new(&[]));
    let (report, _) = run(&mut fs, &AtomicBool::new(false));
    assert!(report.is_complete());
    assert_eq!(report.items, 0);
}

#[test]
fn a_locked_file_fails_in_use_while_the_rest_is_removed() {
    let mut fs = RefCell::new(FakeFs::new(&[
        ("/t", Kind::Dir),
        ("/t/a", Kind::Dir),
        ("/t/a/locked", Kind::Locked),
        ("/t/a/free", Kind::File(1)),
        ("/t/b", Kind::File(1)),
    ]));
    let (report, _) = run(&mut fs, &AtomicBool::new(false));
    assert_eq!(report.failures.total, 1, "{report:?}");
    let failure = &report.failures.items[0];
    assert_eq!(
        (failure.path.as_str(), failure.code),
        ("/t/a/locked", ErrorCode::InUse)
    );
    assert_eq!(report.items, 2);
    let left: Vec<_> = fs.borrow().nodes.keys().cloned().collect();
    assert_eq!(left, ["/t", "/t/a", "/t/a/locked"]);
}

#[test]
fn a_briefly_held_file_is_retried() {
    let mut fs = RefCell::new(FakeFs::new(&[
        ("/t", Kind::Dir),
        ("/t/busy", Kind::Busy(2)),
    ]));
    let (report, _) = run(&mut fs, &AtomicBool::new(false));
    assert!(report.is_complete(), "{report:?}");
    let mut fs = RefCell::new(FakeFs::new(&[
        ("/t", Kind::Dir),
        ("/t/busy", Kind::Busy(4)),
    ]));
    let (report, _) = run(&mut fs, &AtomicBool::new(false));
    assert_eq!(report.failures.total, 1);
}

#[test]
fn cancel_stops_and_reports_partial_counts() {
    let cancel = AtomicBool::new(false);
    let mut nodes = vec![("/t".to_string(), Kind::Dir)];
    for n in 0..50 {
        nodes.push((format!("/t/f{n:02}"), Kind::File(10)));
    }
    let refs: Vec<(&str, Kind)> = nodes.iter().map(|(p, k)| (p.as_str(), *k)).collect();
    let mut fs = RefCell::new(FakeFs::new(&refs));
    fs.get_mut().cancel_after = Some((7, &cancel));
    let (report, _) = run(&mut fs, &cancel);
    assert!(report.cancelled);
    assert_eq!((report.items, report.bytes), (7, 70));
    assert_eq!(fs.borrow().nodes.len(), 44);
}

#[test]
fn failures_are_capped_but_counted() {
    let mut nodes = vec![("/t".to_string(), Kind::Dir)];
    for n in 0..130 {
        nodes.push((format!("/t/l{n:03}"), Kind::Locked));
    }
    let refs: Vec<(&str, Kind)> = nodes.iter().map(|(p, k)| (p.as_str(), *k)).collect();
    let mut fs = RefCell::new(FakeFs::new(&refs));
    let seen = RefCell::new(Vec::new());
    let progress = |p: DeleteProgress| seen.borrow_mut().push(p);
    let cancel = AtomicBool::new(false);
    let deleter = Deleter::new(&cancel, &progress).with_retry_delays(Vec::new());
    let report = Walker::new(&deleter).run(&mut fs, "/t");
    assert_eq!(report.failures.items.len(), crate::error::MAX_FAILURES);
    assert_eq!(report.failures.total, 130);
}

#[test]
fn mount_crossing_prefers_the_mount_id() {
    let root = MountKey {
        dev: 8,
        mount_id: Some(30),
    };
    assert!(!root.crosses_into(MountKey {
        dev: 8,
        mount_id: Some(30)
    }));
    // A bind mount of the same file system: same device, different mount.
    assert!(root.crosses_into(MountKey {
        dev: 8,
        mount_id: Some(31)
    }));
    assert!(root.crosses_into(MountKey {
        dev: 9,
        mount_id: None
    }));
    assert!(!MountKey {
        dev: 8,
        mount_id: None
    }
    .crosses_into(MountKey {
        dev: 8,
        mount_id: Some(31)
    }));
}
