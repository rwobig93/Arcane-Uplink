//! The widget runtime: owns every open widget window, applies what the widget manager asked
//! for, follows the tray and main window, and fans the host broadcast out to the windows.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use iced::futures::stream::{self, Stream};
use iced::window::{self, Mode};
use iced::{event, Element, Event, Size, Subscription, Task};
use tokio::sync::broadcast::error::RecvError;
use uplink_host::hostlog::HostLog;
use uplink_host::widgets::config::{WidgetConfig, WidgetMode};
use uplink_host::widgets::{WidgetFeed, WidgetFeedHub, WidgetManager};

use super::host::{HostCommand, WidgetsHandle};
use super::lib::feed::FeedFrame;
use super::window::{
    chain, creation_settings, destroy, level_for, min_size_for, relayer, to_min_size, WidgetWindow,
};
use super::{Message, WindowEvent};
use crate::kit::badge::Tone;
use crate::kit::toast::ToastOptions;
use crate::motion::Animate;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::WindowKind;

/// Upper bound on manager round trips per update (a minimum-size update queues one more).
const MAX_DRAIN_ROUNDS: usize = 8;
/// Animation tick while a widget eases. Every tick redraws every open window of the daemon,
/// and the easing is mostly sub-pixel sparkline sliding, so 30 fps keeps widgets inside their
/// CPU budget without visible loss.
const FRAME_INTERVAL: Duration = Duration::from_millis(33);

/// A window the manager asked for in this update, created once its layer and visibility for
/// the same update are known.
#[derive(Debug)]
struct PendingOpen {
    config: WidgetConfig,
    layer: WidgetMode,
    visible: bool,
}

pub struct Runtime {
    handle: WidgetsHandle,
    hub: Arc<WidgetFeedHub>,
    windows: HashMap<String, WidgetWindow>,
    /// The tray's "Hide widgets" state last applied to the manager.
    hidden_by_user: bool,
    /// Main window visibility last followed; `None` until the main window was first shown, so a
    /// start in the tray does not hide widgets that were just restored.
    main_visible: Option<bool>,
    keep_open: Option<bool>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("windows", &self.windows.len())
            .field("hidden_by_user", &self.hidden_by_user)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// Starts the geometry saver and reopens the widgets that were open at last exit; their
    /// windows are created by the next [`Runtime::sync`].
    pub fn new(ctx: &AppCtx) -> Self {
        let handle = ctx.widgets.clone();
        handle.start_saver(&ctx.runtime);
        handle.manager().restore();
        Self {
            handle,
            hub: Arc::clone(&ctx.feed_hub),
            windows: HashMap::new(),
            hidden_by_user: false,
            main_visible: None,
            keep_open: None,
        }
    }

    pub fn handle(&self) -> &WidgetsHandle {
        &self.handle
    }

    /// Applies whatever changed during an update: the tray's hide toggle, the main window's
    /// visibility and the manager's queued window calls. Widget windows are registered in
    /// `shell_windows` so the shell routes their views here.
    pub fn sync(
        &mut self,
        ctx: &mut AppCtx,
        shell_windows: &mut HashMap<window::Id, WindowKind>,
    ) -> Task<Message> {
        let manager = Arc::clone(self.handle.manager());
        if ctx.tray.widgets_hidden() != self.hidden_by_user {
            self.hidden_by_user = manager.toggle_hidden();
        }
        match (self.main_visible, ctx.main_visible) {
            (None, true) => self.main_visible = Some(true),
            (Some(was), now) if was != now => {
                self.main_visible = Some(now);
                if now {
                    manager.main_shown();
                } else {
                    manager.main_hidden();
                }
            }
            _ => {}
        }

        let mut tasks = Vec::new();
        let mut changed = self.keep_open.is_none();
        for _ in 0..MAX_DRAIN_ROUNDS {
            let commands = self.handle.take_commands();
            if commands.is_empty() {
                break;
            }
            let mut pending: Vec<PendingOpen> = Vec::new();
            for command in commands {
                changed |= command == HostCommand::Changed;
                if let Some(task) = self.apply(command, &mut pending, ctx) {
                    tasks.push(task);
                }
            }
            for open in pending {
                tasks.push(self.open(open, ctx, shell_windows));
            }
        }

        if changed {
            let overview = manager.overview();
            let keep = overview.keep_open_when_main_closed
                && overview.widgets.iter().any(|w| w.effective_mode.is_some());
            if self.keep_open != Some(keep) {
                self.keep_open = Some(keep);
                ctx.startup.set_keep_widgets_open(keep);
            }
        }
        Task::batch(tasks)
    }

    fn apply(
        &mut self,
        command: HostCommand,
        pending: &mut Vec<PendingOpen>,
        ctx: &AppCtx,
    ) -> Option<Task<Message>> {
        let unit = ctx.ui.network_rate_unit;
        let desktop = Arc::clone(self.handle.desktop());
        match command {
            HostCommand::Open(config) => {
                let known = self.windows.contains_key(&config.id)
                    || pending.iter().any(|p| p.config.id == config.id);
                if !known {
                    pending.push(PendingOpen {
                        config,
                        layer: WidgetMode::Window,
                        visible: false,
                    });
                }
                None
            }
            HostCommand::SetLayer { id, from, to } => {
                if let Some(open) = pending.iter_mut().find(|p| p.config.id == id) {
                    open.layer = to;
                    return None;
                }
                let entry = self.windows.get_mut(&id)?;
                entry.layer = to;
                Some(relayer(&id, entry.window, from, to, &desktop))
            }
            HostCommand::SetVisible { id, visible } => {
                if let Some(open) = pending.iter_mut().find(|p| p.config.id == id) {
                    open.visible = visible;
                    return None;
                }
                let entry = self.windows.get_mut(&id)?;
                entry.visible = visible;
                let mode = if visible {
                    Mode::Windowed
                } else {
                    Mode::Hidden
                };
                Some(window::set_mode(entry.window, mode))
            }
            HostCommand::Destroy { id, current } => {
                pending.retain(|p| p.config.id != id);
                let entry = self.windows.remove(&id)?;
                HostLog::record(format_args!("widget: closing window 'widget-{id}'"));
                Some(destroy(entry.window, current, &desktop))
            }
            HostCommand::PushConfig(view) => {
                if let Some(open) = pending.iter_mut().find(|p| p.config.id == view.id) {
                    open.config.settings = view.settings;
                    return None;
                }
                let entry = self.windows.get_mut(&view.id)?;
                entry.set_settings(&view.settings, unit, &ctx.clock);
                follow_min_size(self.handle.manager(), entry);
                None
            }
            HostCommand::SetMinSize { id, min_size } => {
                if let Some(open) = pending.iter_mut().find(|p| p.config.id == id) {
                    open.config.min_size = Some(min_size);
                    return None;
                }
                let entry = self.windows.get_mut(&id)?;
                let size = Size::new(min_size.width as f32, min_size.height as f32);
                Some(entry.set_min_size(size))
            }
            HostCommand::Changed => None,
        }
    }

    fn open(
        &mut self,
        open: PendingOpen,
        ctx: &AppCtx,
        shell_windows: &mut HashMap<window::Id, WindowKind>,
    ) -> Task<Message> {
        let PendingOpen {
            config,
            layer,
            visible,
        } = open;
        let desktop = Arc::clone(self.handle.desktop());
        let level = level_for(layer, desktop.stacking());
        // The replayed snapshot already decides how many tiles show, so the window is created
        // with the minimum they need.
        let mut min_size = min_size_for(&config);
        let mut entry = WidgetWindow::new(
            &config,
            window::Id::unique(),
            layer,
            visible,
            Size::ZERO,
            min_size,
        );
        for frame in self.handle.manager().feed_replay() {
            entry.feed.reduce_replay(&FeedFrame::decode(frame));
        }
        entry.refresh(ctx.ui.network_rate_unit, &ctx.clock);
        if let Some(wanted) = entry.wanted_min_size() {
            min_size = wanted;
            entry.min_size = wanted;
            let _ = self
                .handle
                .manager()
                .set_min_size(&config.id, to_min_size(wanted));
        }
        let settings = creation_settings(&config, level, visible, min_size);
        entry.size = settings.size;
        let (window_id, opened) = window::open(settings);
        entry.window = window_id;
        shell_windows.insert(window_id, WindowKind::Widget(config.id.clone()));
        HostLog::record(format_args!(
            "widget: window 'widget-{}' created ({:?})",
            config.id, layer
        ));
        self.windows.insert(config.id.clone(), entry);

        let mut steps = vec![opened.discard()];
        if layer == WidgetMode::OnDesktop {
            steps.push(relayer(
                &config.id,
                window_id,
                WidgetMode::Window,
                WidgetMode::OnDesktop,
                &desktop,
            ));
        }
        chain(steps)
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        let manager = Arc::clone(self.handle.manager());
        match message {
            Message::Feed(feed) => {
                let frame = FeedFrame::decode(feed);
                let unit = ctx.ui.network_rate_unit;
                for entry in self.windows.values_mut() {
                    entry.feed.reduce(&frame);
                    entry.refresh(unit, &ctx.clock);
                    follow_min_size(&manager, entry);
                }
                Task::none()
            }
            Message::Frame(_) => Task::none(),
            Message::Window(window_id, event) => self.on_window_event(window_id, event),
            Message::Drag(id) => self
                .windows
                .get(&id)
                .map_or_else(Task::none, |entry| window::drag(entry.window)),
            Message::Resize(id, direction) => {
                self.windows.get(&id).map_or_else(Task::none, |entry| {
                    window::drag_resize(entry.window, direction)
                })
            }
            Message::Close(id) => {
                let Some(entry) = self.windows.remove(&id) else {
                    return Task::none();
                };
                HostLog::record(format_args!(
                    "widget: window 'widget-{id}' closed by the user"
                ));
                manager.on_user_closed(&id);
                destroy(entry.window, entry.layer, self.handle.desktop())
            }
            Message::ToggleExpand(id) => self
                .windows
                .get_mut(&id)
                .map_or_else(Task::none, WidgetWindow::toggle_expand),
            Message::Expand { id, position, area } => self
                .windows
                .get_mut(&id)
                .map_or_else(Task::none, |entry| entry.expand(position, area)),
            Message::LayerApplied { id, result } => {
                let Err(reason) = result else {
                    return Task::none();
                };
                HostLog::record(format_args!(
                    "widget: 'widget-{id}' could not go on the desktop layer: {reason}"
                ));
                ctx.toast(
                    ToastOptions::new(format!("Widget kept as a normal window: {reason}"))
                        .tone(Tone::Warning),
                );
                self.handle.manager().layer_failed(&id, &reason);
                match self.windows.get_mut(&id) {
                    Some(entry) => {
                        entry.layer = WidgetMode::Window;
                        window::set_level(entry.window, window::Level::Normal)
                    }
                    None => Task::none(),
                }
            }
        }
    }

    fn on_window_event(&mut self, window_id: window::Id, event: WindowEvent) -> Task<Message> {
        let Some(id) = self
            .windows
            .values()
            .find(|entry| entry.window == window_id)
            .map(|entry| entry.widget.clone())
        else {
            return Task::none();
        };
        let manager = Arc::clone(self.handle.manager());
        match event {
            WindowEvent::Moved(position) => {
                if let Some(entry) = self.windows.get_mut(&id) {
                    if entry.moved(position) {
                        manager.record_position(&id, f64::from(position.x), f64::from(position.y));
                    }
                }
                Task::none()
            }
            WindowEvent::Resized(size) => {
                if let Some(entry) = self.windows.get_mut(&id) {
                    if entry.resized(size) {
                        manager.record_size(&id, f64::from(size.width), f64::from(size.height));
                    }
                }
                Task::none()
            }
            // The shell closes the window itself; only the bookkeeping happens here.
            WindowEvent::CloseRequested => {
                let Some(entry) = self.windows.remove(&id) else {
                    return Task::none();
                };
                HostLog::record(format_args!(
                    "widget: window 'widget-{id}' closed by the user"
                ));
                manager.on_user_closed(&id);
                if entry.layer == WidgetMode::OnDesktop {
                    return destroy(entry.window, entry.layer, self.handle.desktop());
                }
                Task::none()
            }
            WindowEvent::Closed => {
                if self.windows.remove(&id).is_some() {
                    manager.on_user_closed(&id);
                }
                Task::none()
            }
        }
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        if self.windows.is_empty() {
            return Subscription::none();
        }
        let animating = ctx
            .clock
            .any_active(self.windows.values().map(|entry| entry as &dyn Animate));
        Subscription::batch([
            Subscription::run_with(FeedSource(Arc::clone(&self.hub)), feed_frames)
                .map(Message::Feed),
            event::listen_with(window_event).map(|(id, event)| Message::Window(id, event)),
            if animating {
                iced::time::every(FRAME_INTERVAL).map(Message::Frame)
            } else {
                Subscription::none()
            },
        ])
    }

    /// Content of the widget window `id`.
    pub fn view<'a>(&'a self, id: &str, ctx: &ViewCtx) -> Element<'a, Message> {
        match self.windows.get(id) {
            Some(entry) => entry.view(&ctx.palette, ctx.clock),
            None => iced::widget::space().into(),
        }
    }

    /// Writes pending geometry; called on exit.
    pub fn flush(&self) {
        self.handle.manager().flush();
    }
}

fn window_event(
    event: Event,
    _status: event::Status,
    id: window::Id,
) -> Option<(window::Id, WindowEvent)> {
    let Event::Window(event) = event else {
        return None;
    };
    let event = match event {
        window::Event::Moved(position) => WindowEvent::Moved(position),
        window::Event::Resized(size) => WindowEvent::Resized(size),
        window::Event::CloseRequested => WindowEvent::CloseRequested,
        window::Event::Closed => WindowEvent::Closed,
        _ => return None,
    };
    Some((id, event))
}

/// Identifies the broadcast subscription by the hub it listens to.
struct FeedSource(Arc<WidgetFeedHub>);

impl Hash for FeedSource {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

fn feed_frames(source: &FeedSource) -> impl Stream<Item = WidgetFeed> {
    let (_, receiver) = source.0.subscribe();
    stream::unfold(receiver, |mut receiver| async move {
        loop {
            match receiver.recv().await {
                Ok(frame) => return Some((frame, receiver)),
                // A slow window skips ahead; frames are periodic snapshots.
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return None,
            }
        }
    })
}

/// Persists and applies the minimum the window's shown tiles need, when it changed. The
/// manager queues the live push, which the next sync applies.
fn follow_min_size(manager: &WidgetManager, entry: &WidgetWindow) {
    if let Some(wanted) = entry.wanted_min_size() {
        let _ = manager.set_min_size(&entry.widget, to_min_size(wanted));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_host::widgets::config::WidgetMinSize;
    use uplink_host::widgets::NewWidget;

    use super::*;

    fn scratch_ctx(runtime: &tokio::runtime::Runtime, name: &str) -> AppCtx {
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let dir = std::env::temp_dir().join(format!(
            "uplink-app-widget-runtime-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        ctx.widgets = WidgetsHandle::new(Some(dir), Arc::clone(&ctx.feed_hub));
        ctx
    }

    fn full_widget() -> NewWidget {
        NewWidget {
            kind: "full".into(),
            mode: WidgetMode::AlwaysOnTop,
            width: 940.0,
            height: 48.0,
            min_size: Some(WidgetMinSize {
                width: 940.0,
                height: 48.0,
            }),
            settings: json!({ "tiles": null }),
        }
    }

    #[test]
    fn an_added_widget_gets_a_registered_window_in_its_mode() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "added");
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(shell.is_empty());
        assert_eq!(widgets.keep_open, Some(false));

        let view = ctx.widgets.manager().add(full_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        let entry = &widgets.windows[&view.id];
        assert_eq!(
            shell.get(&entry.window),
            Some(&WindowKind::Widget(view.id.clone()))
        );
        assert_eq!(entry.layer, WidgetMode::AlwaysOnTop);
        assert!(entry.visible);
        assert_eq!(widgets.keep_open, Some(true));

        ctx.widgets.manager().remove(&view.id).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(widgets.windows.is_empty());
        assert_eq!(widgets.keep_open, Some(false));
    }

    #[test]
    fn widgets_follow_a_hidden_main_window_only_once_it_was_shown() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "follow");
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        let view = ctx.widgets.manager().add(full_widget()).unwrap();
        ctx.widgets.manager().set_keep_open(false);
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(
            widgets.windows[&view.id].visible,
            "a start in the tray keeps them"
        );

        ctx.main_visible = true;
        let _ = widgets.sync(&mut ctx, &mut shell);
        ctx.main_visible = false;
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(!widgets.windows[&view.id].visible);
        ctx.main_visible = true;
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(widgets.windows[&view.id].visible);
    }

    #[test]
    fn a_user_close_records_the_widget_closed() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "close");
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        let view = ctx.widgets.manager().add(full_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        let _ = widgets.update(Message::Close(view.id.clone()), &mut ctx);
        assert!(widgets.windows.is_empty());
        assert!(!ctx.widgets.manager().view(&view.id).unwrap().open);
    }
}
