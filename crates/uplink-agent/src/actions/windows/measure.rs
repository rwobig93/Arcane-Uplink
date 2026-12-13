//! `MeasureTree`: the disk scanner's bounded summary of one folder, run with
//! the service's rights at background CPU and I/O priority.

use std::path::Path;

use uplink_osops::scan::{self, CancelToken, MeasureCaps, ScanError};
use uplink_proto::actions::{
    ActionErrorCode, ActionFailure, JobResult, MeasureTree, MeasuredFile, MeasuredNode,
    MeasuredTree, MAX_MEASURE_NODES,
};

use super::files::{measurable_root, FileOps};
use super::stopped;

pub(crate) fn measure(
    files: &dyn FileOps,
    request: &MeasureTree,
    cancel: &CancelToken,
) -> Result<JobResult, ActionFailure> {
    let root = measurable_root(files, &request.path)?;
    let caps = MeasureCaps {
        max_nodes: MAX_MEASURE_NODES,
        threads: None,
    };
    let tree = scan::measure(
        Path::new(root.as_str()),
        request.depth,
        request.top_files,
        caps,
        cancel,
    )
    .map_err(|error| match error {
        ScanError::Cancelled => stopped(),
        ScanError::NoRoots => {
            ActionFailure::new(ActionErrorCode::NotFound, "The folder no longer exists.")
        }
        ScanError::Internal(detail) => {
            tracing::warn!(%detail, "measuring a folder failed");
            ActionFailure::new(
                ActionErrorCode::Internal,
                "The folder could not be measured. Check the log for details.",
            )
        }
    })?;
    Ok(JobResult::Measured(convert(tree)))
}

pub(crate) fn convert(tree: scan::MeasuredTree) -> MeasuredTree {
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

fn node(node: scan::MeasuredNode) -> MeasuredNode {
    MeasuredNode {
        path: node.path.clone().unwrap_or_else(|| node.name.clone()),
        name: node.name,
        bytes: node.alloc,
        files: node.files,
        children: node.children.into_iter().map(self::node).collect(),
    }
}
