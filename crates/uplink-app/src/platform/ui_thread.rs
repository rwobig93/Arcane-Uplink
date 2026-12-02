//! Runs closures on the thread that owns the window event loop.
//!
//! Windows shows the location consent prompt only for a request started on that thread. Tasks go
//! through a channel into an iced subscription, and the shell runs them from `update`. Other
//! platforms never queue anything, so the subscription stays idle there.

use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use iced::futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use iced::futures::{Stream, StreamExt};
use iced::Subscription;
use uplink_host::geolocation::UiThread;

type Job = Box<dyn FnOnce() + Send>;

/// One queued closure; clonable so it can travel as a message, runs at most once.
#[derive(Clone)]
pub struct UiTask(Arc<Mutex<Option<Job>>>);

impl fmt::Debug for UiTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UiTask")
    }
}

impl UiTask {
    pub fn run(&self) {
        let job = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(job) = job {
            job();
        }
    }
}

struct Channel {
    tx: UnboundedSender<UiTask>,
    rx: Mutex<Option<UnboundedReceiver<UiTask>>>,
}

fn channel() -> &'static Channel {
    static CHANNEL: OnceLock<Channel> = OnceLock::new();
    CHANNEL.get_or_init(|| {
        let (tx, rx) = unbounded();
        Channel {
            tx,
            rx: Mutex::new(Some(rx)),
        }
    })
}

struct ShellUiThread;

impl UiThread for ShellUiThread {
    fn run(&self, task: Job) -> Result<(), String> {
        let task = UiTask(Arc::new(Mutex::new(Some(task))));
        channel()
            .tx
            .unbounded_send(task)
            .map_err(|_| "the window event loop is not running".to_owned())
    }
}

/// The handle to pass to `DeviceLocator::with_ui_thread`.
pub fn handle() -> Arc<dyn UiThread> {
    Arc::new(ShellUiThread)
}

/// Queued tasks, to be run by the shell. `Subscription::run` takes a plain `fn`, so the receiver
/// lives in a process-wide slot and can be handed out once.
pub fn subscription() -> Subscription<UiTask> {
    Subscription::run(stream)
}

fn stream() -> impl Stream<Item = UiTask> {
    let rx = channel()
        .rx
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    iced::futures::stream::iter(rx).flatten()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[test]
    fn queued_task_runs_once() {
        let count = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&count);
        let task = UiTask(Arc::new(Mutex::new(Some(Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }) as Job))));
        task.clone().run();
        task.run();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
