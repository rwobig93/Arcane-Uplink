//! Background task supervision: a task that ends while the runtime is still
//! running is logged with its name, and shutdown joins every task even when
//! some of them failed.

use std::future::Future;

use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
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
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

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
}
