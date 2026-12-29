//! Actions the signed-in user can do with their own rights: no service, no prompt. Also the
//! checks that decide whether the user may.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use uplink_core::entity_policy::{OsFlavor, PathEnv, ProcessPolicy, Verdict};
use uplink_osops::delete::{DeleteProgress, Deleter};
use uplink_osops::holders::{self, HolderQuery};
use uplink_osops::path::{LocalPath, SafeRoot};
use uplink_osops::process::{ProcessHandle, TerminateMode, Termination, DEFAULT_EXIT_TIMEOUT};
use uplink_osops::{ErrorCode, StartTime};
use uplink_proto::actions::{
    ActionErrorCode, DeleteReport, HolderKind, HolderPolicy, JobProgress, JobResult, KillMode,
    LockHolder, LockHolderReport, PathFailure, ProcessStart, ProcessTarget,
};

use super::messages::ActionError;
use super::plan::Ownership;
use super::target::{EntityTarget, EntityVerb, ForceDeleteChoice};

/// The user's own rights, read from the operating system.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalOwnership;

impl Ownership for LocalOwnership {
    fn can_delete(&self, path: &LocalPath) -> bool {
        os::can_delete(path.as_str())
    }

    fn can_end(&self, pid: u32) -> bool {
        os::can_end(pid)
    }
}

#[cfg(windows)]
mod os {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE};

    use crate::platform::elevation::{sid_string, Elevation};

    /// The user owns the item: the file owner is the user or the token's default owner, which
    /// is the Administrators group for an elevated administrator. A file owned by someone
    /// else is treated as needing approval even where an access list would let the user
    /// delete it; a wrong "no" only costs a prompt, a wrong "yes" is corrected by the
    /// denied-access retry.
    pub fn can_delete(path: &str) -> bool {
        let Ok(user) = Elevation::current_user_sid() else {
            return false;
        };
        let default_owner = Elevation::current_default_owner_sid().ok();
        owner_sid(path).is_some_and(|owner| is_own(&owner, &user, default_owner.as_deref()))
    }

    pub(super) fn is_own(owner: &str, user: &str, default_owner: Option<&str>) -> bool {
        owner == user || default_owner == Some(owner)
    }

    fn owner_sid(path: &str) -> Option<String> {
        let wide = HSTRING::from(path);
        let mut owner = PSID::default();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the out pointers are valid; the descriptor is freed below.
        let status = unsafe {
            GetNamedSecurityInfoW(
                &wide,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                None,
                None,
                &mut descriptor,
            )
        };
        if status.0 != 0 {
            return None;
        }
        let sid = sid_string(owner).ok();
        // SAFETY: the descriptor was allocated by GetNamedSecurityInfoW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
        sid
    }

    /// Whether this process may open `pid` with the right to end it.
    pub fn can_end(pid: u32) -> bool {
        // SAFETY: no pointers are passed; a returned handle is closed at once.
        match unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
            Ok(handle) => {
                // SAFETY: the handle was just opened and is closed once.
                unsafe {
                    let _ = CloseHandle(handle);
                }
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use rustix::fs::{accessat, Access, AtFlags, CWD};

    /// Write and search permission on the folder that holds the item.
    pub fn can_delete(path: &str) -> bool {
        let Some(parent) = Path::new(path).parent() else {
            return false;
        };
        accessat(
            CWD,
            parent,
            Access::WRITE_OK | Access::EXEC_OK,
            AtFlags::EACCESS,
        )
        .is_ok()
    }

    /// The process runs as the same user.
    pub fn can_end(pid: u32) -> bool {
        std::fs::metadata(format!("/proc/{pid}"))
            .is_ok_and(|meta| meta.uid() == rustix::process::geteuid().as_raw())
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod os {
    pub fn can_delete(_path: &str) -> bool {
        false
    }

    pub fn can_end(_pid: u32) -> bool {
        false
    }
}

/// Runs one action as the signed-in user.
pub struct LocalExecutor {
    cancel: Arc<AtomicBool>,
    paths: PathEnv,
}

impl LocalExecutor {
    pub fn new(cancel: Arc<AtomicBool>, paths: PathEnv) -> Self {
        Self { cancel, paths }
    }

    /// Blocking; call from a blocking thread. `progress` is called at most a few times a second.
    pub fn run(
        &self,
        target: &EntityTarget,
        verb: &EntityVerb,
        progress: &dyn Fn(JobProgress),
    ) -> Result<JobResult, ActionError> {
        match (verb, target) {
            (EntityVerb::EndProcess(mode), EntityTarget::Process(process)) => {
                Self::end_process(process, *mode)?;
                Ok(JobResult::Done)
            }
            (EntityVerb::DeletePermanently, EntityTarget::Paths(paths)) => {
                self.delete(paths, progress).map(JobResult::Deleted)
            }
            (EntityVerb::FindLockHolders { all_users: false }, EntityTarget::Paths(paths)) => {
                Ok(JobResult::LockHolders(self.find_holders(paths)))
            }
            (EntityVerb::ForceDelete(choice), EntityTarget::Paths(paths)) => {
                self.force_delete(paths, choice, progress)
            }
            _ => Err(ActionError::new(
                ActionErrorCode::Unsupported,
                "This needs administrator approval.",
            )),
        }
    }

    fn end_process(process: &ProcessTarget, mode: KillMode) -> Result<(), ActionError> {
        let start = match process.start {
            ProcessStart::EpochSeconds(seconds) => StartTime::EpochSeconds(seconds),
            ProcessStart::NativeTicks(ticks) => StartTime::NativeTicks(ticks),
        };
        let handle = ProcessHandle::open(process.pid, start)
            .map_err(|error| ActionError::from_process(&error))?;
        let mode = match mode {
            KillMode::Graceful => TerminateMode::Graceful,
            KillMode::Force => TerminateMode::Force,
        };
        match handle.terminate(mode, DEFAULT_EXIT_TIMEOUT) {
            Ok(Termination::Exited) => Ok(()),
            Ok(Termination::StillRunning) => Err(ActionError::new(
                ActionErrorCode::Timeout,
                "The program did not close. End it forcefully instead.",
            )),
            Err(error) => Err(ActionError::from_process(&error)),
        }
    }

    fn delete(
        &self,
        paths: &[LocalPath],
        progress: &dyn Fn(JobProgress),
    ) -> Result<DeleteReport, ActionError> {
        let mut report = DeleteReport::default();
        let mut denied = 0usize;
        for path in paths {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(ActionError::cancelled(Some(report.items)));
            }
            let base_items = report.items;
            let base_bytes = report.bytes;
            let forward = |update: DeleteProgress| {
                progress(JobProgress {
                    items_done: base_items + update.items,
                    items_total: None,
                    bytes_done: base_bytes + update.bytes,
                    current: update.current,
                });
            };
            let root = match SafeRoot::open(path) {
                Ok(root) => root,
                Err(error) => {
                    denied += usize::from(error.code() == ErrorCode::AccessDenied);
                    report.failures.push(PathFailure {
                        path: path.as_str().to_owned(),
                        code: map_code(error.code()),
                        message: error.message(),
                    });
                    continue;
                }
            };
            let removed = Deleter::new(&self.cancel, &forward).remove(&root);
            report.items += removed.items;
            report.bytes += removed.bytes;
            denied += removed
                .failures
                .items
                .iter()
                .filter(|failure| failure.code == ErrorCode::AccessDenied)
                .count();
            report
                .failures
                .extend(removed.failures.items.iter().map(Self::path_failure));
            if removed.cancelled {
                return Err(ActionError::cancelled(Some(report.items)));
            }
            progress(JobProgress {
                items_done: report.items,
                items_total: None,
                bytes_done: report.bytes,
                current: None,
            });
        }
        if let (0, Some(first)) = (report.items, report.failures.first()) {
            let mut error = ActionError::new(first.code, first.message.clone());
            error.retry_privileged = denied == report.failures.len();
            error.failures = report.failures;
            return Err(error);
        }
        Ok(report)
    }

    fn force_delete(
        &self,
        paths: &[LocalPath],
        choice: &ForceDeleteChoice,
        progress: &dyn Fn(JobProgress),
    ) -> Result<JobResult, ActionError> {
        for holder in &choice.terminate {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(ActionError::cancelled(Some(0)));
            }
            match Self::end_process(holder, KillMode::Force) {
                Ok(()) => {}
                // Already gone: the file is free of it.
                Err(error) if error.code == ActionErrorCode::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        self.delete(paths, progress).map(JobResult::Deleted)
    }

    fn find_holders(&self, paths: &[LocalPath]) -> LockHolderReport {
        let found = HolderQuery::new(paths).find(&self.cancel);
        let os = OsFlavor::current();
        LockHolderReport {
            limits: found.limit_messages(),
            truncated: found.truncated,
            holders: found
                .holders
                .into_iter()
                .map(|holder| {
                    let facts = uplink_core::entity_policy::ProcessFacts {
                        pid: holder.pid,
                        name: holder.name.clone(),
                        exe_path: holder.exe_path.clone(),
                        is_self_app: holder.pid == std::process::id(),
                        is_critical_flag: holder.critical.then_some(true),
                        ..Default::default()
                    };
                    let policy = match ProcessPolicy::check(&facts, &self.paths, os) {
                        Verdict::Allowed => HolderPolicy::Allowed,
                        Verdict::Warn { reason } => HolderPolicy::Warn { reason },
                        Verdict::Denied { reason } => HolderPolicy::Denied { reason },
                    };
                    LockHolder {
                        process: ProcessTarget {
                            pid: holder.pid,
                            start: match holder.start {
                                StartTime::EpochSeconds(s) => ProcessStart::EpochSeconds(s),
                                StartTime::NativeTicks(t) => ProcessStart::NativeTicks(t),
                            },
                            name: holder.name,
                            exe_path: holder.exe_path,
                        },
                        user: holder.user,
                        services: holder.services,
                        kind: match holder.kind {
                            holders::HolderKind::OpenFile => HolderKind::OpenFile,
                            holders::HolderKind::MappedImage => HolderKind::MappedImage,
                            holders::HolderKind::WorkingDirectory => HolderKind::WorkingDirectory,
                            holders::HolderKind::Other => HolderKind::Other,
                        },
                        paths: holder.paths,
                        policy,
                    }
                })
                .collect(),
        }
    }

    fn path_failure(failure: &uplink_osops::PathFailure) -> PathFailure {
        PathFailure {
            path: failure.path.clone(),
            code: map_code(failure.code),
            message: failure.message.clone(),
        }
    }
}

fn map_code(code: ErrorCode) -> ActionErrorCode {
    match code {
        ErrorCode::NotFound => ActionErrorCode::NotFound,
        ErrorCode::TargetChanged => ActionErrorCode::TargetChanged,
        ErrorCode::AccessDenied => ActionErrorCode::AccessDenied,
        ErrorCode::InUse => ActionErrorCode::InUse,
        ErrorCode::Timeout => ActionErrorCode::Timeout,
        ErrorCode::TooMany => ActionErrorCode::TooMany,
        ErrorCode::Unsupported => ActionErrorCode::Unsupported,
        ErrorCode::Internal => ActionErrorCode::Internal,
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::sync::Mutex;

    use super::*;

    fn executor() -> LocalExecutor {
        LocalExecutor::new(
            Arc::new(AtomicBool::new(false)),
            PathEnv::for_os(OsFlavor::current()),
        )
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("uplink-entity-local-{name}-{}", uuid_like()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn uuid_like() -> String {
        format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    #[test]
    fn a_temp_tree_is_deleted_permanently_and_counted() {
        let root = scratch("delete");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/b/one.txt"), b"1234").unwrap();
        std::fs::write(root.join("two.txt"), b"12").unwrap();
        let target = EntityTarget::from_paths([root.to_str().unwrap()]).unwrap();
        let seen = Mutex::new(0u32);
        let result = executor()
            .run(&target, &EntityVerb::DeletePermanently, &|_| {
                *seen.lock().unwrap() += 1;
            })
            .unwrap();
        let JobResult::Deleted(report) = result else {
            panic!("a delete report");
        };
        assert!(report.items >= 4, "{report:?}");
        assert!(report.failures.is_empty());
        assert!(!root.exists());
    }

    #[test]
    fn a_missing_path_fails_without_deleting_anything_else() {
        let root = scratch("missing");
        let gone = root.join("nothing-here");
        let target = EntityTarget::from_paths([gone.to_str().unwrap()]).unwrap();
        let error = executor()
            .run(&target, &EntityVerb::DeletePermanently, &|_| {})
            .unwrap_err();
        assert_eq!(error.code, ActionErrorCode::NotFound);
        assert!(root.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_cancelled_delete_stops_before_touching_anything() {
        let root = scratch("cancel");
        std::fs::write(root.join("keep.txt"), b"x").unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let local = LocalExecutor::new(cancel, PathEnv::for_os(OsFlavor::current()));
        let target = EntityTarget::from_paths([root.to_str().unwrap()]).unwrap();
        let error = local
            .run(&target, &EntityVerb::DeletePermanently, &|_| {})
            .unwrap_err();
        assert!(error.cancelled);
        assert_eq!(error.message, ActionError::cancelled(Some(0)).message);
        assert!(root.join("keep.txt").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_spawned_child_is_ended() {
        let mut command = if cfg!(windows) {
            let mut c = Command::new("powershell");
            c.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 60"]);
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg("60");
            c
        };
        let mut child = command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let target = EntityTarget::Process(ProcessTarget {
            pid,
            start: observed_start(pid),
            name: "child".into(),
            exe_path: None,
        });
        let result = executor().run(&target, &EntityVerb::EndProcess(KillMode::Force), &|_| {});
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(result.unwrap(), JobResult::Done);
        assert!(LocalOwnership.can_end(std::process::id()));
    }

    #[cfg(windows)]
    fn observed_start(pid: u32) -> ProcessStart {
        use windows::Win32::Foundation::{CloseHandle, FILETIME};
        use windows::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: a query handle on a child this test spawned; closed below.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.unwrap();
        let (mut created, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: out pointers to local FILETIMEs.
        unsafe { GetProcessTimes(handle, &mut created, &mut exit, &mut kernel, &mut user) }
            .unwrap();
        // SAFETY: closing the handle opened above.
        unsafe {
            let _ = CloseHandle(handle);
        }
        ProcessStart::NativeTicks(
            (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
        )
    }

    #[cfg(not(windows))]
    fn observed_start(pid: u32) -> ProcessStart {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let after = stat.rsplit_once(')').unwrap().1;
        let ticks: u64 = after.split_whitespace().nth(19).unwrap().parse().unwrap();
        ProcessStart::NativeTicks(ticks)
    }

    #[cfg(windows)]
    #[test]
    fn ownership_matches_the_user_or_the_token_default_owner_only() {
        use super::os::is_own;

        let user = "S-1-5-21-1-2-3-1001";
        let admins = "S-1-5-32-544";
        assert!(is_own(user, user, Some(user)));
        assert!(is_own(user, user, None));
        assert!(is_own(admins, user, Some(admins)));
        assert!(!is_own(admins, user, Some(user)));
        assert!(!is_own(admins, user, None));
        assert!(!is_own("S-1-5-18", user, Some(admins)));
    }

    #[test]
    fn the_user_owns_files_they_just_created() {
        let root = scratch("own");
        let file = root.join("mine.txt");
        std::fs::write(&file, b"x").unwrap();
        let path = LocalPath::parse(file.to_str().unwrap()).unwrap();
        assert!(LocalOwnership.can_delete(&path));
        std::fs::remove_dir_all(root).unwrap();
    }
}
