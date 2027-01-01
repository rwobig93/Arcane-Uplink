//! The widget runtime: owns every open widget window, applies what the widget manager asked
//! for, follows the tray and main window, and fans the host broadcast out to the windows.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::futures::stream::{self, Stream};
use iced::window::{self, Mode};
use iced::{event, Element, Event, Point, Size, Subscription, Task};
use uplink_host::hostlog::HostLog;
use uplink_host::widgets::config::{WidgetConfig, WidgetMode};
use uplink_host::widgets::{WidgetFeed, WidgetFeedHub, WidgetManager};

use super::host::{HostCommand, WidgetsHandle};
use super::lib::feed::FeedFrame;
use super::memory_feed::MemoryFeed;
use super::menu::{confirm_click_through, WidgetMenu};
use super::window::{
    can_fit_width, chain, creation_settings, destroy, dock_on_current_display, level_for,
    min_size_for, passthrough, relayer, to_min_size, Placement, WidgetWindow,
};
use super::{MenuRequest, Message, WindowEvent};
use crate::config::HomeLocation;
use crate::features::network::SharedLiveFeed;
use crate::features::Route;
use crate::kit::toast::ToastOptions;
use crate::scale::AppScale;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::popup::{Anchor, PopupKind, PopupRequest};
use crate::shell::WindowKind;

/// Upper bound on manager round trips per update (a minimum-size update queues one more).
const MAX_DRAIN_ROUNDS: usize = 8;
/// How long a widget shows "Refreshed" after "Refresh now".
const REFRESHED_FOR: Duration = Duration::from_millis(1500);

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
    /// The user confirmed click-through once this session; later requests apply directly.
    click_through_confirmed: bool,
    /// Tags each "Refreshed" note so an older timer cannot hide a newer note.
    refresh_tag: u64,
    /// The Network screen's live feed, drawn by network map windows.
    network: SharedLiveFeed,
    /// Feed version and home location the map windows last took.
    network_seen: Option<(u64, Option<HomeLocation>)>,
    /// The one memory poll of all memory grid windows.
    memory: MemoryFeed,
    /// The interface scale the open windows are laid out for.
    scale: AppScale,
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
            click_through_confirmed: false,
            refresh_tag: 0,
            network: ctx.network_live.clone(),
            network_seen: None,
            memory: MemoryFeed::new(ctx.host.clone()),
            scale: ctx.app_scale,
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
        if self.scale != ctx.app_scale {
            tasks.push(self.rescale(ctx.app_scale));
        }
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
            }
        }
        self.follow_network(ctx);
        tasks.push(self.follow_memory());
        Task::batch(tasks)
    }

    /// Hands a changed live network feed or home location to the map windows, and tells the
    /// Network screen how many maps show: its one live subscription stays open while any does.
    fn follow_network(&mut self, ctx: &mut AppCtx) {
        ctx.network_map_widgets = self
            .windows
            .values()
            .filter(|entry| entry.visible && entry.reads_network())
            .count();
        let seen = (self.network.version(), ctx.ui.home_location);
        if self.network_seen == Some(seen) {
            return;
        }
        self.network_seen = Some(seen);
        let live = self.network.snapshot();
        for entry in self
            .windows
            .values_mut()
            .filter(|entry| entry.reads_network())
        {
            entry.apply_network(&live, seen.1);
        }
    }

    /// Counts the memory grids showing, so the memory is only asked for while there is one.
    fn follow_memory(&mut self) -> Task<Message> {
        let shown = self
            .windows
            .values()
            .filter(|entry| entry.visible && entry.reads_memory())
            .count();
        self.memory.follow(shown)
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
                let placement = self.placement(&id, ctx.app_scale)?;
                let entry = self.windows.get_mut(&id)?;
                entry.layer = to;
                entry.monitor = placement.monitor.clone();
                if to == WidgetMode::Dock {
                    entry.cancel_fit_width();
                }
                if to == WidgetMode::Dock && from != WidgetMode::Dock && placement.monitor.is_none()
                {
                    return Some(dock_on_current_display(
                        &id,
                        entry.window,
                        from,
                        &desktop,
                        &placement,
                        self.handle.manager(),
                    ));
                }
                Some(relayer(&id, entry.window, from, to, &desktop, &placement))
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
                    open.config.click_through = view.click_through;
                    open.config.smooth_animations = view.smooth_animations;
                    open.config.monitor = view.monitor;
                    return None;
                }
                let entry = self.windows.get_mut(&view.id)?;
                entry.set_smooth(view.smooth_animations);
                entry.set_settings(&view.settings, unit, &ctx.clock);
                follow_min_size(self.handle.manager(), entry);
                let passthrough = entry.set_click_through(view.click_through);
                let redock = (entry.docked() && entry.monitor != view.monitor).then(|| {
                    entry.monitor = view.monitor.clone();
                    let placement = Placement {
                        monitor: view.monitor.clone(),
                        geometry: view.geometry,
                        app: ctx.app_scale,
                    };
                    relayer(
                        &view.id,
                        entry.window,
                        WidgetMode::Dock,
                        WidgetMode::Dock,
                        &desktop,
                        &placement,
                    )
                });
                match (passthrough, redock) {
                    (None, None) => None,
                    (one, other) => Some(chain(one.into_iter().chain(other).collect())),
                }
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

    /// Where widget `id` docks and returns to, from its saved config.
    fn placement(&self, id: &str, app: AppScale) -> Option<Placement> {
        let view = self.handle.manager().view(id).ok()?;
        Some(Placement {
            monitor: view.monitor,
            geometry: view.geometry,
            app,
        })
    }

    /// Lays every open window out for a new interface scale, where it is.
    fn rescale(&mut self, app: AppScale) -> Task<Message> {
        self.scale = app;
        let manager = Arc::clone(self.handle.manager());
        let desktop = Arc::clone(self.handle.desktop());
        let docked: HashMap<String, Placement> = self
            .windows
            .values()
            .filter(|entry| entry.docked())
            .filter_map(|entry| Some((entry.widget.clone(), self.placement(&entry.widget, app)?)))
            .collect();
        let tasks: Vec<Task<Message>> = self
            .windows
            .values_mut()
            .map(|entry| {
                let width = entry.size.width;
                let resized = entry.rescale(app);
                // A fit-width strip keeps its width on screen, so its content width changed.
                if entry.size.width != width {
                    let (width, height) = (entry.size.width, entry.size.height);
                    manager.record_size(&entry.widget, f64::from(width), f64::from(height));
                }
                let placed = match docked.get(&entry.widget) {
                    Some(placement) => relayer(
                        &entry.widget,
                        entry.window,
                        WidgetMode::Dock,
                        WidgetMode::Dock,
                        &desktop,
                        placement,
                    ),
                    None => entry
                        .keep_on_screen(&desktop)
                        .chain(entry.keep_fit_width(&desktop)),
                };
                resized.chain(placed)
            })
            .collect();
        Task::batch(tasks)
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
        if entry.reads_network() {
            entry.apply_network(&self.network.snapshot(), ctx.ui.home_location);
        }
        entry.app = ctx.app_scale;
        entry.refresh(ctx.ui.network_rate_unit, &ctx.clock);
        if let Some(wanted) = entry.wanted_min_size() {
            min_size = wanted;
            entry.min_size = wanted;
            let _ = self
                .handle
                .manager()
                .set_min_size(&config.id, to_min_size(wanted));
        }
        let settings = creation_settings(
            &config,
            level,
            visible,
            min_size,
            ctx.secondary_transparency,
            ctx.app_scale,
        );
        entry.size = settings.size;
        let (window_id, opened) = window::open(settings);
        entry.window = window_id;
        if entry.reads_memory() {
            self.memory.opened();
        }
        // A restored strip may no longer fit the displays it comes back to.
        let fit_width = entry.keep_fit_width(&desktop);
        // A position saved at a smaller interface scale may not hold the larger window.
        let on_screen = if ctx.app_scale == AppScale::default() {
            Task::none()
        } else {
            entry.keep_on_screen(&desktop)
        };
        shell_windows.insert(window_id, WindowKind::Widget(config.id.clone()));
        HostLog::record(format_args!(
            "widget: window 'widget-{}' created ({:?})",
            config.id, layer
        ));
        self.windows.insert(config.id.clone(), entry);

        let mut steps = vec![opened.discard()];
        if restores_to_current_display(layer, &config) {
            steps.push(dock_on_current_display(
                &config.id,
                window_id,
                WidgetMode::Window,
                &desktop,
                &Placement::of(&config, ctx.app_scale),
                self.handle.manager(),
            ));
        } else if matches!(layer, WidgetMode::OnDesktop | WidgetMode::Dock) {
            steps.push(relayer(
                &config.id,
                window_id,
                WidgetMode::Window,
                layer,
                &desktop,
                &Placement::of(&config, ctx.app_scale),
            ));
        }
        if config.click_through {
            steps.push(passthrough(window_id, true));
        }
        steps.push(on_screen);
        steps.push(fit_width);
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
            Message::MemoryPoll => self.memory.request(),
            Message::MemoryLoaded(reading) => {
                self.memory.finished();
                for entry in self.windows.values_mut() {
                    entry.apply_memory(&reading, &ctx.clock);
                }
                Task::none()
            }
            Message::Window(window_id, event) => self.on_window_event(window_id, event),
            Message::Drag(id) => self
                .windows
                .get_mut(&id)
                .map_or_else(Task::none, |entry| entry.drag(Instant::now())),
            Message::Resize(id, direction) => self
                .windows
                .get(&id)
                .filter(|entry| !entry.docked())
                .map_or_else(Task::none, |entry| {
                    window::drag_resize(entry.window, direction)
                }),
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
                    "widget: 'widget-{id}' could not change its layer: {reason}"
                ));
                ctx.toast(ToastOptions::warning(format!(
                    "This widget shows as a normal window because {reason}."
                )));
                self.handle.manager().layer_failed(&id, &reason);
                let placement = self.placement(&id, ctx.app_scale);
                match self.windows.get_mut(&id) {
                    Some(entry) if entry.docked() => {
                        entry.layer = WidgetMode::Window;
                        let placement = placement.unwrap_or_else(|| Placement {
                            monitor: entry.monitor.clone(),
                            geometry: uplink_host::widgets::config::WidgetGeometry::sized(
                                f64::from(entry.size.width),
                                f64::from(entry.size.height),
                                None,
                            ),
                            app: ctx.app_scale,
                        });
                        let desktop = Arc::clone(self.handle.desktop());
                        relayer(
                            &id,
                            entry.window,
                            WidgetMode::Dock,
                            WidgetMode::Window,
                            &desktop,
                            &placement,
                        )
                    }
                    Some(entry) => {
                        entry.layer = WidgetMode::Window;
                        window::set_level(entry.window, window::Level::Normal)
                    }
                    None => Task::none(),
                }
            }
            Message::Area(id, area) => {
                let saved = manager.view(&id).ok().and_then(|view| {
                    let (x, y) = view.geometry.x.zip(view.geometry.y)?;
                    Some(Point::new(x as f32, y as f32))
                });
                let Some(entry) = self.windows.get_mut(&id) else {
                    return Task::none();
                };
                match entry.keep_within(saved, &area) {
                    Some(target) => window::move_to(entry.window, target),
                    None => Task::none(),
                }
            }
            // The shell serves these before they get here.
            Message::Menu(_) => Task::none(),
            Message::Refresh(id) => self.refresh(&id),
            Message::NoticeExpired(id, tag) => {
                if let Some(entry) = self.windows.get_mut(&id) {
                    entry.clear_refreshed(tag);
                }
                Task::none()
            }
            Message::SetMode(id, mode) => {
                if let Err(error) = manager.set_mode(&id, mode) {
                    HostLog::record(format_args!(
                        "widget: mode change for 'widget-{id}' failed: {error}"
                    ));
                }
                Task::none()
            }
            Message::SetClickThrough { id, enabled } => {
                if enabled {
                    self.click_through_confirmed = true;
                }
                match manager.set_click_through(&id, enabled) {
                    Ok(_) => HostLog::record(format_args!(
                        "widget: 'widget-{id}' click-through {}",
                        if enabled { "on" } else { "off" }
                    )),
                    Err(error) => HostLog::record(format_args!(
                        "widget: click-through for 'widget-{id}' failed: {error}"
                    )),
                }
                Task::none()
            }
            Message::SetSmoothAnimations { id, enabled } => {
                if let Err(error) = manager.set_smooth_animations(&id, enabled) {
                    HostLog::record(format_args!(
                        "widget: smooth animations for 'widget-{id}' failed: {error}"
                    ));
                }
                Task::none()
            }
            Message::ClearClickThrough => {
                let cleared = manager.clear_click_through();
                HostLog::record(format_args!(
                    "widget: {cleared} click-through widget(s) made interactive"
                ));
                Task::none()
            }
        }
    }

    /// "Refresh now": the shared feed re-sends and re-reads for every window, and the asking
    /// widget shows "Refreshed" for a moment.
    fn refresh(&mut self, id: &str) -> Task<Message> {
        let fed = self.hub.request_refresh();
        let Some(entry) = self.windows.get_mut(id) else {
            return Task::none();
        };
        let reads_memory = entry.reads_memory();
        if !fed && !reads_memory {
            return Task::none();
        }
        self.refresh_tag += 1;
        let tag = self.refresh_tag;
        entry.show_refreshed(tag);
        let id = id.to_owned();
        let expire = Task::perform(tokio::time::sleep(REFRESHED_FOR), move |()| {
            Message::NoticeExpired(id.clone(), tag)
        });
        if reads_memory {
            Task::batch([self.memory.request(), expire])
        } else {
            expire
        }
    }

    /// Serves a widget's request for a popup or the main window.
    pub fn on_menu(&self, request: MenuRequest, ctx: &AppCtx) -> Task<crate::shell::Message> {
        let tray = ctx.tray.created();
        match request {
            MenuRequest::Open { id, local } => {
                let Some(entry) = self.windows.get(&id) else {
                    return Task::none();
                };
                let overview = self.handle.manager().overview();
                let Some(view) = overview.widgets.iter().find(|w| w.id == id) else {
                    return Task::none();
                };
                let menu = WidgetMenu {
                    view,
                    modes: &overview.modes,
                    expanded: entry.expanded(),
                    can_fit_width: can_fit_width(),
                    confirmed: self.click_through_confirmed,
                    tray,
                    local,
                }
                .build();
                popup(id, menu, local)
            }
            MenuRequest::ConfirmClickThrough { id, local } => {
                let menu = confirm_click_through(&id, tray);
                popup(id, menu, local)
            }
            MenuRequest::OpenSettings => Task::batch([
                Task::done(crate::shell::Message::ShowMain),
                Task::done(crate::shell::Message::Navigate(Route::Widgets)),
            ]),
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
                // A docked window is placed by the dock; its saved floating position stays.
                if let Some(entry) = self.windows.get_mut(&id) {
                    let position = entry.app.moved_to(position);
                    if entry.moved(position) && !entry.docked() {
                        manager.record_position(&id, f64::from(position.x), f64::from(position.y));
                        return entry.keep_fit_width(self.handle.desktop());
                    }
                }
                Task::none()
            }
            WindowEvent::Resized(size) => {
                if let Some(entry) = self.windows.get_mut(&id) {
                    if entry.resized(size) && !entry.docked() {
                        manager.record_size(&id, f64::from(size.width), f64::from(size.height));
                        return entry.keep_fit_width(self.handle.desktop());
                    }
                }
                Task::none()
            }
            // A minimum set while running is in physical pixels, so it is set again.
            WindowEvent::Rescaled => self.windows.get(&id).map_or_else(Task::none, |entry| {
                window::set_min_size(entry.window, Some(entry.min_size))
            }),
            // The shell closes the window itself; only the bookkeeping happens here.
            WindowEvent::CloseRequested => {
                let Some(entry) = self.windows.remove(&id) else {
                    return Task::none();
                };
                HostLog::record(format_args!(
                    "widget: window 'widget-{id}' closed by the user"
                ));
                manager.on_user_closed(&id);
                if matches!(entry.layer, WidgetMode::OnDesktop | WidgetMode::Dock) {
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

    /// The feed and window events. There is no animation tick: any app message rebuilds and
    /// redraws every open window, so easing widgets pace their own window's redraws instead
    /// (see [`crate::motion::FramePace`]).
    pub fn subscription(&self, _ctx: &AppCtx) -> Subscription<Message> {
        if self.windows.is_empty() {
            return Subscription::none();
        }
        Subscription::batch([
            Subscription::run_with(FeedSource(Arc::clone(&self.hub)), feed_frames)
                .map(Message::Feed),
            event::listen_with(window_event).map(|(id, event)| Message::Window(id, event)),
            self.memory.subscription(),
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
        window::Event::Rescaled(_) => WindowEvent::Rescaled,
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
    stream::unfold(source.0.receiver(), |mut receiver| async move {
        let frame = receiver.recv().await?;
        Some((frame, receiver))
    })
}

fn popup(
    id: String,
    menu: crate::kit::context_menu::ContextMenu<crate::shell::Message>,
    local: iced::Point,
) -> Task<crate::shell::Message> {
    let request = PopupRequest::new(PopupKind::Widget(id), menu, Anchor::Pointer { local });
    Task::done(request.into_message())
}

/// Persists and applies the minimum the window's shown tiles need, when it changed. The
/// manager queues the live push, which the next sync applies.
fn follow_min_size(manager: &WidgetManager, entry: &WidgetWindow) {
    if let Some(wanted) = entry.wanted_min_size() {
        let _ = manager.set_min_size(&entry.widget, to_min_size(wanted));
    }
}

/// Whether a restored widget docks on the display its saved floating geometry sits on: it is
/// docked with no saved display, so the dock would otherwise fall back to the primary one.
fn restores_to_current_display(layer: WidgetMode, config: &WidgetConfig) -> bool {
    layer == WidgetMode::Dock && config.monitor.is_none()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uplink_host::widgets::config::WidgetMinSize;
    use uplink_host::widgets::NewWidget;

    use super::*;
    use crate::kit::memory_grid::LegendOptions;
    use crate::widgets::bodies::memory_grid::{MemoryGridBody, MemoryReading};
    use crate::widgets::bodies::Body;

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

    /// A desktop layer that can dock, so the runtime's dock handling runs on any platform.
    struct DockingLayer;

    impl uplink_host::widgets::DesktopLayer for DockingLayer {
        fn availability(&self) -> uplink_host::widgets::ModeAvailability {
            uplink_host::widgets::ModeAvailability::available()
        }

        fn attach(&self, _window: raw_window_handle::RawWindowHandle) -> Result<(), String> {
            Ok(())
        }

        fn detach(&self, _window: raw_window_handle::RawWindowHandle) -> Result<(), String> {
            Ok(())
        }

        fn dock_availability(&self) -> uplink_host::widgets::ModeAvailability {
            uplink_host::widgets::ModeAvailability::available()
        }
    }

    #[test]
    fn only_a_dock_without_a_saved_display_restores_to_its_current_display() {
        let view = |mode, monitor: Option<&str>| WidgetConfig {
            id: "a".into(),
            kind: "full".into(),
            mode,
            open: true,
            geometry: uplink_host::widgets::config::WidgetGeometry {
                x: Some(2400.0),
                y: Some(100.0),
                width: 940.0,
                height: 48.0,
            },
            min_size: None,
            settings: json!({}),
            click_through: false,
            monitor: monitor.map(str::to_owned),
            smooth_animations: true,
            name: None,
        };
        let unpinned = view(WidgetMode::Dock, None);
        assert!(restores_to_current_display(WidgetMode::Dock, &unpinned));
        assert!(!restores_to_current_display(
            WidgetMode::OnDesktop,
            &unpinned
        ));
        assert!(!restores_to_current_display(
            WidgetMode::Dock,
            &view(WidgetMode::Dock, Some("HDMI-1"))
        ));
    }

    #[test]
    fn a_docked_window_keeps_its_saved_floating_geometry() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "docked");
        let dir = std::env::temp_dir().join(format!(
            "uplink-app-widget-runtime-docked-layer-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        ctx.widgets = WidgetsHandle::with_desktop(
            Some(dir),
            Arc::clone(&ctx.feed_hub),
            Arc::new(DockingLayer),
        );
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        let view = ctx
            .widgets
            .manager()
            .add(NewWidget {
                mode: WidgetMode::Dock,
                ..full_widget()
            })
            .unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        let entry = &widgets.windows[&view.id];
        assert!(entry.docked());
        let window = entry.window;

        let _ = widgets.update(
            Message::Window(window, WindowEvent::Moved(iced::Point::new(0.0, 0.0))),
            &mut ctx,
        );
        let _ = widgets.update(
            Message::Window(window, WindowEvent::Resized(Size::new(2560.0, 48.0))),
            &mut ctx,
        );
        let saved = ctx.widgets.manager().view(&view.id).unwrap().geometry;
        assert_eq!(saved.width, 940.0, "the docked width is not saved");
        assert_eq!(saved.x, None, "the docked position is not saved");

        ctx.widgets
            .manager()
            .set_mode(&view.id, WidgetMode::Window)
            .unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(!widgets.windows[&view.id].docked());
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

    #[test]
    fn click_through_reaches_the_window_survives_a_reopen_and_the_tray_clears_it() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "click-through");
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        let view = ctx.widgets.manager().add(full_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(!widgets.windows[&view.id].click_through());
        assert!(!widgets.click_through_confirmed);

        let on = Message::SetClickThrough {
            id: view.id.clone(),
            enabled: true,
        };
        let _ = widgets.update(on, &mut ctx);
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(widgets.click_through_confirmed);
        assert!(widgets.windows[&view.id].click_through());

        let _ = widgets.update(Message::Close(view.id.clone()), &mut ctx);
        ctx.widgets.manager().set_open(&view.id, true).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(
            widgets.windows[&view.id].click_through(),
            "a reopened window starts click-through"
        );

        let _ = widgets.update(Message::ClearClickThrough, &mut ctx);
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(!widgets.windows[&view.id].click_through());
        assert!(!ctx.widgets.manager().any_click_through());
    }

    fn map_widget() -> NewWidget {
        NewWidget {
            kind: "network-map".into(),
            mode: WidgetMode::AlwaysOnTop,
            width: 360.0,
            height: 180.0,
            min_size: Some(WidgetMinSize {
                width: 200.0,
                height: 110.0,
            }),
            settings: serde_json::Value::Null,
        }
    }

    fn plotted(widgets: &Runtime, id: &str) -> bool {
        match widgets.windows[id].body() {
            crate::widgets::bodies::Body::NetworkMap(body) => body.plotted(),
            other => panic!("not a map body: {other:?}"),
        }
    }

    #[test]
    fn the_map_count_follows_map_windows_and_is_zero_once_the_last_closes() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "map-count");
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        let strip = ctx.widgets.manager().add(full_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert_eq!(ctx.network_map_widgets, 0, "a strip reads no network feed");

        let first = ctx.widgets.manager().add(map_widget()).unwrap();
        let second = ctx.widgets.manager().add(map_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert_eq!(ctx.network_map_widgets, 2);

        ctx.widgets.manager().set_keep_open(false);
        ctx.main_visible = true;
        let _ = widgets.sync(&mut ctx, &mut shell);
        ctx.main_visible = false;
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert_eq!(ctx.network_map_widgets, 0, "hidden maps show nothing");
        ctx.main_visible = true;
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert_eq!(ctx.network_map_widgets, 2);

        let _ = widgets.update(Message::Close(first.id.clone()), &mut ctx);
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert_eq!(ctx.network_map_widgets, 1);
        let window = widgets.windows[&second.id].window;
        let _ = widgets.update(Message::Window(window, WindowEvent::Closed), &mut ctx);
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert_eq!(ctx.network_map_widgets, 0);
        assert!(widgets.windows.contains_key(&strip.id));
    }

    #[test]
    fn map_windows_draw_what_the_network_screen_writes_whether_or_not_it_shows() {
        use uplink_host::ipc::RouteMode;

        use crate::features::network::live_view_fixture as live_view;
        use crate::features::network::map::located_flow;

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "map-feed");
        ctx.route = Route::Overview;
        // The page wrote a frame before the widget opened; the new window shows it at once.
        ctx.network_live.on_event(
            RouteMode::Agent,
            live_view(vec![located_flow("1.1.1.1", 59.0, 18.0)], 1),
            10,
        );
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        let map = ctx.widgets.manager().add(map_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(plotted(&widgets, &map.id));

        ctx.network_live
            .on_event(RouteMode::Agent, live_view(vec![], 2), 11);
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(
            !plotted(&widgets, &map.id),
            "off the page, the next frame lands"
        );

        ctx.route = Route::Network;
        ctx.main_visible = true;
        ctx.network_live.on_event(
            RouteMode::Agent,
            live_view(vec![located_flow("8.8.8.8", 37.0, -122.0)], 3),
            12,
        );
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(plotted(&widgets, &map.id), "with the page open as well");

        ctx.network_live.on_degraded("collector stopped".into());
        let _ = widgets.sync(&mut ctx, &mut shell);
        let entry = &widgets.windows[&map.id];
        assert!(entry
            .body()
            .problem(&entry.feed)
            .is_some_and(|problem| problem.contains("collector stopped")));
        assert!(plotted(&widgets, &map.id), "the last view stays");
    }

    #[test]
    fn a_lone_map_plots_without_running_the_resource_feed() {
        use uplink_host::ipc::RouteMode;

        use crate::features::network::live_view_fixture as live_view;
        use crate::features::network::map::located_flow;

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "map-lone");
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        let map = ctx.widgets.manager().add(map_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        ctx.network_live.on_event(
            RouteMode::Agent,
            live_view(vec![located_flow("1.1.1.1", 59.0, 18.0)], 1),
            10,
        );
        let _ = widgets.sync(&mut ctx, &mut shell);

        assert!(!ctx.feed_hub.request_refresh(), "the feed is not running");
        assert!(plotted(&widgets, &map.id));
    }

    fn memory_widget() -> NewWidget {
        NewWidget {
            kind: "memory-grid".into(),
            mode: WidgetMode::AlwaysOnTop,
            width: 440.0,
            height: 220.0,
            min_size: None,
            settings: json!({ "showPercent": true, "showValue": true }),
        }
    }

    fn memory_body<'a>(widgets: &'a Runtime, id: &str) -> &'a MemoryGridBody {
        match widgets.windows[id].body() {
            Body::MemoryGrid(body) => body,
            other => panic!("not a memory body: {other:?}"),
        }
    }

    #[test]
    fn memory_is_asked_for_only_while_a_memory_widget_shows_and_once_for_all_of_them() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "memory-demand");
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        ctx.widgets.manager().add(full_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        let _ = widgets.update(Message::MemoryPoll, &mut ctx);
        assert!(!widgets.memory.polling());
        assert_eq!(widgets.memory.requests(), 0, "no memory widget, no request");

        let first = ctx.widgets.manager().add(memory_widget()).unwrap();
        let second = ctx.widgets.manager().add(memory_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(widgets.memory.polling());
        assert_eq!(widgets.memory.requests(), 1, "one request for both");
        let _ = widgets.update(Message::MemoryPoll, &mut ctx);
        let _ = widgets.update(Message::Refresh(first.id.clone()), &mut ctx);
        assert_eq!(widgets.memory.requests(), 1, "never two at once");

        let _ = widgets.update(Message::MemoryLoaded(Err("gone".into())), &mut ctx);
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert_eq!(widgets.memory.requests(), 1, "a sync alone asks nothing");
        let _ = widgets.update(Message::Refresh(second.id.clone()), &mut ctx);
        assert_eq!(widgets.memory.requests(), 2);
        let _ = widgets.update(Message::MemoryLoaded(Err("gone".into())), &mut ctx);

        ctx.widgets.manager().set_keep_open(false);
        ctx.main_visible = true;
        let _ = widgets.sync(&mut ctx, &mut shell);
        ctx.main_visible = false;
        let _ = widgets.sync(&mut ctx, &mut shell);
        let _ = widgets.update(Message::MemoryPoll, &mut ctx);
        assert!(!widgets.memory.polling(), "hidden widgets poll nothing");
        assert_eq!(widgets.memory.requests(), 2);

        ctx.main_visible = true;
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert_eq!(widgets.memory.requests(), 3, "shown again, read at once");

        for id in [first.id, second.id] {
            let _ = widgets.update(Message::Close(id), &mut ctx);
        }
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert!(!widgets.memory.polling());
    }

    #[test]
    fn memory_readings_problems_and_settings_reach_an_open_widget() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "memory-apply");
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        let view = ctx.widgets.manager().add(memory_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);

        let _ = widgets.update(Message::MemoryLoaded(Err("old service".into())), &mut ctx);
        let entry = &widgets.windows[&view.id];
        assert_eq!(entry.body().problem(&entry.feed), Some("old service"));
        assert!(!memory_body(&widgets, &view.id).loaded());

        let reading = MemoryReading::sample();
        let _ = widgets.update(Message::MemoryLoaded(Ok(reading)), &mut ctx);
        let entry = &widgets.windows[&view.id];
        assert_eq!(entry.body().problem(&entry.feed), None);
        assert!(memory_body(&widgets, &view.id).loaded());

        let _ = widgets.update(Message::MemoryLoaded(Err("lost".into())), &mut ctx);
        let entry = &widgets.windows[&view.id];
        assert_eq!(entry.body().problem(&entry.feed), Some("lost"));
        assert!(
            memory_body(&widgets, &view.id).loaded(),
            "the last grid stays"
        );

        ctx.widgets
            .manager()
            .set_settings(&view.id, json!({ "showPercent": false }))
            .unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);
        assert_eq!(
            memory_body(&widgets, &view.id).options(),
            LegendOptions {
                percent: false,
                value: true
            }
        );
    }

    #[test]
    fn refresh_shows_a_note_that_only_its_own_timer_clears() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut ctx = scratch_ctx(&runtime, "refresh");
        let mut widgets = Runtime::new(&ctx);
        let mut shell = HashMap::new();
        let view = ctx.widgets.manager().add(full_widget()).unwrap();
        let _ = widgets.sync(&mut ctx, &mut shell);

        let _ = widgets.update(Message::Refresh(view.id.clone()), &mut ctx);
        let _ = widgets.update(Message::Refresh(view.id.clone()), &mut ctx);
        assert_eq!(widgets.refresh_tag, 2);
        let _ = widgets.update(Message::NoticeExpired(view.id.clone(), 1), &mut ctx);
        let entry = widgets.windows.get_mut(&view.id).unwrap();
        assert!(
            entry.clear_refreshed(2),
            "the older timer left the newer note"
        );
    }
}
