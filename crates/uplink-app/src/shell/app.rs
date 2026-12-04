//! The iced daemon: one main window plus widget windows over a shared [`AppCtx`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::{column, container, row, space, stack};
use iced::{event, keyboard, theme, window, Element, Length, Size, Subscription, Task, Theme};
use uplink_host::events::HostEvent;
use uplink_host::hostlog::HostLog;
use uplink_host::ipc::HostHandle;
use uplink_host::update_exit::UpdateExit;

use super::bridge::{HostBridge, ReceiverSlot};
use super::chrome;
use super::ctx::{AppCtx, ViewCtx};
use super::degraded::{self, GuidanceBlocks, GuidanceMessage, Platform};
use super::features::Features;
use super::popup::{PopupEnv, PopupHost, PopupMessage};
use super::sidebar::{self, SidebarState};
use super::startup::{self, CloseDecision};
use super::theming::ThemeSource;
use crate::config::{ConfigChanged, ConfigHandle};
use crate::effects::{EffectsHost, EffectsInputs, EffectsMessage};
use crate::features::{FeatureMessage, Route};
use crate::kit::badge::Tone;
use crate::kit::toast::{ToastMessage, ToastOptions};
use crate::motion::frames;
use crate::platform::{display_server, icon, notifications, renderer, single_instance, tray};
use crate::theme::fonts;
use crate::theme::glass::{GlassEvent, GlassPlatform, GlassState, SurfaceAlphaProbe};
use crate::widgets;

const MAIN_SIZE: Size = Size::new(1280.0, 800.0);
const MAIN_MIN_SIZE: Size = Size::new(960.0, 640.0);
const APP_TITLE: &str = "Arcane Uplink";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowKind {
    Main,
    Widget(String),
    /// The context menu window owned by [`PopupHost`].
    Popup,
}

#[derive(Debug, Clone)]
pub enum Message {
    Host(Vec<HostEvent>),
    /// Show `Route` in the main window. Does not reveal a hidden window; chain
    /// [`Message::ShowMain`] for that.
    Navigate(Route),
    ShowMain,
    HideMain,
    Feature(FeatureMessage),
    Sidebar(sidebar::Message),
    Toast(ToastMessage),
    ToastTick(Instant),
    Frame(Instant),
    ThemeReload(crate::theme::ThemeReload),
    WindowOpened(window::Id),
    WindowClosed(window::Id),
    CloseRequested(window::Id),
    WidgetWindow(widgets::Message),
    Tray(tray::Message),
    Notifications(notifications::Message),
    EventsFeed(super::events_feed::Message),
    SingleInstance(single_instance::Message),
    UiTask(crate::platform::ui_thread::UiTask),
    Chrome(chrome::ChromeMessage),
    Effects(EffectsMessage),
    Glass(GlassEvent),
    Popup(PopupMessage),
    /// Move keyboard focus to the next field, or the previous one when `true`.
    FocusMove(bool),
    /// Show or hide the "How to fix this" dialog of the limited-mode banner.
    Guidance(bool),
    /// A command block action inside the "How to fix this" dialog.
    GuidanceBlock(GuidanceMessage),
}

/// Maps an unhandled Tab / Shift+Tab press to a focus move. A widget that already used the key
/// (an open combobox menu) reports it as captured and is left alone.
fn focus_move(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
    status: event::Status,
) -> Option<Message> {
    let tab = matches!(key, keyboard::Key::Named(keyboard::key::Named::Tab));
    (tab && status == event::Status::Ignored).then(|| Message::FocusMove(modifiers.shift()))
}

fn focus_move_for_event(
    event: iced::Event,
    status: event::Status,
    _window: window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
            focus_move(&key, modifiers, status)
        }
        iced::Event::Window(window::Event::Focused) => {
            crate::motion::set_app_focused(true);
            None
        }
        iced::Event::Window(window::Event::Unfocused) => {
            crate::motion::set_app_focused(false);
            None
        }
        _ => None,
    }
}

/// Everything created before iced starts.
struct Boot {
    ctx: AppCtx,
    themes: ThemeSource,
    host_events: ReceiverSlot<Vec<HostEvent>>,
}

pub struct App {
    ctx: AppCtx,
    features: Features,
    sidebar: SidebarState,
    windows: HashMap<window::Id, WindowKind>,
    main: window::Id,
    themes: ThemeSource,
    host_events: ReceiverSlot<Vec<HostEvent>>,
    applied_theme: String,
    effects: EffectsHost,
    widgets: widgets::Runtime,
    glass: GlassState,
    popup: PopupHost,
    guidance_open: bool,
    guidance: GuidanceBlocks,
}

/// Longest the exit waits for runtime worker threads to wind down.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Starts the host, builds the shell and runs the iced daemon until exit.
pub fn run() -> iced::Result {
    crate::format::time::LocalOffset::init();
    HostLog::install("iced shell");
    init_tracing();
    crate::platform::frame_probe::start();

    let config = ConfigHandle::load();
    display_server::apply_before_boot(&config.get());
    renderer::apply_before_boot(&config.get());

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("uplink-app")
        .build()
        .map_err(iced::Error::ExecutorCreationFailed)?;
    let guard = runtime.enter();

    let HostBridge { events, slot } = HostBridge::new();
    let host = Arc::new(HostHandle::start(events));
    let themes = ThemeSource::start();
    let ctx = AppCtx::new(host, runtime.handle().clone(), config.clone(), &themes);
    let boot = RefCell::new(Some(Boot {
        ctx,
        themes,
        host_events: slot,
    }));

    let mut daemon = iced::daemon(
        move || {
            let boot = boot.borrow_mut().take().expect("the shell boots once");
            App::new(boot)
        },
        App::update,
        App::view,
    )
    .title(App::title)
    .subscription(App::subscription)
    .theme(App::theme)
    .style(App::style)
    .antialiasing(true)
    .default_font(fonts::font_for("Inter"));
    for font in fonts::bundled() {
        daemon = daemon.font(font);
    }
    let result = daemon.run();
    // Every normal exit returns here (a panic is covered by the host panic hook); a docked
    // widget must not keep its strip of the screen.
    uplink_host::widgets::desktop::release_dock_reservations();

    config.flush();
    // Leaving the runtime to its destructor waits on blocking tasks without a
    // limit; bound it so a stuck worker cannot delay or abort the exit.
    drop(guard);
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    result
}

fn init_tracing() {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let mut filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    if let Ok(directive) = SurfaceAlphaProbe::DIRECTIVE.parse() {
        filter = filter.add_directive(directive);
    }
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(SurfaceAlphaProbe::default())
        .try_init();
}

fn main_window_settings(ctx: &AppCtx, glass: &GlassState) -> window::Settings {
    let mut settings = window::Settings {
        size: MAIN_SIZE,
        min_size: Some(MAIN_MIN_SIZE),
        // Revealed by the startup plan once the host has decided.
        visible: false,
        exit_on_close_request: false,
        icon: icon::window_icon(),
        ..window::Settings::default()
    };
    #[cfg(target_os = "linux")]
    {
        settings.platform_specific.application_id =
            crate::platform::LINUX_APPLICATION_ID.to_string();
    }
    chrome::configure_main_window(&mut settings, &ctx.ui);
    glass.configure_window(&mut settings);
    settings
}

impl App {
    fn new(boot: Boot) -> (Self, Task<Message>) {
        let Boot {
            mut ctx,
            themes,
            host_events,
        } = boot;
        let glass = GlassState::launch(
            GlassPlatform::current(),
            renderer::RendererInfo::current(),
            ctx.theme.spec(),
        );
        let (main, open) = window::open(main_window_settings(&ctx, &glass));
        let features = Features::new(&ctx);
        let sidebar = SidebarState::new(&ctx);
        let mut windows = HashMap::new();
        windows.insert(main, WindowKind::Main);

        let hooks = Task::batch([
            tray::init(&mut ctx),
            notifications::init(&mut ctx),
            super::events_feed::init(&mut ctx),
            single_instance::init(&mut ctx),
        ]);
        let applied_theme = ctx.ui.theme_id.clone();
        let effects = EffectsHost::for_main_window(&EffectsInputs::from_ctx(&ctx));
        let mut widgets = widgets::Runtime::new(&ctx);
        let restored = widgets
            .sync(&mut ctx, &mut windows)
            .map(Message::WidgetWindow);
        let app = Self {
            ctx,
            features,
            sidebar,
            windows,
            main,
            themes,
            host_events,
            applied_theme,
            effects,
            widgets,
            glass,
            popup: PopupHost::new(),
            guidance_open: false,
            guidance: GuidanceBlocks::for_platform(Platform::current()),
        };
        (
            app,
            Task::batch([open.map(Message::WindowOpened), hooks, restored]),
        )
    }

    fn title(&self, id: window::Id) -> String {
        match self.windows.get(&id) {
            Some(WindowKind::Widget(_)) => format!("{APP_TITLE} widget"),
            Some(WindowKind::Popup) => format!("{APP_TITLE} menu"),
            _ => APP_TITLE.to_owned(),
        }
    }

    /// The main window carries the glass surface palette, so its backdrop can be translucent
    /// over a confirmed material; widget windows never get an OS material.
    fn theme(&self, id: window::Id) -> Theme {
        match self.windows.get(&id) {
            Some(WindowKind::Main) => self
                .glass
                .palette(self.ctx.palette(), self.ctx.ui.control_fill.alpha())
                .to_theme(),
            _ => self.ctx.theme.iced_theme(self.ctx.clock.now()),
        }
    }

    fn style(&self, theme: &Theme) -> theme::Style {
        let p = theme.palette();
        theme::Style {
            background_color: p.background,
            text_color: p.text,
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let ctx = &self.ctx;
        let animating =
            ctx.theme.is_animating(ctx.clock.now()) || self.sidebar.is_animating(&ctx.clock);
        Subscription::batch([
            frames(animating).map(Message::Frame),
            crate::platform::frame_probe::subscription(),
            ctx.toasts.subscription(&ctx.clock).map(Message::ToastTick),
            self.host_events.subscription().map(Message::Host),
            self.themes.subscription().map(Message::ThemeReload),
            window::close_requests().map(Message::CloseRequested),
            window::close_events().map(Message::WindowClosed),
            self.features.subscription(ctx),
            tray::subscription(ctx).map(Message::Tray),
            notifications::subscription(ctx).map(Message::Notifications),
            super::events_feed::subscription(ctx).map(Message::EventsFeed),
            single_instance::subscription(ctx).map(Message::SingleInstance),
            crate::platform::ui_thread::subscription().map(Message::UiTask),
            self.effects.subscription().map(Message::Effects),
            self.widgets.subscription(ctx).map(Message::WidgetWindow),
            self.popup.subscription(),
            iced::event::listen_with(focus_move_for_event),
            if self.guidance_open {
                iced::event::listen_with(guidance_escape)
            } else {
                Subscription::none()
            },
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        // Animations started by this message must begin now, not at the last frame.
        self.ctx.clock.tick(Instant::now());
        // Animation ticks change no tray or window-material input.
        let animation_only = is_animation_tick(&message);
        let mut task = self.handle(message);
        crate::motion::set_main_shown(self.ctx.main_visible);
        crate::motion::set_effects_off(
            self.ctx.ui.effects_tier == crate::config::EffectsTier::Off,
        );
        crate::motion::set_smooth_chart_scroll(self.ctx.ui.smooth_chart_scroll);
        self.ctx.toasts.tick(&self.ctx.clock);
        task = Task::batch([task, self.drain_requests()]);
        let widget_windows = self
            .widgets
            .sync(&mut self.ctx, &mut self.windows)
            .map(Message::WidgetWindow);
        task = Task::batch([task, widget_windows]);
        self.effects.sync(&EffectsInputs::from_ctx(&self.ctx));
        if animation_only {
            return task;
        }
        tray::refresh(&mut self.ctx);
        let glass = self
            .glass
            .sync(self.main, self.ctx.theme.spec())
            .map(Message::Glass);
        Task::batch([task, glass])
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Host(events) => self.on_host_events(events),
            Message::Navigate(route) => {
                self.navigate(route);
                Task::none()
            }
            Message::ShowMain => self.show_main(),
            Message::HideMain => self.hide_main(),
            Message::Feature(message) => self.features.update(message, &mut self.ctx),
            Message::Sidebar(message) => {
                self.sidebar.update(message, &mut self.ctx);
                Task::none()
            }
            Message::Toast(message) => {
                self.ctx.toasts.update(message, &self.ctx.clock);
                Task::none()
            }
            Message::ToastTick(_) | Message::Frame(_) => Task::none(),
            Message::ThemeReload(_) => {
                self.reload_themes();
                Task::none()
            }
            Message::WindowOpened(id) => self.on_window_opened(id),
            Message::WindowClosed(id) => self.on_window_closed(id),
            Message::CloseRequested(id) => self.on_close_requested(id),
            Message::WidgetWindow(widgets::Message::Menu(request)) => {
                self.widgets.on_menu(request, &self.ctx)
            }
            Message::WidgetWindow(message) => self
                .widgets
                .update(message, &mut self.ctx)
                .map(Message::WidgetWindow),
            Message::Tray(message) => tray::update(message, &mut self.ctx),
            Message::Notifications(message) => notifications::update(message, &mut self.ctx),
            Message::EventsFeed(message) => super::events_feed::update(message, &mut self.ctx),
            Message::SingleInstance(message) => single_instance::update(message, &mut self.ctx),
            Message::UiTask(task) => {
                task.run();
                Task::none()
            }
            Message::Chrome(message) => chrome::update(message, self.main),
            Message::Effects(message) => self
                .effects
                .update(message, self.main)
                .map(Message::Effects),
            Message::Glass(event) => self.glass.update(self.main, event).map(Message::Glass),
            Message::Popup(message) => self.popup.update(
                message,
                PopupEnv {
                    main: self.main,
                    windows: &mut self.windows,
                },
            ),
            Message::Guidance(open) => {
                self.guidance_open = open;
                Task::none()
            }
            Message::GuidanceBlock(message) => self
                .guidance
                .update(message, &mut self.ctx)
                .map(Message::GuidanceBlock),
            Message::FocusMove(backwards) => {
                let moved = if backwards {
                    iced::widget::operation::focus_previous()
                } else {
                    iced::widget::operation::focus_next()
                };
                moved.chain(crate::kit::focus_reveal::reveal_focused())
            }
        }
    }

    fn navigate(&mut self, route: Route) {
        self.ctx.route = route;
        self.sidebar.set_route(route, &self.ctx.clock);
    }

    /// Applies what features queued on the context during the update.
    fn drain_requests(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();
        if let Some(changed) = self.ctx.take_config_change() {
            tasks.push(self.apply_config(changed));
        }
        if let Some(route) = self.ctx.take_route_request() {
            self.navigate(route);
        }
        Task::batch(tasks)
    }

    fn apply_config(&mut self, changed: ConfigChanged) -> Task<Message> {
        let ui = changed.0;
        let now = self.ctx.clock.now();
        self.ctx.refresh_motion();
        if ui.theme_id != self.applied_theme {
            self.ctx.theme.select(&ui.theme_id, now);
            self.applied_theme.clone_from(&ui.theme_id);
        }
        self.sidebar
            .set_collapsed(ui.sidebar_collapsed, &self.ctx.clock);
        chrome::on_config_changed(&mut self.ctx, self.main, &ui)
    }

    fn reload_themes(&mut self) {
        let registry = self.themes.registry();
        let errors = registry.errors().len();
        self.ctx
            .theme
            .replace_registry(registry, self.ctx.clock.now());
        if errors > 0 {
            self.ctx.toast(
                ToastOptions::new(format!("{errors} custom theme file(s) could not be loaded"))
                    .tone(Tone::Warning),
            );
        }
    }

    fn on_host_events(&mut self, events: Vec<HostEvent>) -> Task<Message> {
        let mut tasks = Vec::new();
        for event in events {
            let exiting = matches!(event, HostEvent::ExitForUpdate);
            tasks.push(self.on_host_event(event));
            if exiting {
                break;
            }
        }
        Task::batch(tasks)
    }

    fn on_host_event(&mut self, event: HostEvent) -> Task<Message> {
        match event {
            HostEvent::Connection(status) => {
                if !status.is_connected() {
                    self.ctx.agent = None;
                }
                self.ctx.connection = status;
            }
            HostEvent::Agent(status) => self.ctx.agent = Some(status),
            HostEvent::PillarMode { agent } => self.ctx.pillars_via_agent = agent,
            HostEvent::Pillar { subscription, data } => {
                if !self.ctx.feed_hub.ingest(subscription, &data) {
                    if let Some(owner) = self.ctx.host.subscription_owner(subscription) {
                        self.ctx
                            .pillars
                            .publish(&owner, super::pillar::PillarEvent { subscription, data });
                    }
                }
            }
            HostEvent::PillarLagged { subscription } => {
                if let Some(owner) = self.ctx.host.subscription_owner(subscription) {
                    self.ctx
                        .pillars
                        .publish(&owner, super::pillar::PillarEvent::resync());
                }
            }
            HostEvent::ExitForUpdate => return self.exit_for_update(),
        }
        Task::none()
    }

    fn exit_for_update(&mut self) -> Task<Message> {
        if let Some(store) = &self.ctx.tray_settings {
            store.set_hidden_at_update_exit(UpdateExit::hidden_flag_from_visibility(Some(
                self.ctx.main_visible,
            )));
        }
        self.shutdown()
    }

    fn shutdown(&mut self) -> Task<Message> {
        self.ctx.config.flush();
        self.widgets.flush();
        crate::platform::frame_probe::flush();
        HostLog::record(format_args!("host: shutting down"));
        iced::exit()
    }

    fn show_main(&mut self) -> Task<Message> {
        self.ctx.main_visible = true;
        Task::batch([
            window::set_mode(self.main, window::Mode::Windowed),
            window::minimize(self.main, false),
            window::gain_focus(self.main),
        ])
    }

    fn hide_main(&mut self) -> Task<Message> {
        self.ctx.main_visible = false;
        window::set_mode(self.main, window::Mode::Hidden)
    }

    fn on_window_opened(&mut self, id: window::Id) -> Task<Message> {
        if id != self.main {
            return Task::none();
        }
        // The plan depends on whether a tray exists, so it has to be attempted first.
        tray::ensure_created(&mut self.ctx);
        let glass = self
            .glass
            .on_main_opened(id, SurfaceAlphaProbe::observed())
            .map(Message::Glass);
        if startup::plan(&self.ctx).show_main {
            return Task::batch([glass, self.show_main()]);
        }
        glass
    }

    fn on_window_closed(&mut self, id: window::Id) -> Task<Message> {
        let kind = self.windows.remove(&id);
        let popup = self.popup.on_window_closed(id);
        if kind == Some(WindowKind::Main) {
            return self.shutdown();
        }
        popup
    }

    fn on_close_requested(&mut self, id: window::Id) -> Task<Message> {
        match self.windows.get(&id) {
            Some(WindowKind::Main) => match startup::on_close_requested(&mut self.ctx) {
                CloseDecision::Exit => self.shutdown(),
                CloseDecision::HideToTray => self.hide_main(),
            },
            _ => window::close(id),
        }
    }

    fn view(&self, id: window::Id) -> Element<'_, Message> {
        let content = match self.windows.get(&id) {
            Some(WindowKind::Main) => self.view_main(),
            Some(WindowKind::Widget(widget)) => self
                .widgets
                .view(widget, &ViewCtx::new(&self.ctx))
                .map(Message::WidgetWindow),
            Some(WindowKind::Popup) => self.popup.view(id, self.ctx.palette()),
            None => space().into(),
        };
        // A menu that could not get its own window is drawn over its owner.
        match self.popup.overlay(id, self.ctx.palette()) {
            Some(menu) => stack![content, menu].into(),
            None => content,
        }
    }

    fn view_main(&self) -> Element<'_, Message> {
        let mut ctx = ViewCtx::new(&self.ctx);
        ctx.palette = self
            .glass
            .palette(ctx.palette, self.ctx.ui.control_fill.alpha());
        let p = ctx.palette;

        let mut page = column![]
            .spacing(12)
            .width(Length::Fill)
            .height(Length::Fill);
        if let Some(banner) = degraded::banner(&ctx.degraded, p) {
            page = page.push(banner);
        }
        page = page.push(
            container(self.features.view(self.ctx.route, &ctx))
                .width(Length::Fill)
                .height(Length::Fill),
        );

        let body = row![
            self.sidebar.view(&ctx, self.features.footer(&ctx)),
            container(page)
                .padding(16)
                .width(Length::Fill)
                .height(Length::Fill),
        ];
        let layered = stack![body].push_under(self.effects.view(p).map(Message::Effects));
        let layered: Element<'_, Message> = if self.guidance_open && ctx.degraded.degraded {
            degraded::guidance_modal(
                layered.into(),
                &self.guidance,
                ctx.degraded.guidance_kind(),
                Message::GuidanceBlock,
                Message::Guidance(false),
                p,
            )
        } else {
            layered.into()
        };
        let framed = chrome::wrap_main_view(layered, &ctx);
        // Outermost layer so toasts stay readable over modal backdrops.
        let toasts = self
            .ctx
            .toasts
            .view(p, &self.ctx.clock, chrome::title_bar_inset(ctx.config))
            .map(Message::Toast);
        stack![framed, toasts].into()
    }
}

fn guidance_escape(
    event: iced::Event,
    _status: event::Status,
    _window: window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. })
            if crate::kit::modal::is_escape(&key) =>
        {
            Some(Message::Guidance(false))
        }
        _ => None,
    }
}

/// Frame and toast ticks only advance animations, so the tray and glass sync can skip them.
fn is_animation_tick(message: &Message) -> bool {
    matches!(message, Message::Frame(_) | Message::ToastTick(_))
}

#[cfg(test)]
mod tests {
    use super::super::features::FeatureId;
    use super::super::routing::ROUTES;
    use super::*;

    fn app(runtime: &tokio::runtime::Runtime) -> App {
        let _guard = runtime.enter();
        let ctx = AppCtx::detached(runtime.handle().clone());
        let bridge = HostBridge::new();
        let (app, _task) = App::new(Boot {
            ctx,
            themes: ThemeSource::detached(),
            host_events: bridge.slot,
        });
        app
    }

    #[test]
    fn only_animation_ticks_skip_the_tray_and_glass_sync() {
        assert!(is_animation_tick(&Message::Frame(Instant::now())));
        assert!(is_animation_tick(&Message::ToastTick(Instant::now())));
        assert!(!is_animation_tick(&Message::ShowMain));
    }

    #[test]
    fn tab_moves_focus_forward_and_shift_tab_backward_unless_captured() {
        use keyboard::key::Named;
        use keyboard::{Key, Modifiers};
        let tab = Key::Named(Named::Tab);
        let ignored = event::Status::Ignored;
        assert!(matches!(
            focus_move(&tab, Modifiers::empty(), ignored),
            Some(Message::FocusMove(false))
        ));
        assert!(matches!(
            focus_move(&tab, Modifiers::SHIFT, ignored),
            Some(Message::FocusMove(true))
        ));
        assert!(focus_move(&tab, Modifiers::empty(), event::Status::Captured).is_none());
        assert!(focus_move(&Key::Named(Named::Enter), Modifiers::empty(), ignored).is_none());
    }

    #[test]
    fn navigate_selects_the_matching_feature_for_every_route() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        let mut seen = Vec::new();
        for route in ROUTES {
            let _ = app.update(Message::Navigate(route));
            assert_eq!(app.ctx.route, route);
            let feature = FeatureId::for_route(app.ctx.route);
            assert!(!seen.contains(&feature), "{feature:?} owns two routes");
            seen.push(feature);
        }
        assert_eq!(seen.len(), ROUTES.len());
    }

    #[test]
    fn the_main_window_is_registered_and_hidden_state_starts_false() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let app = app(&runtime);
        assert_eq!(app.windows.get(&app.main), Some(&WindowKind::Main));
        assert!(!app.ctx.main_visible);
    }

    #[test]
    fn a_popup_registers_its_window_and_forgets_it_once_closed() {
        use super::super::popup::{Anchor, PopupKind, PopupRequest};
        use crate::kit::context_menu::{ContextMenu, MenuItem};
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        let menu = ContextMenu::new().item(MenuItem::new("Show", Message::ShowMain));
        let request = PopupRequest::new(
            PopupKind::Tray,
            menu,
            Anchor::Pointer {
                local: iced::Point::ORIGIN,
            },
        );
        let _ = app.update(request.into_message());
        assert!(app.popup.is_open());
        let popups: Vec<window::Id> = app
            .windows
            .iter()
            .filter(|(_, kind)| **kind == WindowKind::Popup)
            .map(|(id, _)| *id)
            .collect();
        if let Some(window) = app.popup.window() {
            assert_eq!(popups, vec![window]);
            let _ = app.update(Message::WindowClosed(window));
            assert!(!app.popup.is_open());
            assert!(!app.windows.contains_key(&window));
        }
    }

    #[test]
    fn connection_events_drive_degraded_mode() {
        use uplink_proto::client::ConnectionStatus;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        let _ = app.update(Message::Host(vec![HostEvent::Connection(
            ConnectionStatus::Connected {
                protocol_version: 1,
                agent_version: "x".into(),
            },
        )]));
        assert!(!app.ctx.degraded().degraded);
        let _ = app.update(Message::Host(vec![HostEvent::Connection(
            ConnectionStatus::Disconnected {
                last_error: None,
                access_denied: false,
                retry_in_ms: 10,
            },
        )]));
        assert!(app.ctx.degraded().degraded);
    }

    #[test]
    fn a_batch_applies_every_event_in_order() {
        use uplink_proto::client::ConnectionStatus;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        let connected = HostEvent::Connection(ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "x".into(),
        });
        let disconnected = HostEvent::Connection(ConnectionStatus::Disconnected {
            last_error: None,
            access_denied: false,
            retry_in_ms: 10,
        });
        let _ = app.update(Message::Host(vec![
            disconnected.clone(),
            connected.clone(),
            HostEvent::PillarMode { agent: true },
        ]));
        assert!(!app.ctx.degraded().degraded);
        assert!(app.ctx.pillars_via_agent);
        let _ = app.update(Message::Host(vec![connected, disconnected]));
        assert!(app.ctx.degraded().degraded);
    }
}
