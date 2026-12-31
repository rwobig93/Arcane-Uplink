//! The iced side of the host's widget manager.
//!
//! [`WidgetManager`] is synchronous and drives windows through [`WidgetWindowHost`]; iced only
//! changes windows through tasks returned from `update`. [`QueuedWindowHost`] therefore records
//! every call as a [`HostCommand`], and the widget runtime turns the queue into window tasks
//! after each update. Calls never re-enter the manager, as the trait requires.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::runtime::Handle;
use uplink_host::widgets::config::{WidgetConfig, WidgetMinSize, WidgetMode};
use uplink_host::widgets::desktop::platform_desktop_layer;
use uplink_host::widgets::{
    ConfigStore, DesktopLayer, ModeAvailability, WidgetFeedHub, WidgetManager, WidgetView,
    WidgetWindowHost,
};

use super::kind::WidgetKind;

/// Quiet period before dragged or resized geometry is written.
const GEOMETRY_SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

/// One window operation the manager asked for, in call order.
#[derive(Debug, Clone, PartialEq)]
pub enum HostCommand {
    Open(WidgetConfig),
    Destroy {
        id: String,
        current: WidgetMode,
    },
    SetVisible {
        id: String,
        visible: bool,
    },
    SetLayer {
        id: String,
        from: WidgetMode,
        to: WidgetMode,
    },
    PushConfig(WidgetView),
    SetMinSize {
        id: String,
        min_size: WidgetMinSize,
    },
    Changed,
}

#[derive(Debug, Default)]
struct CommandQueue {
    commands: Mutex<Vec<HostCommand>>,
    revision: AtomicU64,
}

impl CommandQueue {
    fn push(&self, command: HostCommand) {
        self.commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(command);
    }

    fn take(&self) -> Vec<HostCommand> {
        std::mem::take(&mut *self.commands.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// [`WidgetWindowHost`] that queues every call for the widget runtime.
///
/// `set_layer` reports success right away: attaching to the desktop layer has to run on the
/// window's thread inside a window task, so a failure surfaces later (logged, the window drops
/// back to normal stacking and the user is told).
pub struct QueuedWindowHost {
    queue: Arc<CommandQueue>,
    desktop: Arc<dyn DesktopLayer>,
}

impl WidgetWindowHost for QueuedWindowHost {
    fn desktop_availability(&self) -> ModeAvailability {
        self.desktop.availability()
    }

    fn always_on_top_availability(&self) -> ModeAvailability {
        self.desktop.always_on_top_availability()
    }

    fn dock_availability(&self) -> ModeAvailability {
        self.desktop.dock_availability()
    }

    fn open(&self, widget: &WidgetConfig) -> Result<(), String> {
        self.queue.push(HostCommand::Open(widget.clone()));
        Ok(())
    }

    fn destroy(&self, id: &str, current: WidgetMode) {
        self.queue.push(HostCommand::Destroy {
            id: id.to_owned(),
            current,
        });
    }

    fn set_visible(&self, id: &str, visible: bool) {
        self.queue.push(HostCommand::SetVisible {
            id: id.to_owned(),
            visible,
        });
    }

    fn set_layer(&self, id: &str, from: WidgetMode, to: WidgetMode) -> Result<(), String> {
        self.queue.push(HostCommand::SetLayer {
            id: id.to_owned(),
            from,
            to,
        });
        Ok(())
    }

    fn push_config(&self, view: &WidgetView) {
        self.queue.push(HostCommand::PushConfig(view.clone()));
    }

    fn set_min_size(&self, id: &str, min_size: WidgetMinSize) {
        self.queue.push(HostCommand::SetMinSize {
            id: id.to_owned(),
            min_size,
        });
    }

    fn announce_changed(&self) {
        self.queue.revision.fetch_add(1, Ordering::Relaxed);
        self.queue.push(HostCommand::Changed);
    }
}

/// The widget manager and its command queue, shared through the app context. The Widgets
/// page manages widgets through [`WidgetsHandle::manager`] and refreshes its overview when
/// [`WidgetsHandle::revision`] moves.
#[derive(Clone)]
pub struct WidgetsHandle {
    manager: Arc<WidgetManager>,
    queue: Arc<CommandQueue>,
    desktop: Arc<dyn DesktopLayer>,
}

impl WidgetsHandle {
    /// `config_dir` holds `widgets.json`; without one the widgets live in a scratch file.
    pub fn new(config_dir: Option<PathBuf>, feed: Arc<WidgetFeedHub>) -> Self {
        Self::with_desktop(config_dir, feed, platform_desktop_layer())
    }

    pub fn with_desktop(
        config_dir: Option<PathBuf>,
        feed: Arc<WidgetFeedHub>,
        desktop: Arc<dyn DesktopLayer>,
    ) -> Self {
        let dir = config_dir.unwrap_or_else(|| {
            std::env::temp_dir().join(format!("uplink-app-widgets-{}", std::process::id()))
        });
        let queue = Arc::new(CommandQueue::default());
        let host = Arc::new(QueuedWindowHost {
            queue: Arc::clone(&queue),
            desktop: Arc::clone(&desktop),
        });
        let manager =
            WidgetManager::new(ConfigStore::in_dir(&dir), host, feed).feed_only_for(|kind| {
                WidgetKind::from_id(kind).is_none_or(WidgetKind::reads_snapshots)
            });
        let manager = Arc::new(manager);
        Self {
            manager,
            queue,
            desktop,
        }
    }

    pub fn manager(&self) -> &Arc<WidgetManager> {
        &self.manager
    }

    /// Bumped whenever the widget list, a mode or a setting changed.
    pub fn revision(&self) -> u64 {
        self.queue.revision.load(Ordering::Relaxed)
    }

    pub fn desktop(&self) -> &Arc<dyn DesktopLayer> {
        &self.desktop
    }

    pub(super) fn take_commands(&self) -> Vec<HostCommand> {
        self.queue.take()
    }

    /// Writes dragged and resized geometry after a quiet period, for as long as the runtime
    /// lives. Pending geometry is also flushed on exit.
    pub fn start_saver(&self, runtime: &Handle) {
        let manager = Arc::clone(&self.manager);
        runtime.spawn(async move {
            loop {
                manager.save_requested().notified().await;
                tokio::time::sleep(GEOMETRY_SAVE_DEBOUNCE).await;
                manager.flush();
            }
        });
    }
}

impl std::fmt::Debug for WidgetsHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WidgetsHandle")
            .field("revision", &self.revision())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_host::widgets::desktop::UnavailableDesktopLayer;
    use uplink_host::widgets::NewWidget;

    use super::*;

    fn handle(name: &str, runtime: &tokio::runtime::Runtime) -> WidgetsHandle {
        let _guard = runtime.enter();
        let host = Arc::new(uplink_host::ipc::HostHandle::start(Arc::new(NoEvents)));
        let feed = Arc::new(WidgetFeedHub::new(host, runtime.handle().clone()));
        handle_on(name, feed)
    }

    fn handle_on(name: &str, feed: Arc<WidgetFeedHub>) -> WidgetsHandle {
        let dir = std::env::temp_dir().join(format!(
            "uplink-app-widget-host-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        WidgetsHandle::with_desktop(
            Some(dir),
            feed,
            Arc::new(UnavailableDesktopLayer::new("not here")),
        )
    }

    struct NoEvents;

    impl uplink_host::events::HostEvents for NoEvents {
        fn emit(&self, _event: uplink_host::events::HostEvent) {}
    }

    #[test]
    fn only_a_widget_that_reads_the_feed_starts_it() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let host = Arc::new(uplink_host::ipc::HostHandle::start(Arc::new(NoEvents)));
        let hub = Arc::new(WidgetFeedHub::new(host, runtime.handle().clone()));
        let handle = handle_on("feed", Arc::clone(&hub));
        let add = |kind: WidgetKind| {
            let manager = handle.manager();
            manager
                .add(NewWidget {
                    kind: kind.id().into(),
                    mode: WidgetMode::Window,
                    width: 440.0,
                    height: 240.0,
                    min_size: None,
                    settings: kind.default_settings(),
                })
                .unwrap()
        };
        // A refresh is taken only while the feed runs.
        add(WidgetKind::MemoryGrid);
        assert!(!hub.request_refresh());
        let reader = add(WidgetKind::Gauges);
        assert!(hub.request_refresh());
        handle.manager().remove(&reader.id).unwrap();
        assert!(!hub.request_refresh());
    }

    #[test]
    fn manager_calls_arrive_as_ordered_commands() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let handle = handle("ordered", &runtime);
        let view = handle
            .manager()
            .add(NewWidget {
                kind: "full".into(),
                mode: WidgetMode::OnDesktop,
                width: 940.0,
                height: 48.0,
                min_size: None,
                settings: json!({ "tiles": null }),
            })
            .unwrap();
        let commands = handle.take_commands();
        assert!(matches!(&commands[0], HostCommand::Open(c) if c.id == view.id));
        assert!(matches!(
            &commands[1],
            HostCommand::SetVisible { visible: true, .. }
        ));
        assert_eq!(commands.last(), Some(&HostCommand::Changed));
        assert!(handle.revision() >= 1);
        assert!(handle.take_commands().is_empty());
    }
}
