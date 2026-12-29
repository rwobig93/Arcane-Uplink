//! Background task supervision: a task that ends while the runtime is still
//! running is logged with its name, a critical one is restarted with
//! backoff, and shutdown joins every task even when some of them failed.

use std::future::Future;

use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uplink_core::collector::RestartBackoff;
use uplink_store::StoreWriter;

pub(crate) struct TaskSupervisor {
    tasks: JoinSet<()>,
    shutdown: CancellationToken,
}

impl TaskSupervisor {
    pub(crate) fn new(shutdown: CancellationToken) -> Self {
        Self {
            tasks: JoinSet::new(),
            shutdown,
        }
    }

    /// Runs `task`; returning before shutdown is logged as an error.
    pub(crate) fn spawn(
        &mut self,
        name: &'static str,
        task: impl Future<Output = ()> + Send + 'static,
    ) {
        let shutdown = self.shutdown.clone();
        self.tasks.spawn(async move {
            task.await;
            Self::report_if_early(name, &shutdown);
        });
    }

    /// Runs `task(stop)` and, whenever it returns or panics before `stop` is
    /// cancelled, runs it again after `backoff`. The first early end of a
    /// streak is logged as an error, and the end of the streak once the task
    /// has stayed up for [`RestartBackoff::stable_after`]; retries in between
    /// are silent. Cancelling `stop` (or the supervisor's shutdown, when
    /// `stop` is its child) cancels a pending restart; a panic after that is
    /// re-raised so [`Self::drain`] counts it.
    ///
    /// Panic recovery only applies to unwind builds. Release builds use
    /// `panic = "abort"`, so a panic ends the whole process and the service
    /// manager restarts it; this loop then only restarts tasks that return.
    pub(crate) fn spawn_critical<F, Fut>(
        &mut self,
        name: &'static str,
        stop: CancellationToken,
        mut backoff: RestartBackoff,
        mut task: F,
    ) where
        F: FnMut(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.tasks.spawn(async move {
            let mut failing = false;
            loop {
                // Its own set so a panic is caught here, and so aborting the
                // supervisor aborts the attempt too.
                let mut attempt = JoinSet::new();
                attempt.spawn(task(stop.clone()));
                let stable = tokio::time::sleep(backoff.stable_after());
                tokio::pin!(stable);
                let mut stable_reached = false;
                let joined = loop {
                    tokio::select! {
                        joined = attempt.join_next() => break joined,
                        () = &mut stable, if !stable_reached => {
                            stable_reached = true;
                            backoff.reset();
                            if std::mem::take(&mut failing) {
                                tracing::info!(
                                    task = name,
                                    "restarted background task is running again"
                                );
                            }
                        }
                    }
                };
                let failed = joined.and_then(Result::err);
                if stop.is_cancelled() {
                    if let Some(err) = failed {
                        match err.try_into_panic() {
                            Ok(panic) => std::panic::resume_unwind(panic),
                            Err(err) => {
                                tracing::error!(task = name, %err, "background task failed")
                            }
                        }
                    }
                    return;
                }
                let delay = backoff.next_delay();
                if !std::mem::replace(&mut failing, true) {
                    match failed {
                        Some(err) => tracing::error!(
                            task = name,
                            %err,
                            ?delay,
                            "background task failed; restarting with backoff"
                        ),
                        None => tracing::error!(
                            task = name,
                            ?delay,
                            "background task ended before shutdown; restarting with backoff"
                        ),
                    }
                }
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = tokio::time::sleep(delay) => {}
                }
            }
        });
    }

    /// Supervises every task of `set` under one `name`.
    pub(crate) fn adopt(&mut self, name: &'static str, mut set: JoinSet<()>) {
        let shutdown = self.shutdown.clone();
        self.tasks.spawn(async move {
            while let Some(joined) = set.join_next().await {
                match joined {
                    Ok(()) => Self::report_if_early(name, &shutdown),
                    Err(err) => tracing::error!(task = name, %err, "background task failed"),
                }
            }
        });
    }

    fn report_if_early(name: &'static str, shutdown: &CancellationToken) {
        if !shutdown.is_cancelled() {
            tracing::error!(task = name, "background task ended before shutdown");
        }
    }

    /// Joins every task, logging each failed join and continuing, then
    /// checkpoints the store: the writer thread is not joined, so awaiting
    /// the checkpoint is what guarantees queued writes are committed. Returns
    /// the number of tasks that failed to join.
    pub(crate) async fn drain(&mut self, writer: &StoreWriter) -> usize {
        let mut failed = 0;
        while let Some(joined) = self.tasks.join_next().await {
            if let Err(err) = joined {
                failed += 1;
                tracing::error!(%err, "runtime background task failed");
            }
        }
        if let Err(err) = writer.checkpoint().await {
            tracing::warn!(%err, "final store checkpoint failed");
        }
        failed
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tracing_subscriber::fmt::MakeWriter;

    use super::*;
    use crate::runtime::test_support::TempStore;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Capture {
        type Writer = Capture;
        fn make_writer(&'a self) -> Capture {
            self.clone()
        }
    }

    impl Capture {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    fn capture_logs() -> (Capture, tracing::subscriber::DefaultGuard) {
        let capture = Capture::default();
        let guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(capture.clone())
                .with_ansi(false)
                .finish(),
        );
        (capture, guard)
    }

    #[tokio::test]
    async fn a_task_returning_before_shutdown_is_logged_with_its_name() {
        let (logs, _guard) = capture_logs();
        let store = TempStore::open().await;
        let mut supervisor = TaskSupervisor::new(CancellationToken::new());
        supervisor.spawn("early-exit", async {});
        supervisor.drain(store.store.writer()).await;
        let text = logs.text();
        assert!(text.contains("ERROR"), "{text}");
        assert!(text.contains("early-exit"), "{text}");
    }

    #[tokio::test]
    async fn a_task_ending_after_shutdown_is_not_logged() {
        let (logs, _guard) = capture_logs();
        let store = TempStore::open().await;
        let shutdown = CancellationToken::new();
        let mut supervisor = TaskSupervisor::new(shutdown.clone());
        let waiting = shutdown.clone();
        supervisor.spawn("clean-exit", async move { waiting.cancelled().await });
        shutdown.cancel();
        supervisor.drain(store.store.writer()).await;
        assert!(!logs.text().contains("clean-exit"), "{}", logs.text());
    }

    fn backoff() -> RestartBackoff {
        RestartBackoff::new(
            Duration::from_secs(1),
            Duration::from_secs(4),
            Duration::from_secs(60),
        )
    }

    /// Ends early `failures` times (the last one by panicking), then runs
    /// until `stop`.
    fn flaky(
        runs: &Arc<AtomicU32>,
        failures: u32,
    ) -> impl FnMut(CancellationToken) -> BoxFuture + Send + 'static {
        let runs = runs.clone();
        move |stop: CancellationToken| {
            let run = runs.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move {
                if run == failures {
                    panic!("critical task blew up");
                }
                if run < failures {
                    return;
                }
                stop.cancelled().await;
            })
        }
    }

    type BoxFuture = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;

    #[tokio::test(start_paused = true)]
    async fn a_critical_task_is_restarted_with_backoff_and_logged_once_per_streak() {
        let (logs, _guard) = capture_logs();
        let store = TempStore::open().await;
        let shutdown = CancellationToken::new();
        let mut supervisor = TaskSupervisor::new(shutdown.clone());
        let runs = Arc::new(AtomicU32::new(0));
        supervisor.spawn_critical("critical", shutdown.clone(), backoff(), flaky(&runs, 3));

        // Ends at 0 s, restarts at 1 s (ends), at 3 s (panics), at 7 s.
        tokio::time::sleep(Duration::from_millis(6_500)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 3);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 4);
        let text = logs.text();
        assert_eq!(text.matches("restarting with backoff").count(), 1, "{text}");
        assert!(!text.contains("running again"), "{text}");

        tokio::time::sleep(Duration::from_secs(61)).await;
        assert_eq!(logs.text().matches("running again").count(), 1);
        assert_eq!(runs.load(Ordering::SeqCst), 4);

        shutdown.cancel();
        assert_eq!(supervisor.drain(store.store.writer()).await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_cancels_a_pending_restart() {
        let (_logs, _guard) = capture_logs();
        let store = TempStore::open().await;
        let shutdown = CancellationToken::new();
        let mut supervisor = TaskSupervisor::new(shutdown.clone());
        let runs = Arc::new(AtomicU32::new(0));
        supervisor.spawn_critical("critical", shutdown.clone(), backoff(), flaky(&runs, 100));

        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        shutdown.cancel();
        assert_eq!(supervisor.drain(store.store.writer()).await, 0);
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_failed_task_does_not_stop_the_others_or_the_checkpoint() {
        let (_logs, _guard) = capture_logs();
        let store = TempStore::open().await;
        store
            .store
            .settings()
            .set("k", b"v".to_vec(), 1)
            .await
            .expect("write");
        let wal = store.path("store.db-wal");
        assert!(std::fs::metadata(&wal).map_or(0, |m| m.len()) > 0);

        let shutdown = CancellationToken::new();
        let mut supervisor = TaskSupervisor::new(shutdown.clone());
        let ran = Arc::new(AtomicBool::new(false));
        supervisor.spawn("panics", async { panic!("boom") });
        let flag = ran.clone();
        let waiting = shutdown.clone();
        supervisor.spawn("survivor", async move {
            waiting.cancelled().await;
            flag.store(true, Ordering::SeqCst);
        });
        shutdown.cancel();

        let failed = supervisor.drain(store.store.writer()).await;
        assert_eq!(failed, 1);
        assert!(ran.load(Ordering::SeqCst));
        assert_eq!(std::fs::metadata(&wal).map_or(0, |m| m.len()), 0);
    }

    /// A Flatpak app holds the folder it started with, so the unit must keep
    /// it, and only a removal of the package may delete it.
    #[test]
    fn the_socket_folder_outlives_restarts_and_goes_with_the_package() {
        let unit = include_str!("../../dist/linux/arcane-uplink-agent.service");
        assert!(unit.lines().any(|l| l == "RuntimeDirectoryPreserve=yes"));

        const DELETE: &str = "rm -rf /run/arcane-uplink";
        let deletes = |script: &str| script.lines().filter(|line| line.trim() == DELETE).count();
        let postrm = include_str!("../../../../packaging/linux/agent/debian/postrm");
        assert_eq!(deletes(postrm), 1);
        assert!(postrm.contains(&format!(
            "if [ \"$1\" = \"remove\" ]; then\n            {DELETE}\n"
        )));
        let postun = include_str!("../../../../packaging/linux/agent/rpm/post_remove.sh");
        let (_, removal) = postun
            .split_once("if [ \"$1\" = \"0\" ]; then\n")
            .expect("the final removal branch");
        let (removal, _) = removal.split_once("\nfi\n").expect("its end");
        assert_eq!((deletes(removal), deletes(postun)), (1, 1));
        let tarball = include_str!("../../../../packaging/linux/tarball/uninstall.sh");
        assert_eq!(deletes(tarball), 1);
    }

    #[test]
    fn service_manager_restart_settings_are_present() {
        let unit = include_str!("../../dist/linux/arcane-uplink-agent.service");
        assert!(
            unit.lines().any(|l| l.trim() == "Restart=on-failure"),
            "systemd unit must restart the agent after an abort"
        );
        let postinstall = include_str!("../../../../packaging/windows/scripts/postinstall.ps1");
        assert!(
            postinstall.contains("sc.exe failure $ServiceName")
                && postinstall.contains("restart/5000/restart/60000/restart/60000"),
            "postinstall must configure SCM failure actions"
        );
        assert!(
            postinstall.contains("sc.exe failureflag $ServiceName 1"),
            "postinstall must set the SCM failure flag"
        );
    }
}
