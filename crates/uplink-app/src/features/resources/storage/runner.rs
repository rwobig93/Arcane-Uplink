//! Runs one scan on its own thread and reports it as a stream of events:
//! the parallel walker as the user, or the NTFS fast scan. Progress arrives
//! at most every [`PROGRESS_INTERVAL`], so the interface is rebuilt a few
//! times a second at most while a scan runs.

use std::sync::Arc;
use std::time::Instant;

use iced::futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use uplink_osops::scan::{
    CancelToken, ScanError, ScanOptions, ScanProgress, ScanReport, ScanRoot, ScanTree, Scanner,
    SizeMode, PROGRESS_INTERVAL,
};
use uplink_osops::volumes::Volume;

use super::fast_scan::{FallbackReason, FastScan, FastScanEligibility, FastScanEvent};

/// What a running scan reports.
#[derive(Debug, Clone)]
pub enum RunEvent {
    /// The administrator prompt of a fast scan is on screen.
    AwaitingApproval,
    Progress(ScanProgress),
    Done(Arc<RunEnd>),
}

/// How a scan ended; always the last event.
#[derive(Debug)]
pub enum RunEnd {
    Scanned {
        tree: Arc<ScanTree>,
        report: ScanReport,
    },
    /// The fast scan could not be used; the walker should run instead.
    Fallback(FallbackReason),
    Cancelled,
    Failed(String),
}

/// A scan in flight. Dropping it cancels the scan.
#[derive(Debug)]
pub struct ScanRun {
    cancel: CancelToken,
}

impl ScanRun {
    /// Starts the walker over the volume's scan roots, skipping the other
    /// volumes mounted inside them.
    pub fn walker(
        volume: &Volume,
        others: &[&Volume],
        size_mode: SizeMode,
    ) -> (Self, UnboundedReceiver<RunEvent>) {
        let options = Self::options(volume, others, size_mode);
        let cancel = CancelToken::new();
        let (sender, receiver) = mpsc::unbounded();
        let worker_cancel = cancel.clone();
        spawn("uplink-storage-scan", move || {
            let progress_sender = sender.clone();
            let progress = Box::new(move |progress: &ScanProgress| {
                let _ = progress_sender.unbounded_send(RunEvent::Progress(progress.clone()));
            });
            let end = match Scanner::scan(options, worker_cancel, progress) {
                Ok(outcome) => RunEnd::Scanned {
                    tree: Arc::new(outcome.tree),
                    report: outcome.report,
                },
                Err(ScanError::Cancelled) => RunEnd::Cancelled,
                Err(error) => RunEnd::Failed(error.to_string()),
            };
            let _ = sender.unbounded_send(RunEvent::Done(Arc::new(end)));
        });
        (Self { cancel }, receiver)
    }

    /// Starts the NTFS fast scan; it ends with [`RunEnd::Fallback`] when the
    /// file table could not be used.
    pub fn fast(
        volume: &Volume,
        others: &[&Volume],
        eligibility: FastScanEligibility,
        size_mode: SizeMode,
    ) -> (Self, UnboundedReceiver<RunEvent>) {
        let options = Self::options(volume, others, size_mode);
        let handle = FastScan::start(volume.clone(), eligibility, options);
        let cancel = handle.cancel_token();
        let (sender, receiver) = mpsc::unbounded();
        spawn("uplink-storage-fast-scan", move || {
            forward_fast_events(handle.events, &sender);
        });
        (Self { cancel }, receiver)
    }

    /// Stops the scan; the stream ends with [`RunEnd::Cancelled`] shortly after.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn options(volume: &Volume, others: &[&Volume], size_mode: SizeMode) -> ScanOptions {
        let roots = volume
            .scan_roots()
            .iter()
            .map(|path| {
                let mut root = ScanRoot::new(path.as_str(), volume.id.0.as_str());
                root.mount_points_to_skip = nested_mounts(path, others);
                root
            })
            .collect();
        ScanOptions {
            size_mode,
            ..ScanOptions::for_roots(roots)
        }
    }
}

impl Drop for ScanRun {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).spawn(work);
}

/// Mount paths of other volumes that lie below `root`.
fn nested_mounts(root: &str, others: &[&Volume]) -> Vec<String> {
    let root = root.trim_end_matches(['/', '\\']);
    others
        .iter()
        .flat_map(|volume| volume.mount_paths.iter())
        .filter(|path| {
            let trimmed = path.trim_end_matches(['/', '\\']);
            trimmed.len() > root.len()
                && trimmed
                    .get(..root.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(root))
                && trimmed[root.len()..].starts_with(['/', '\\'])
        })
        .cloned()
        .collect()
}

fn forward_fast_events(
    events: std::sync::mpsc::Receiver<FastScanEvent>,
    sender: &UnboundedSender<RunEvent>,
) {
    let mut last_progress: Option<Instant> = None;
    while let Ok(event) = events.recv() {
        match event {
            FastScanEvent::AwaitingApproval => {
                let _ = sender.unbounded_send(RunEvent::AwaitingApproval);
            }
            FastScanEvent::Progress(progress) => {
                if last_progress.is_some_and(|at| at.elapsed() < PROGRESS_INTERVAL) {
                    continue;
                }
                last_progress = Some(Instant::now());
                let _ = sender.unbounded_send(RunEvent::Progress(progress));
            }
            FastScanEvent::Finished(result) => {
                let end = match *result {
                    Ok((tree, report)) => RunEnd::Scanned {
                        tree: Arc::new(tree),
                        report,
                    },
                    Err(FallbackReason::Cancelled) => RunEnd::Cancelled,
                    Err(reason) => RunEnd::Fallback(reason),
                };
                let _ = sender.unbounded_send(RunEvent::Done(Arc::new(end)));
                return;
            }
        }
    }
    // The scan thread vanished without a result.
    let _ = sender.unbounded_send(RunEvent::Done(Arc::new(RunEnd::Failed(
        "The scan stopped unexpectedly".into(),
    ))));
}

#[cfg(test)]
mod tests {
    use iced::futures::StreamExt;

    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("temp")
            .join("app-tests")
            .join("storage-runner")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn volume_at(path: &std::path::Path, id: &str) -> Volume {
        let path = path.to_string_lossy().into_owned();
        serde_json::from_value(serde_json::json!({
            "id": id, "label": null, "mount_paths": [path],
            "fs_type": "ext4", "kind": "fixed", "total_bytes": 100, "free_bytes": 50,
            "available_to_user_bytes": 50, "is_system": false, "read_only": false,
            "state": {"state": "ready"}, "scan_roots": [path],
        }))
        .unwrap()
    }

    fn collect(mut events: UnboundedReceiver<RunEvent>) -> Vec<RunEvent> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let mut all = Vec::new();
            while let Some(event) = events.next().await {
                let done = matches!(event, RunEvent::Done(_));
                all.push(event);
                if done {
                    break;
                }
            }
            all
        })
    }

    #[test]
    fn a_walker_scan_ends_with_its_tree() {
        let dir = scratch("walk");
        std::fs::write(dir.join("a.bin"), vec![0u8; 5000]).unwrap();
        let volume = volume_at(&dir, "t1");
        let (_run, events) = ScanRun::walker(&volume, &[], SizeMode::Allocated);
        let all = collect(events);
        let Some(RunEvent::Done(end)) = all.last() else {
            panic!("no end");
        };
        match &**end {
            RunEnd::Scanned { tree, .. } => assert!(tree.totals().logical >= 5000),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_cancelled_scan_ends_cancelled() {
        let dir = scratch("cancel");
        let volume = volume_at(&dir, "t2");
        let (run, events) = ScanRun::walker(&volume, &[], SizeMode::Allocated);
        run.cancel();
        let all = collect(events);
        let Some(RunEvent::Done(end)) = all.last() else {
            panic!("no end");
        };
        assert!(matches!(&**end, RunEnd::Cancelled | RunEnd::Scanned { .. }));
    }

    #[test]
    fn only_mounts_below_a_root_are_skipped() {
        let inner = volume_at(std::path::Path::new("/data/inner"), "i");
        let sibling = volume_at(std::path::Path::new("/database"), "s");
        let root = volume_at(std::path::Path::new("/"), "r");
        assert_eq!(
            nested_mounts("/data", &[&inner, &sibling, &root]),
            vec!["/data/inner".to_string()]
        );
        assert_eq!(
            nested_mounts("/", &[&inner, &sibling]),
            vec!["/data/inner".to_string(), "/database".to_string()]
        );
        assert_eq!(
            nested_mounts(
                "C:\\",
                &[&volume_at(std::path::Path::new("C:\\Mounts\\x"), "m")]
            ),
            vec!["C:\\Mounts\\x".to_string()]
        );
    }
}
