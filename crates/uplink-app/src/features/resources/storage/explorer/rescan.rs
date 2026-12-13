//! Rescans one folder with the walker as the signed-in user and hands back the whole tree with
//! the folder replaced. Works on a copy, so the tree on screen stays usable until it is done.

use std::sync::Arc;

use iced::futures::channel::mpsc::{self, UnboundedReceiver};
use uplink_osops::scan::{
    CancelToken, DirId, ScanError, ScanProgress, ScanReport, ScanTree, Scanner,
};
use uplink_osops::volumes::Volume;

use super::super::runner::ScanRun;

#[derive(Debug, Clone)]
pub enum RescanEvent {
    Progress(ScanProgress),
    Done(Arc<RescanEnd>),
}

#[derive(Debug)]
pub enum RescanEnd {
    Scanned {
        tree: Arc<ScanTree>,
        report: ScanReport,
    },
    Cancelled,
    Failed(String),
}

/// A rescan in flight. Dropping it cancels the scan.
#[derive(Debug)]
pub struct RescanRun {
    cancel: CancelToken,
}

impl RescanRun {
    /// Rescans `dir` of `tree` (a copy of the tree on screen).
    pub fn start(
        tree: ScanTree,
        dir: DirId,
        volume: &Volume,
        others: &[&Volume],
    ) -> (Self, UnboundedReceiver<RescanEvent>) {
        let options = ScanRun::options(volume, others, tree.size_mode());
        let cancel = CancelToken::new();
        let (sender, receiver) = mpsc::unbounded();
        let worker_cancel = cancel.clone();
        let _ = std::thread::Builder::new()
            .name("uplink-storage-rescan".into())
            .spawn(move || {
                let mut tree = tree;
                let progress_sender = sender.clone();
                let progress = Box::new(move |progress: &ScanProgress| {
                    let _ = progress_sender.unbounded_send(RescanEvent::Progress(progress.clone()));
                });
                let end = match Scanner::rescan(&mut tree, dir, options, worker_cancel, progress) {
                    Ok(report) => RescanEnd::Scanned {
                        tree: Arc::new(tree),
                        report,
                    },
                    Err(ScanError::Cancelled) => RescanEnd::Cancelled,
                    Err(error) => RescanEnd::Failed(error.to_string()),
                };
                let _ = sender.unbounded_send(RescanEvent::Done(Arc::new(end)));
            });
        (Self { cancel }, receiver)
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for RescanRun {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
