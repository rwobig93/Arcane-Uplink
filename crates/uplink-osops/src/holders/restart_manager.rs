//! The OS-neutral half of the Windows Restart Manager lookup: which files go
//! into which session, how holders from several sessions merge, and a guard
//! that always ends the session. The calls themselves sit behind
//! [`RestartManagerApi`] so this logic is tested on every host.
//!
//! Restart Manager accepts files only (a registered folder fails the whole
//! `RmGetList` with access denied) and does not say which registered file a
//! process holds, so each explicitly chosen file gets its own session while
//! files found inside a folder are registered 1,000 per session and reported
//! as "one or more files in" that folder.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::path::EntryKind;

use super::MAX_PATHS_PER_HOLDER;

pub const BATCH_SIZE: usize = 1_000;
/// Up to this many chosen files get a session each; more are batched.
const EXACT_FILE_SESSIONS: usize = 20;

/// One process reported by `RmGetList`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RmEntry {
    pub pid: u32,
    /// FILETIME ticks.
    pub start_filetime: u64,
    pub app_name: String,
    pub service: Option<String>,
    pub critical: bool,
}

/// The Restart Manager calls, failing with the Win32 error code.
pub trait RestartManagerApi {
    fn start(&self) -> Result<u32, u32>;
    fn register(&self, session: u32, files: &[String]) -> Result<(), u32>;
    fn get_list(&self, session: u32) -> Result<Vec<RmEntry>, u32>;
    fn end(&self, session: u32);
}

/// Ends the session on every path out, including early returns and panics.
struct Session<'a, R: RestartManagerApi + ?Sized> {
    rm: &'a R,
    handle: u32,
}

impl<R: RestartManagerApi + ?Sized> Drop for Session<'_, R> {
    fn drop(&mut self) {
        self.rm.end(self.handle);
    }
}

/// What to do with one requested target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetAction {
    Register,
    /// A folder: register the files inside it, never the folder itself.
    Walk,
    /// A link holds nothing open itself.
    Skip,
}

pub fn target_action(kind: EntryKind) -> TargetAction {
    match kind {
        EntryKind::File => TargetAction::Register,
        EntryKind::Directory => TargetAction::Walk,
        EntryKind::Link => TargetAction::Skip,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchLabel {
    /// One chosen file.
    Exact,
    /// Files found inside this folder.
    Folder(String),
    /// Several chosen files.
    Selection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub files: Vec<String>,
    pub label: BatchLabel,
}

impl Batch {
    /// What to list under a holder found in this batch.
    pub fn describe(&self) -> String {
        match (&self.label, self.files.as_slice()) {
            (_, [only]) => only.clone(),
            (BatchLabel::Folder(folder), _) => format!("One or more files in {folder}"),
            _ => "One or more of the selected files".to_string(),
        }
    }
}

/// Collects files into sessions, up to a file cap.
#[derive(Debug, Clone)]
pub struct BatchPlanner {
    chosen: Vec<String>,
    folder_batches: Vec<Batch>,
    cap: usize,
    files: usize,
    truncated: bool,
}

impl BatchPlanner {
    pub fn new(cap: usize) -> Self {
        Self {
            chosen: Vec::new(),
            folder_batches: Vec::new(),
            cap,
            files: 0,
            truncated: false,
        }
    }

    /// Adds a file; `folder` is the chosen folder it was found in, `None`
    /// for a file the user chose. Returns `false` once the cap is reached.
    pub fn add_file(&mut self, path: String, folder: Option<&str>) -> bool {
        if self.files >= self.cap {
            self.truncated = true;
            return false;
        }
        self.files += 1;
        match folder {
            None => self.chosen.push(path),
            Some(folder) => {
                let label = BatchLabel::Folder(folder.to_string());
                match self.folder_batches.last_mut() {
                    Some(batch) if batch.label == label && batch.files.len() < BATCH_SIZE => {
                        batch.files.push(path)
                    }
                    _ => self.folder_batches.push(Batch {
                        files: vec![path],
                        label,
                    }),
                }
            }
        }
        true
    }

    pub fn is_full(&self) -> bool {
        self.files >= self.cap
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub fn file_count(&self) -> usize {
        self.files
    }

    pub fn into_batches(self) -> Vec<Batch> {
        let mut batches = if self.chosen.len() <= EXACT_FILE_SESSIONS {
            self.chosen
                .into_iter()
                .map(|file| Batch {
                    files: vec![file],
                    label: BatchLabel::Exact,
                })
                .collect()
        } else {
            self.chosen
                .chunks(BATCH_SIZE)
                .map(|chunk| Batch {
                    files: chunk.to_vec(),
                    label: BatchLabel::Selection,
                })
                .collect::<Vec<_>>()
        };
        batches.extend(self.folder_batches);
        batches
    }
}

/// A holder merged over every session that reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedHolder {
    pub entry: RmEntry,
    pub services: Vec<String>,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchOutcome {
    pub holders: Vec<MergedHolder>,
    /// Files in sessions that failed.
    pub failed_files: u64,
}

/// Runs one session per batch and merges holders by `(pid, start)`.
pub fn query_batches<R: RestartManagerApi + ?Sized>(
    rm: &R,
    batches: &[Batch],
    cancel: &AtomicBool,
) -> BatchOutcome {
    let mut merged: BTreeMap<(u32, u64), MergedHolder> = BTreeMap::new();
    let mut failed_files = 0u64;
    for batch in batches {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let entries = run_session(rm, &batch.files);
        let Ok(entries) = entries else {
            failed_files += batch.files.len() as u64;
            continue;
        };
        let description = batch.describe();
        for entry in entries {
            let holder = merged
                .entry((entry.pid, entry.start_filetime))
                .or_insert_with(|| MergedHolder {
                    entry: entry.clone(),
                    services: Vec::new(),
                    paths: Vec::new(),
                });
            holder.entry.critical |= entry.critical;
            if let Some(service) = &entry.service {
                if !holder.services.contains(service) {
                    holder.services.push(service.clone());
                }
            }
            if holder.paths.len() < MAX_PATHS_PER_HOLDER && !holder.paths.contains(&description) {
                holder.paths.push(description.clone());
            }
        }
    }
    BatchOutcome {
        holders: merged.into_values().collect(),
        failed_files,
    }
}

fn run_session<R: RestartManagerApi + ?Sized>(
    rm: &R,
    files: &[String],
) -> Result<Vec<RmEntry>, u32> {
    let session = Session {
        rm,
        handle: rm.start()?,
    };
    rm.register(session.handle, files)?;
    rm.get_list(session.handle)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[derive(Default)]
    struct FakeRm {
        started: Cell<u32>,
        ended: RefCell<Vec<u32>>,
        registered: RefCell<Vec<Vec<String>>>,
        fail_list_for: Option<String>,
        holders: Vec<(String, RmEntry)>,
    }

    impl RestartManagerApi for FakeRm {
        fn start(&self) -> Result<u32, u32> {
            self.started.set(self.started.get() + 1);
            Ok(self.started.get())
        }

        fn register(&self, _session: u32, files: &[String]) -> Result<(), u32> {
            self.registered.borrow_mut().push(files.to_vec());
            Ok(())
        }

        fn get_list(&self, _session: u32) -> Result<Vec<RmEntry>, u32> {
            let registered = self.registered.borrow();
            let files = registered.last().unwrap();
            if self
                .fail_list_for
                .as_ref()
                .is_some_and(|f| files.contains(f))
            {
                return Err(5);
            }
            Ok(self
                .holders
                .iter()
                .filter(|(file, _)| files.contains(file))
                .map(|(_, entry)| entry.clone())
                .collect())
        }

        fn end(&self, session: u32) {
            self.ended.borrow_mut().push(session);
        }
    }

    fn entry(pid: u32, service: Option<&str>) -> RmEntry {
        RmEntry {
            pid,
            start_filetime: 1000 + u64::from(pid),
            app_name: format!("app{pid}"),
            service: service.map(Into::into),
            critical: false,
        }
    }

    #[test]
    fn folders_are_walked_and_never_registered() {
        assert_eq!(target_action(EntryKind::Directory), TargetAction::Walk);
        assert_eq!(target_action(EntryKind::File), TargetAction::Register);
        assert_eq!(target_action(EntryKind::Link), TargetAction::Skip);
    }

    #[test]
    fn batches_follow_the_folder_and_the_size_limit() {
        let mut planner = BatchPlanner::new(5_000);
        planner.add_file("C:\\one.txt".into(), None);
        for n in 0..1_500 {
            planner.add_file(format!("C:\\d\\{n}"), Some("C:\\d"));
        }
        planner.add_file("C:\\e\\x".into(), Some("C:\\e"));
        let batches = planner.into_batches();
        let sizes: Vec<usize> = batches.iter().map(|b| b.files.len()).collect();
        assert_eq!(sizes, [1, 1_000, 500, 1]);
        assert_eq!(batches[0].describe(), "C:\\one.txt");
        assert_eq!(batches[1].describe(), "One or more files in C:\\d");
        assert_eq!(batches[3].describe(), "C:\\e\\x");
    }

    #[test]
    fn the_cap_truncates() {
        let mut planner = BatchPlanner::new(3);
        for n in 0..5 {
            planner.add_file(format!("C:\\d\\{n}"), Some("C:\\d"));
        }
        assert!(planner.truncated());
        assert_eq!(planner.file_count(), 3);
    }

    #[test]
    fn holders_merge_across_sessions() {
        let rm = FakeRm {
            holders: vec![
                ("C:\\a.txt".into(), entry(10, None)),
                ("C:\\b.txt".into(), entry(10, None)),
                ("C:\\b.txt".into(), entry(20, Some("Spooler"))),
            ],
            ..FakeRm::default()
        };
        let mut planner = BatchPlanner::new(100);
        planner.add_file("C:\\a.txt".into(), None);
        planner.add_file("C:\\b.txt".into(), None);
        let outcome = query_batches(&rm, &planner.into_batches(), &AtomicBool::new(false));
        assert_eq!(outcome.holders.len(), 2);
        assert_eq!(outcome.holders[0].paths, ["C:\\a.txt", "C:\\b.txt"]);
        assert_eq!(outcome.holders[1].services, ["Spooler"]);
    }

    #[test]
    fn every_session_is_ended_even_when_the_list_fails() {
        let rm = FakeRm {
            fail_list_for: Some("C:\\bad.txt".into()),
            holders: vec![("C:\\good.txt".into(), entry(1, None))],
            ..FakeRm::default()
        };
        let mut planner = BatchPlanner::new(100);
        planner.add_file("C:\\bad.txt".into(), None);
        planner.add_file("C:\\good.txt".into(), None);
        let outcome = query_batches(&rm, &planner.into_batches(), &AtomicBool::new(false));
        assert_eq!(outcome.failed_files, 1);
        assert_eq!(outcome.holders.len(), 1);
        assert_eq!(rm.started.get(), 2);
        assert_eq!(*rm.ended.borrow(), [1, 2]);
    }
}
