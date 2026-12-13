//! Folder sizes with root's read access, staying on the folder's own mount.

use std::sync::Arc;

use uplink_proto::actions::{ActionFailure, JobResult, MeasureTree};

use super::{blocking, convert, CancelFlag, Primitives};
use crate::actions::CancelToken;

pub async fn measure(
    primitives: Arc<dyn Primitives>,
    measure: MeasureTree,
    cancel: &CancelToken,
) -> Result<JobResult, ActionFailure> {
    let flag = CancelFlag::follow(cancel);
    let token = flag.scan_token();
    blocking(move || {
        let tree = primitives.measure(&measure.path, measure.depth, measure.top_files, &token)?;
        Ok(JobResult::Measured(convert::measured(tree)))
    })
    .await
}
