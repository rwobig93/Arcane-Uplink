//! The real primitives: `uplink_osops` as root inside the helper's sandbox.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use uplink_core::entity_policy::ProcessFacts;
use uplink_osops::delete::{DeleteProgress, DeleteReport as OsDeleteReport, Deleter};
use uplink_osops::holders::{procscan, DeletedOpen, DeletedOpenScan, HolderQuery, HolderReport};
use uplink_osops::path::{EntryKind, LocalPath, PathError, SafeRoot};
use uplink_osops::process::{ProcessError, ProcessHandle, TerminateMode, Termination};
use uplink_osops::scan::{self, MeasureCaps};
use uplink_osops::volumes::mountinfo::{classify, FsClass, MountEntry};
use uplink_proto::actions::{ActionErrorCode, ActionFailure, ProcessTarget, MAX_MEASURE_NODES};

use super::{convert, LiveProcess, Primitives};
use crate::actions::TargetGuard;

const NETWORK_SHARE: &str = "Delete files on network shares from your file manager.";

impl LiveProcess for ProcessHandle {
    fn facts(&self) -> ProcessFacts {
        ProcessHandle::facts(self)
    }

    fn terminate(
        &self,
        mode: TerminateMode,
        timeout: Duration,
    ) -> Result<Termination, ProcessError> {
        ProcessHandle::terminate(self, mode, timeout)
    }
}

fn path_failure(error: PathError) -> ActionFailure {
    if let PathError::Os { code } = &error {
        tracing::warn!(code, "opening a path failed");
    }
    ActionFailure::new(
        crate::actions::osops_errors::action_code(error.code()),
        error.message(),
    )
}

fn parse(path: &str) -> Result<LocalPath, ActionFailure> {
    LocalPath::parse(path).map_err(path_failure)
}

/// The mount holding `path`: the longest mount point that is `path` or one
/// of its ancestors, by whole segments.
pub fn mount_of<'a>(mounts: &'a [MountEntry], path: &str) -> Option<&'a MountEntry> {
    mounts
        .iter()
        .filter(|mount| uplink_osops::holders::prefix_match(path, &mount.mount_point, false))
        .max_by_key(|mount| mount.mount_point.len())
}

/// Whether `path` lies on a network file system, from mountinfo text.
pub fn on_network_share(mountinfo: &str, path: &str) -> bool {
    let mounts = MountEntry::parse_all(mountinfo);
    mount_of(&mounts, path).is_some_and(|mount| classify(&mount.fs_type) == Some(FsClass::Network))
}

/// The real primitives.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemPrimitives;

impl Primitives for SystemPrimitives {
    fn open_process(&self, target: &ProcessTarget) -> Result<Box<dyn LiveProcess>, ActionFailure> {
        ProcessHandle::open(target.pid, convert::start_time(target.start))
            .map(|handle| Box::new(handle) as Box<dyn LiveProcess>)
            .map_err(|error| crate::actions::osops_errors::process_failure(&error))
    }

    fn service_of(&self, pid: u32) -> Option<String> {
        let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        procscan::parse_cgroup_service(&cgroup)
    }

    fn find_holders(
        &self,
        paths: &[String],
        cancel: &AtomicBool,
    ) -> Result<HolderReport, ActionFailure> {
        let paths = paths
            .iter()
            .map(|path| parse(path))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(HolderQuery::new(&paths).find(cancel))
    }

    fn delete_path(
        &self,
        path: &str,
        guard: &TargetGuard,
        cancel: &AtomicBool,
        progress: &dyn Fn(DeleteProgress),
    ) -> Result<OsDeleteReport, ActionFailure> {
        let local = parse(path)?;
        // Root squashing on NFS and per-user credentials on SMB make results
        // as root unpredictable.
        let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        if on_network_share(&mountinfo, local.as_str()) {
            return Err(ActionFailure::new(
                ActionErrorCode::Unsupported,
                NETWORK_SHARE,
            ));
        }
        let root = SafeRoot::open(&local).map_err(path_failure)?;
        // SafeRoot refuses every link on the way, so the opened target is the
        // path as named; the policy decides on that verified path.
        guard.check_path(root.path().as_str())?;
        Ok(Deleter::new(cancel, progress).remove(&root))
    }

    fn deleted_open(&self, cancel: &AtomicBool) -> Result<Vec<DeletedOpen>, ActionFailure> {
        DeletedOpenScan::run(cancel)
            .map_err(|error| ActionFailure::new(ActionErrorCode::Unsupported, error.to_string()))
    }

    fn measure(
        &self,
        path: &str,
        depth: u8,
        top_files: u16,
        cancel: &scan::CancelToken,
    ) -> Result<scan::MeasuredTree, ActionFailure> {
        let local = parse(path)?;
        let root = SafeRoot::open(&local).map_err(path_failure)?;
        if root.kind() != EntryKind::Directory {
            return Err(ActionFailure::new(
                ActionErrorCode::NotFound,
                "Only folders can be measured.",
            ));
        }
        scan::measure(
            Path::new(local.as_str()),
            depth,
            top_files,
            MeasureCaps {
                max_nodes: MAX_MEASURE_NODES,
                threads: None,
            },
            cancel,
        )
        .map_err(|error| match error {
            scan::ScanError::Cancelled => {
                ActionFailure::new(ActionErrorCode::Internal, "The action was stopped.")
            }
            other => {
                tracing::warn!(error = %other, "measuring a folder failed");
                ActionFailure::new(
                    ActionErrorCode::Internal,
                    "The folder could not be measured. Check the system journal.",
                )
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTINFO: &str = "\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
40 22 0:40 / /mnt/share rw,relatime shared:2 - nfs4 server:/export rw
41 40 8:3 / /mnt/share/local rw,relatime shared:3 - ext4 /dev/sda3 rw
";

    #[test]
    fn network_shares_are_found_by_the_closest_mount() {
        assert!(on_network_share(MOUNTINFO, "/mnt/share/a.txt"));
        assert!(on_network_share(MOUNTINFO, "/mnt/share"));
        assert!(!on_network_share(MOUNTINFO, "/mnt/share/local/a.txt"));
        assert!(!on_network_share(MOUNTINFO, "/mnt/shared/a.txt"));
        assert!(!on_network_share(MOUNTINFO, "/home/alice"));
    }

    /// Runs only where destructive tests are allowed (see the osops tests).
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../temp/osops-tests/act-helper")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    #[test]
    fn a_symlinked_ancestor_never_reaches_the_target() {
        let dir = scratch("symlink-ancestor");
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("keep.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink(&real, dir.join("link")).unwrap();
        let path = dir.join("link").join("keep.txt");
        let guard = super::super::fake::guard(true);
        let failure = SystemPrimitives
            .delete_path(
                path.to_str().unwrap(),
                &guard,
                &AtomicBool::new(false),
                &|_| {},
            )
            .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::Unsupported);
        assert!(real.join("keep.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_traversal_is_refused_at_parse() {
        let guard = super::super::fake::guard(true);
        let failure = SystemPrimitives
            .delete_path(
                "/home/alice/../../etc/passwd",
                &guard,
                &AtomicBool::new(false),
                &|_| {},
            )
            .unwrap_err();
        assert_eq!(failure.code, ActionErrorCode::Unsupported);
    }
}
