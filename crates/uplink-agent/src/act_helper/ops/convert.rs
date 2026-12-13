//! `uplink_osops` results as `actions` contract types.

use uplink_core::entity_policy::{ProcessFacts, Verdict};
use uplink_osops::holders::{DeletedOpen, Holder, HolderKind as OsHolderKind, HolderReport};
use uplink_osops::process::ProcessError;
use uplink_osops::scan;
use uplink_osops::{ErrorCode, StartTime};
use uplink_proto::actions::{
    ActionErrorCode, ActionFailure, DeleteReport, DeletedOpenFile, HolderKind, HolderPolicy,
    LockHolder, LockHolderReport, MeasuredFile, MeasuredNode, MeasuredTree, PathFailure,
    ProcessStart, ProcessTarget, MAX_FAILURES,
};

pub fn code(code: ErrorCode) -> ActionErrorCode {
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

pub fn start_time(start: ProcessStart) -> StartTime {
    match start {
        ProcessStart::EpochSeconds(seconds) => StartTime::EpochSeconds(seconds),
        ProcessStart::NativeTicks(ticks) => StartTime::NativeTicks(ticks),
    }
}

pub fn process_start(start: StartTime) -> ProcessStart {
    match start {
        StartTime::EpochSeconds(seconds) => ProcessStart::EpochSeconds(seconds),
        StartTime::NativeTicks(ticks) => ProcessStart::NativeTicks(ticks),
    }
}

pub fn process_failure(error: &ProcessError) -> ActionFailure {
    if let ProcessError::Internal(detail) = error {
        tracing::warn!(%detail, "process operation failed");
    }
    ActionFailure::new(code(error.code()), error.message())
}

pub fn holder_policy(verdict: Verdict) -> HolderPolicy {
    match verdict {
        Verdict::Allowed => HolderPolicy::Allowed,
        Verdict::Warn { reason } => HolderPolicy::Warn { reason },
        Verdict::Denied { reason } => HolderPolicy::Denied { reason },
    }
}

pub fn holder_facts(holder: &Holder) -> ProcessFacts {
    ProcessFacts {
        pid: holder.pid,
        name: holder.name.clone(),
        exe_path: holder.exe_path.clone(),
        ..ProcessFacts::default()
    }
}

fn holder_kind(kind: OsHolderKind) -> HolderKind {
    match kind {
        OsHolderKind::OpenFile => HolderKind::OpenFile,
        OsHolderKind::MappedImage => HolderKind::MappedImage,
        OsHolderKind::WorkingDirectory => HolderKind::WorkingDirectory,
        OsHolderKind::Other => HolderKind::Other,
    }
}

pub fn holder_target(holder: &Holder) -> ProcessTarget {
    ProcessTarget {
        pid: holder.pid,
        start: process_start(holder.start),
        name: holder.name.clone(),
        exe_path: holder.exe_path.clone(),
    }
}

/// `policy` decides, per holder, whether the UI may offer to end it.
pub fn lock_holders(
    report: HolderReport,
    policy: impl Fn(&Holder) -> HolderPolicy,
) -> LockHolderReport {
    let limits = report.limit_messages();
    LockHolderReport {
        holders: report
            .holders
            .iter()
            .map(|holder| LockHolder {
                process: holder_target(holder),
                user: holder.user.clone(),
                services: holder.services.clone(),
                kind: holder_kind(holder.kind),
                paths: holder.paths.clone(),
                policy: policy(holder),
            })
            .collect(),
        limits,
        truncated: report.truncated,
    }
}

/// Sums per-path delete reports into one capped report.
#[derive(Debug, Default)]
pub struct DeleteTally {
    report: DeleteReport,
}

impl DeleteTally {
    pub fn items(&self) -> u64 {
        self.report.items
    }

    pub fn bytes(&self) -> u64 {
        self.report.bytes
    }

    pub fn add(&mut self, deleted: &uplink_osops::delete::DeleteReport) {
        self.report.items += deleted.items;
        self.report.bytes += deleted.bytes;
        for failure in &deleted.failures.items {
            self.fail(PathFailure {
                path: failure.path.clone(),
                code: code(failure.code),
                message: failure.message.clone(),
            });
        }
    }

    pub fn fail(&mut self, failure: PathFailure) {
        if self.report.failures.len() < MAX_FAILURES {
            self.report.failures.push(failure);
        }
    }

    pub fn finish(self) -> DeleteReport {
        self.report
    }
}

fn node(node: scan::MeasuredNode) -> MeasuredNode {
    MeasuredNode {
        path: node.path.unwrap_or_else(|| node.name.clone()),
        name: node.name,
        bytes: node.alloc,
        files: node.files,
        children: node.children.into_iter().map(self::node).collect(),
    }
}

pub fn measured(tree: scan::MeasuredTree) -> MeasuredTree {
    MeasuredTree {
        root: node(tree.root),
        top_files: tree
            .top_files
            .into_iter()
            .map(|file| MeasuredFile {
                path: file.path.unwrap_or(file.display_path),
                bytes: file.alloc,
            })
            .collect(),
        unreadable: tree.unreadable,
        truncated: tree.truncated,
    }
}

/// One row per holding descriptor.
pub fn deleted_open(files: Vec<DeletedOpen>) -> Vec<DeletedOpenFile> {
    files
        .into_iter()
        .flat_map(|file| {
            let DeletedOpen {
                path,
                bytes,
                holders,
            } = file;
            holders.into_iter().map(move |fd| DeletedOpenFile {
                path: path.clone(),
                bytes,
                holder: ProcessTarget {
                    pid: fd.pid,
                    start: process_start(fd.start),
                    name: fd.name,
                    exe_path: None,
                },
                fd: fd.fd,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_osops::holders::OpenFd;

    #[test]
    fn start_times_keep_their_unit() {
        for start in [ProcessStart::EpochSeconds(5), ProcessStart::NativeTicks(5)] {
            assert_eq!(process_start(start_time(start)), start);
        }
    }

    #[test]
    fn delete_failures_are_capped() {
        let mut tally = DeleteTally::default();
        for n in 0..(MAX_FAILURES + 5) {
            tally.fail(PathFailure {
                path: format!("/x/{n}"),
                code: ActionErrorCode::InUse,
                message: "Busy.".into(),
            });
        }
        assert_eq!(tally.finish().failures.len(), MAX_FAILURES);
    }

    #[test]
    fn every_holding_descriptor_is_a_row() {
        let rows = deleted_open(vec![DeletedOpen {
            path: "/var/log/big.log".into(),
            bytes: 10,
            holders: vec![
                OpenFd {
                    pid: 1,
                    start: StartTime::NativeTicks(2),
                    name: "a".into(),
                    fd: 3,
                },
                OpenFd {
                    pid: 4,
                    start: StartTime::NativeTicks(5),
                    name: "b".into(),
                    fd: 6,
                },
            ],
        }]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].holder.pid, 4);
        assert_eq!(rows[1].fd, 6);
    }
}
