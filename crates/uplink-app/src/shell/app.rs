//! The iced daemon: one main window plus widget windows over a shared [`AppCtx`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::futures::stream::{self, Stream};
use iced::widget::{column, container, row, space, stack};
use iced::{
    event, keyboard, theme, window, Element, Length, Padding, Size, Subscription, Task, Theme,
};
use uplink_host::compositor::{Compositing, CompositorWatch};
use uplink_host::events::HostEvent;
use uplink_host::hostlog::HostLog;
use uplink_host::ipc::HostHandle;
use uplink_host::update_exit::UpdateExit;

use super::bridge::{HostBridge, ReceiverSlot};
use super::chrome;
use super::ctx::{AppCtx, ViewCtx};
use super::degraded::{self, GuidanceBlocks, GuidanceMessage, Platform};
use super::features::Features;
use super::pillar::PillarEvent;
use super::popup::{PopupEnv, PopupHost, PopupMessage};
use super::rounded_surface::{self, RoundedSurface, Transition};
use super::sidebar::{self, SidebarState};
use super::destination::Destination;
use super::scope::scope_message;
use super::startup::{self, CloseDecision, LaunchArgs};
use super::theming::ThemeSource;
use crate::config::{
    keys, Anchor, ConfigChanged, ConfigHandle, WindowGeometry, WindowPlacement, WindowSample,
};
use crate::effects::{EffectsHost, EffectsInputs, EffectsMessage};
use crate::features::{FeatureMessage, Route};
use crate::kit::restart_prompt::RestartPrompt;
use crate::kit::toast::{ToastActionKind, ToastMessage, ToastOptions};
use crate::motion::frames;
use crate::platform::elevation::{AdminAccess, ElevatedChild, Elevation, ElevationError};
use crate::platform::frame_probe::{self, WorkKind};
use crate::platform::relaunch::{self, RelaunchedChild};
use crate::platform::{display_server, icon, notifications, renderer, single_instance, tray};
use crate::theme::fonts;
use crate::theme::glass::{GlassEvent, GlassPlatform, GlassState, SurfaceAlphaProbe};
use crate::theme::Palette;
use crate::widgets;

const MAIN_SIZE: Size = Size::new(1280.0, 800.0);
const MAIN_MIN_SIZE: Size = Size::new(960.0, 640.0);
const APP_TITLE: &str = "Arcane Uplink";
const RESTART_FAILED: &str =
    "Could not start a new copy of the app. Close it and open it again from the Start menu or launcher.";
const ELEVATION_FAILED: &str =
    "Windows did not start the app as administrator. Try again, or open it with Run as administrator.";
/// Quiet time after the last move or resize before the window geometry is saved.
const GEOMETRY_SETTLE: Duration = Duration::from_millis(500);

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
    /// Like [`Message::Navigate`], but Events and Alerts open on their first tab instead of the
    /// one last used. For entry points outside the sidebar.
    NavigateFresh(Route),
    /// Shows a route on the tab a deep link names, or on its first tab when it names none.
    NavigateDestination(Destination),
    ShowMain,
    HideMain,
    Feature(Box<FeatureMessage>),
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
    /// A window moved, resized or changed scale; only the main window's is of interest.
    GeometryChanged(window::Id),
    /// The geometry timer tagged with this generation ran out.
    GeometrySettled(u64),
    GeometrySampled(WindowSample),
    Effects(EffectsMessage),
    Glass(GlassEvent),
    Popup(PopupMessage),
    /// Move keyboard focus to the next field, or the previous one when `true`.
    FocusMove(bool),
    /// Show or hide the "How to fix this" dialog of the limited-mode banner.
    Guidance(bool),
    /// A command block action inside the "How to fix this" dialog.
    GuidanceBlock(GuidanceMessage),
    /// Relaunch elevated on the current route and hand this instance over to it.
    Elevate,
    /// The UAC prompt was answered. The slot is emptied by the handler so the message stays
    /// `Clone` although the started child is not.
    Relaunched(Arc<Mutex<Option<Result<ElevatedChild, ElevationError>>>>),
    /// The single-instance handover to a relaunched instance finished.
    Handover(single_instance::Handover),
    /// "Restart now" in the restart prompt.
    RestartNow,
    /// "Later" in the restart prompt, or the prompt was dismissed.
    RestartLater,
    /// The X11 compositor started or stopped.
    CompositingChanged(Compositing),
    /// A page asked for the context menu of an entity.
    EntityMenu(Box<super::entity_menu::EntityMenuRequest>),
    /// The entity menu request passed its path check.
    EntityMenuReady(Box<super::entity_actions::EntityMenuReady>),
    /// An entity menu item was chosen.
    EntityAction(super::entity_menu::EntityAction),
    /// An OS action started from an entity menu finished.
    EntityActionDone(Result<uplink_host::shell_actions::Outcome, uplink_host::shell_actions::ShellActionError>),
    /// A step of the privileged action dialog.
    EntityFlow(crate::entity::FlowMessage),
    /// Escape while the privileged action dialog is open.
    EntityFlowEscape,
    /// What the service and Windows allow was read.
    EntityFacts(Box<crate::entity::EntityFacts>),
}

/// Starts this executable elevated with the given arguments.
type Relaunch = fn(&[String]) -> Result<ElevatedChild, ElevationError>;

/// Starts this executable again, unelevated, with the given arguments.
type Restart = fn(&[String]) -> std::io::Result<RelaunchedChild>;

/// Why this instance is handing over to a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelaunchKind {
    /// Relaunch as administrator.
    Elevate,
    /// Restart to apply a setting that needs a new window.
    Restart,
}

/// Progress of a relaunch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Relaunching {
    #[default]
    Idle,
    /// The UAC prompt is open on a worker thread; the answer arrives as [`Message::Relaunched`].
    Prompting,
    /// The new instance runs; waiting for it to own the single-instance socket.
    HandingOver(RelaunchKind),
    /// The new instance took over and this one is shutting down.
    Exiting,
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

fn geometry_event(event: iced::Event, _status: event::Status, id: window::Id) -> Option<Message> {
    match event {
        iced::Event::Window(
            window::Event::Moved(_) | window::Event::Resized(_) | window::Event::Rescaled(_),
        ) => Some(Message::GeometryChanged(id)),
        _ => None,
    }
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
    rounded: RoundedSurface,
    popup: PopupHost,
    /// The dialog of privileged actions chosen from any page menu.
    entity_flow: crate::entity::EntityActionFlow,
    guidance_open: bool,
    guidance: GuidanceBlocks,
    relaunch: Relaunch,
    restart: Restart,
    restart_prompt: Option<RestartPrompt>,
    relaunching: Relaunching,
    held_start: HeldStart,
    geometry_generation: u64,
}

/// Start-up work held back while a relaunch as administrator at start hands over, so the
/// instance it replaces never shows a window, a tray icon or widgets; released if the handover
/// is abandoned.
#[derive(Default)]
struct HeldStart {
    main_opened: bool,
    widgets: Option<Task<Message>>,
}

/// Longest the exit waits for runtime worker threads to wind down.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// Starts the host, builds the shell and runs the iced daemon until exit.
pub fn run(startup_warning: Option<String>) -> iced::Result {
    relaunch::Relaunch::capture_environment();
    crate::format::time::LocalOffset::init();
    HostLog::install("iced shell");
    init_tracing();
    if let Some(warning) = startup_warning {
        tracing::warn!("DLL search-order hardening failed: {warning}");
    }
    crate::platform::frame_probe::start();

    let config = ConfigHandle::load();
    if let Err(error) =
        crate::format::time::TimeZoneSetting::apply(config.get().time_zone.as_deref())
    {
        tracing::warn!("{error}; using the system time zone");
    }
    crate::format::time::ClockStyle::apply(config.get().time_format);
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

fn main_window_settings(
    ctx: &AppCtx,
    glass: &GlassState,
    rounded: &RoundedSurface,
) -> window::Settings {
    use uplink_host::widgets::desktop::platform_desktop_layer;

    let placement = WindowPlacement::resolve(
        ctx.ui.main_window().as_ref(),
        &platform_desktop_layer().displays(),
        MAIN_SIZE,
        MAIN_MIN_SIZE,
    );
    let mut settings = window::Settings {
        size: placement.size,
        position: match placement.anchor {
            Anchor::Default => window::Position::Default,
            Anchor::Centered => window::Position::Centered,
            Anchor::At(point) => window::Position::Specific(point),
        },
        maximized: placement.maximized,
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
    rounded.configure_window(&mut settings);
    settings
}

impl App {
    fn new(boot: Boot) -> (Self, Task<Message>) {
        let Boot {
            mut ctx,
            themes,
            host_events,
        } = boot;
        let renderer_info = renderer::RendererInfo::current();
        let glass = GlassState::launch(GlassPlatform::current(), renderer_info, ctx.theme.spec());
        let rounded = RoundedSurface::launch(
            &ctx.ui,
            renderer_info,
            RoundedSurface::detect_compositing(renderer_info),
            glass.support().is_transparent(),
        );
        let (main, open) = window::open(main_window_settings(&ctx, &glass, &rounded));
        frame_probe::register_main(main);
        let features = Features::new(&ctx);
        let sidebar = SidebarState::new(&ctx);
        let mut windows = HashMap::new();
        windows.insert(main, WindowKind::Main);
        let admin = AdminAccess::current();
        ctx.can_request_elevation = startup::can_request_elevation(admin, ctx.startup.args());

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
        let entity_flow =
            crate::entity::EntityActionFlow::new(crate::entity::EntityActions::new(ctx.host.clone()));
        let mut app = Self {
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
            rounded,
            popup: PopupHost::new(),
            entity_flow,
            guidance_open: false,
            guidance: GuidanceBlocks::for_platform(Platform::current()),
            relaunch: Elevation::relaunch_elevated,
            restart: relaunch::Relaunch::spawn,
            restart_prompt: None,
            relaunching: Relaunching::Idle,
            held_start: HeldStart::default(),
            geometry_generation: 0,
        };
        // Unit tests share a detached `ui.json` and must never reach a real UAC prompt.
        let elevating = if cfg!(test) {
            Task::none()
        } else {
            app.elevate_at_start(admin)
        };
        let restored = if app.relaunching == Relaunching::Idle {
            restored
        } else {
            app.held_start.widgets = Some(restored);
            Task::none()
        };
        let landing = app
            .ctx
            .startup
            .args()
            .route
            .map_or_else(Task::none, |destination| {
                Task::done(Message::NavigateDestination(destination))
            });
        (
            app,
            Task::batch([
                open.map(Message::WindowOpened),
                hooks,
                restored,
                elevating,
                landing,
            ]),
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
    /// over a confirmed material; widget windows never get an OS material. A rounded main window
    /// clears to transparent and paints its own rounded background.
    fn theme(&self, id: window::Id) -> Theme {
        match self.windows.get(&id) {
            Some(WindowKind::Main) => {
                let theme = self.main_palette(self.ctx.palette()).to_theme();
                if self.main_radius() > 0.0 {
                    rounded_surface::clear_background(&theme)
                } else {
                    theme
                }
            }
            _ => self.ctx.theme.iced_theme(self.ctx.clock.now()),
        }
    }

    /// The surface palette the main window paints with; fully opaque while a transparent window
    /// has no compositor.
    fn main_palette(&self, palette: Palette) -> Palette {
        let control = self.ctx.ui.control_fill.alpha();
        if self.rounded.paints_opaque() {
            self.glass.opaque_palette(palette, control)
        } else {
            self.glass.palette(palette, control)
        }
    }

    fn main_radius(&self) -> f32 {
        self.rounded.radius(&self.ctx.ui, chrome::is_maximized())
    }

    fn style(&self, theme: &Theme) -> theme::Style {
        let p = theme.palette();
        theme::Style {
            background_color: p.background,
            text_color: p.text,
        }
    }

    /// Whether anything on the main window moves: the theme, the sidebar, a toast or a feature.
    fn wants_frames(&self) -> bool {
        let ctx = &self.ctx;
        ctx.theme.is_animating(ctx.clock.now())
            || self.sidebar.is_animating(&ctx.clock)
            || ctx.toasts.is_animating(&ctx.clock)
            || self.features.wants_frames(ctx)
            || self.entity_flow.wants_frames(&ctx.clock)
    }

    fn subscription(&self) -> Subscription<Message> {
        let ctx = &self.ctx;
        Subscription::batch([
            // The only frame stream: iced keys a mapped subscription by its mapper, so per-source
            // streams would each run and redraw every window on every frame.
            frames(self.wants_frames()).map(Message::Frame),
            crate::platform::frame_probe::subscription(),
            ctx.toasts.subscription().map(Message::ToastTick),
            self.host_events.subscription().map(Message::Host),
            self.themes.subscription().map(Message::ThemeReload),
            window::close_requests().map(Message::CloseRequested),
            window::close_events().map(Message::WindowClosed),
            chrome::subscription(),
            event::listen_with(geometry_event),
            self.features.subscription(ctx),
            tray::subscription(ctx).map(Message::Tray),
            notifications::subscription(ctx).map(Message::Notifications),
            super::events_feed::subscription(ctx).map(Message::EventsFeed),
            single_instance::subscription(ctx).map(Message::SingleInstance),
            crate::platform::ui_thread::subscription().map(Message::UiTask),
            self.effects.subscription().map(Message::Effects),
            self.widgets.subscription(ctx).map(Message::WidgetWindow),
            self.popup.subscription(),
            if self.entity_flow.is_open() {
                iced::event::listen_with(entity_flow_escape)
            } else {
                Subscription::none()
            },
            iced::event::listen_with(focus_move_for_event),
            if self.guidance_open {
                iced::event::listen_with(guidance_escape)
            } else {
                Subscription::none()
            },
            if self.restart_prompt.is_some() {
                iced::event::listen_with(restart_escape)
            } else {
                Subscription::none()
            },
            self.compositor_subscription(),
        ])
    }

    /// Follows an X11 compositor while the main window is open.
    fn compositor_subscription(&self) -> Subscription<Message> {
        let main_open = self.windows.get(&self.main) == Some(&WindowKind::Main);
        if self.rounded.watches_compositor() && main_open {
            Subscription::run(compositor_changes).map(Message::CompositingChanged)
        } else {
            Subscription::none()
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        frame_probe::timed(WorkKind::Update, || self.update_untimed(message))
    }

    fn update_untimed(&mut self, message: Message) -> Task<Message> {
        // Animations started by this message must begin now, not at the last frame.
        self.ctx.clock.tick(Instant::now());
        // Animation ticks change no tray or window-material input.
        let animation_only = is_animation_tick(&message);
        let mut task = self.handle(message);
        crate::motion::set_main_shown(self.ctx.main_visible);
        crate::motion::set_effects_off(self.ctx.ui.effects_tier == crate::config::EffectsTier::Off);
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
        if self.glass.take_restart_request() {
            self.ctx.chrome.request_restart("Glass blur");
            task = Task::batch([task, self.drain_requests()]);
        }
        Task::batch([task, glass])
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Host(events) => self.on_host_events(events),
            Message::Navigate(route) => {
                self.navigate(route);
                Task::none()
            }
            Message::NavigateFresh(route) => {
                self.navigate(route);
                primary_tab_message(route)
                    .map_or_else(Task::none, |m| Task::done(Message::Feature(Box::new(m))))
            }
            Message::NavigateDestination(destination) => self.destination_task(destination),
            Message::ShowMain => self.show_main(),
            Message::HideMain => self.hide_main(),
            Message::Feature(message) => self.features.update(*message, &mut self.ctx),
            Message::Sidebar(message) => {
                self.sidebar.update(message, &mut self.ctx);
                Task::none()
            }
            Message::Toast(message) => self
                .toast_action(message)
                .map_or_else(Task::none, Task::done),
            Message::Elevate => self.elevate(),
            Message::Relaunched(answer) => self.on_relaunched(&answer),
            Message::Handover(handover) => self.on_handover(handover),
            Message::RestartNow => self.restart_now(),
            Message::RestartLater => {
                self.restart_prompt = None;
                Task::none()
            }
            Message::CompositingChanged(compositing) => {
                self.on_compositing_changed(compositing);
                Task::none()
            }
            Message::ToastTick(_) => Task::none(),
            Message::Frame(_) => {
                self.features.on_frame(&self.ctx);
                Task::none()
            }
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
            Message::EventsFeed(message) => {
                super::events_feed::update(message, &mut self.ctx, &mut self.features)
            }
            Message::SingleInstance(message) => single_instance::update(message, &mut self.ctx),
            Message::UiTask(task) => {
                task.run();
                Task::none()
            }
            Message::Chrome(message) => chrome::update(
                message,
                self.main,
                &self.ctx.ui,
                self.rounded.created_transparent(),
            ),
            Message::GeometryChanged(id) => self.on_geometry_changed(id),
            Message::GeometrySettled(generation) => self.on_geometry_settled(generation),
            Message::GeometrySampled(sample) => {
                self.on_geometry_sampled(&sample);
                Task::none()
            }
            Message::Effects(message) => self
                .effects
                .update(message, self.main)
                .map(Message::Effects),
            Message::Glass(event) => self.glass.update(self.main, event).map(Message::Glass),
            Message::EntityMenu(request) => super::entity_actions::EntityShell::request_menu(*request),
            Message::EntityMenuReady(ready) => {
                super::entity_actions::EntityShell::open_menu(&self.ctx, *ready)
            }
            Message::EntityAction(action) => {
                super::entity_actions::EntityShell::run(&mut self.ctx, &mut self.entity_flow, action)
            }
            Message::EntityFlow(message) => self.update_entity_flow(message),
            Message::EntityFlowEscape => match self.entity_flow.escape() {
                Some(message) => self.update_entity_flow(message),
                None => Task::none(),
            },
            Message::EntityFacts(facts) => {
                self.entity_flow.actions_mut().apply(*facts);
                Task::none()
            }
            Message::EntityActionDone(result) => {
                super::entity_actions::EntityShell::finished(&mut self.ctx, result);
                Task::none()
            }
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

    /// Shows the destination's route on its tab, or on the first tab when it names none.
    fn destination_task(&mut self, destination: Destination) -> Task<Message> {
        self.navigate(destination.route);
        destination
            .tab_message()
            .or_else(|| primary_tab_message(destination.route))
            .map_or_else(Task::none, |m| Task::done(Message::Feature(Box::new(m))))
    }

    /// Applies a toast message and returns what an action pressed on a toast asks for.
    fn toast_action(&mut self, message: ToastMessage) -> Option<Message> {
        // Expire first: a press that lands after the toast ran out must do nothing.
        self.ctx.toasts.tick(&self.ctx.clock);
        self.ctx.toasts.update(message, &self.ctx.clock);
        self.ctx.toasts.take_action().map(toast_action_message)
    }

    /// Relaunches elevated, then exits once the new instance owns the single-instance socket.
    fn elevate(&mut self) -> Task<Message> {
        if !self.ctx.can_request_elevation || self.relaunching != Relaunching::Idle {
            return Task::none();
        }
        self.relaunch_elevated(LaunchArgs::handover(
            Some(Destination::route(self.ctx.route)),
            std::process::id(),
        ))
    }

    /// Relaunches elevated at start when the "always run as administrator" setting asks for it.
    /// Runs once the single-instance guard is held, so a launch that only forwards to a running
    /// instance never prompts; a cancelled prompt leaves this launch running unelevated.
    fn elevate_at_start(&mut self, admin: AdminAccess) -> Task<Message> {
        let wanted = startup::elevate_at_start(
            self.ctx.ui.run_elevated,
            admin,
            self.ctx.can_request_elevation,
        );
        if !wanted || self.relaunching != Relaunching::Idle {
            return Task::none();
        }
        HostLog::record(format_args!(
            "elevation: always run as administrator is on, relaunching"
        ));
        let launch = self.ctx.startup.args();
        self.relaunch_elevated(launch.handing_over(std::process::id()))
    }

    /// Opens the UAC prompt on a blocking worker so the event loop keeps running meanwhile.
    fn relaunch_elevated(&mut self, args: LaunchArgs) -> Task<Message> {
        self.relaunching = Relaunching::Prompting;
        let relaunch = self.relaunch;
        let args = args.to_args();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || relaunch(&args))
                    .await
                    .unwrap_or_else(|error| Err(ElevationError::Failed(error.to_string())))
            },
            |answer| Message::Relaunched(Arc::new(Mutex::new(Some(answer)))),
        )
    }

    fn on_relaunched(
        &mut self,
        answer: &Mutex<Option<Result<ElevatedChild, ElevationError>>>,
    ) -> Task<Message> {
        let answer = answer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(answer) = answer else {
            return Task::none();
        };
        if self.relaunching != Relaunching::Prompting {
            return Task::none();
        }
        match answer {
            Ok(child) => {
                HostLog::record(format_args!(
                    "elevation: relaunched as administrator (pid {:?})",
                    child.pid()
                ));
                self.relaunching = Relaunching::HandingOver(RelaunchKind::Elevate);
                single_instance::hand_over(&mut self.ctx, move || child.is_running())
                    .map(Message::Handover)
            }
            Err(ElevationError::Cancelled) => {
                self.relaunching = Relaunching::Idle;
                self.ctx
                    .toast(ToastOptions::info("Administrator request was cancelled"));
                self.release_held_start()
            }
            Err(ElevationError::Failed(reason)) => {
                self.relaunching = Relaunching::Idle;
                HostLog::record(format_args!("elevation: relaunch failed: {reason}"));
                self.ctx
                    .toast(ToastOptions::error(ELEVATION_FAILED).title("Could not run as administrator"));
                self.release_held_start()
            }
        }
    }

    /// Starts a new instance on the current route and exits once it owns the single-instance
    /// socket. The configuration is written first so the new instance reads every change.
    fn restart_now(&mut self) -> Task<Message> {
        self.restart_prompt = None;
        if self.relaunching != Relaunching::Idle {
            return Task::none();
        }
        self.ctx.config.flush();
        self.widgets.flush();
        let args = LaunchArgs::handover(Some(Destination::route(self.ctx.route)), std::process::id()).to_args();
        match (self.restart)(&args) {
            Ok(mut child) => {
                HostLog::record(format_args!(
                    "restart: started a new instance (pid {:?})",
                    child.pid()
                ));
                self.relaunching = Relaunching::HandingOver(RelaunchKind::Restart);
                single_instance::hand_over(&mut self.ctx, move || child.is_running())
                    .map(Message::Handover)
            }
            Err(error) => {
                HostLog::record(format_args!(
                    "restart: could not start a new instance: {error}"
                ));
                self.ctx
                    .toast(ToastOptions::error(RESTART_FAILED).title("Could not restart"));
                Task::none()
            }
        }
    }

    fn on_compositing_changed(&mut self, compositing: Compositing) {
        let transition = self
            .rounded
            .on_compositing_changed(compositing, &self.ctx.ui);
        if transition == Transition::NeedsRestart {
            self.ctx
                .chrome
                .request_restart(rounded_surface::RESTART_REASON);
        }
    }

    fn on_handover(&mut self, handover: single_instance::Handover) -> Task<Message> {
        match handover {
            single_instance::Handover::Done => {
                self.relaunching = Relaunching::Exiting;
                self.shutdown()
            }
            single_instance::Handover::Abandoned => {
                let kind = match self.relaunching {
                    Relaunching::HandingOver(kind) => kind,
                    Relaunching::Idle | Relaunching::Prompting | Relaunching::Exiting => {
                        RelaunchKind::Elevate
                    }
                };
                self.relaunching = Relaunching::Idle;
                match kind {
                    RelaunchKind::Elevate => {
                        self.ctx.toast(
                            ToastOptions::error("The administrator instance did not take over")
                                .title("Could not run as administrator"),
                        );
                        self.release_held_start()
                    }
                    RelaunchKind::Restart => {
                        self.ctx.toast(
                            ToastOptions::error("The restarted app did not take over")
                                .title("Could not restart"),
                        );
                        Task::none()
                    }
                }
            }
        }
    }

    fn release_held_start(&mut self) -> Task<Message> {
        let held = std::mem::take(&mut self.held_start);
        let main = if held.main_opened {
            self.on_window_opened(self.main)
        } else {
            Task::none()
        };
        Task::batch([main, held.widgets.unwrap_or_else(Task::none)])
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
        if let Some(destination) = self.ctx.take_tab_request() {
            tasks.push(self.destination_task(destination));
        }
        if let Some(scope) = self.ctx.take_scope_request() {
            tasks.push(Task::done(Message::Feature(Box::new(scope_message(scope)))));
        }
        if let Some(request) = self.ctx.take_entity_menu_request() {
            tasks.push(Task::done(Message::EntityMenu(Box::new(request))));
        }
        if let Some(reason) = self.ctx.chrome.take_restart_request() {
            if self.relaunching == Relaunching::Idle {
                self.restart_prompt = Some(RestartPrompt::new(reason));
            }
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
        if let Some(reason) = self.rounded.on_config(&ui) {
            self.ctx.chrome.request_restart(reason);
        }
        if crate::format::time::take_settings_change() {
            self.features.on_time_settings_changed(&self.ctx);
        }
        chrome::on_config_changed(&mut self.ctx, self.main, &ui)
    }

    fn reload_themes(&mut self) {
        let registry = self.themes.registry();
        let errors = registry.errors().len();
        self.ctx
            .theme
            .replace_registry(registry, self.ctx.clock.now());
        if errors > 0 {
            self.ctx.toast(ToastOptions::warning(format!(
                "{errors} custom theme file(s) could not be loaded"
            )));
        }
    }

    /// Steps the privileged action dialog; the shell flow reports its result as a toast, so the
    /// outcome is dropped.
    fn update_entity_flow(&mut self, message: crate::entity::FlowMessage) -> Task<Message> {
        let (task, _outcome) = self.entity_flow.update(message, &mut self.ctx);
        task.map(Message::EntityFlow)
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
                let connected = status.is_connected();
                if !connected {
                    self.ctx.agent = None;
                }
                self.ctx.connection = status;
                if connected {
                    return self
                        .entity_flow
                        .actions()
                        .refresh()
                        .map(Message::EntityFacts);
                }
            }
            HostEvent::Agent(status) => self.ctx.agent = Some(status),
            HostEvent::PillarMode { agent } => self.ctx.pillars_via_agent = agent,
            HostEvent::Pillar { subscription, data } => {
                if !self.ctx.feed_hub.ingest(subscription, &data) {
                    return self.deliver_pillar(subscription, PillarEvent { subscription, data });
                }
            }
            HostEvent::PillarLagged { subscription } => {
                return self.deliver_pillar(subscription, PillarEvent::resync());
            }
            HostEvent::ExitForUpdate => return self.exit_for_update(),
        }
        Task::none()
    }

    /// Hands `event` to whoever opened `subscription` within the current update. An ended
    /// subscription or an unknown owner drops it.
    fn deliver_pillar(&mut self, subscription: u64, event: PillarEvent) -> Task<Message> {
        let Some(owner) = self.ctx.host.subscription_owner(subscription) else {
            return Task::none();
        };
        match pillar_message(&owner, event) {
            Some(message) => self.handle(message),
            None => Task::none(),
        }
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

    /// Restarts the quiet timer; geometry is only read once the window stops moving.
    fn on_geometry_changed(&mut self, id: window::Id) -> Task<Message> {
        if id != self.main || !self.ctx.main_visible {
            return Task::none();
        }
        self.geometry_generation += 1;
        let generation = self.geometry_generation;
        Task::perform(tokio::time::sleep(GEOMETRY_SETTLE), move |()| {
            Message::GeometrySettled(generation)
        })
    }

    /// Reads the live geometry. Events also report the maximised size and the minimised
    /// sentinel, so the window itself is asked for the state to save.
    fn on_geometry_settled(&mut self, generation: u64) -> Task<Message> {
        if generation != self.geometry_generation || !self.ctx.main_visible {
            return Task::none();
        }
        let main = self.main;
        window::position(main).then(move |position| {
            window::size(main).then(move |size| {
                window::scale_factor(main).then(move |scale| {
                    window::is_maximized(main).map(move |maximized| {
                        Message::GeometrySampled(WindowSample {
                            position,
                            size,
                            scale,
                            maximized,
                        })
                    })
                })
            })
        })
    }

    fn on_geometry_sampled(&mut self, sample: &WindowSample) {
        if !self.ctx.main_visible {
            return;
        }
        let previous = self.ctx.ui.main_window();
        if let Some(geometry) = WindowGeometry::record(previous.as_ref(), sample) {
            self.ctx
                .set_ui_state(keys::MAIN_WINDOW, Some(geometry), None);
        }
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
        if self.relaunching != Relaunching::Idle {
            self.held_start.main_opened = true;
            return Task::none();
        }
        // The plan depends on whether a tray exists, so it has to be attempted first.
        tray::ensure_created(&mut self.ctx);
        let alpha = SurfaceAlphaProbe::observed();
        let glass = self.glass.on_main_opened(id, alpha).map(Message::Glass);
        self.rounded.on_main_opened(alpha);
        let chrome = chrome::on_main_opened(&mut self.ctx, id, self.rounded.created_transparent());
        let opened = Task::batch([glass, chrome]);
        if startup::plan(&self.ctx).show_main {
            return Task::batch([opened, self.show_main()]);
        }
        opened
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
        frame_probe::timed(WorkKind::View, || self.view_untimed(id))
    }

    fn view_untimed(&self, id: window::Id) -> Element<'_, Message> {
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
        ctx.palette = self.main_palette(ctx.palette);
        let p = ctx.palette;
        let radius = self.main_radius();

        let mut page = column![]
            .spacing(12)
            .width(Length::Fill)
            .height(Length::Fill);
        if let Some(banner) = degraded::banner(&ctx.degraded, ctx.service_restarting, p) {
            page = page.push(banner);
        }
        page = page.push(
            container(self.features.view(self.ctx.route, &ctx))
                .width(Length::Fill)
                .height(Length::Fill),
        );

        // Inside the page padding, so the dialog's backdrop stays clear of rounded corners.
        let page: Element<'_, Message> = match &self.restart_prompt {
            Some(prompt) => prompt.view(page, Message::RestartNow, Message::RestartLater, p),
            None => page.into(),
        };
        let body = row![
            self.sidebar.view(&ctx, self.features.footer(&ctx), radius),
            container(page)
                .padding(16)
                .width(Length::Fill)
                .height(Length::Fill),
        ];
        // A canvas cannot be clipped to a rounded shape, so the scene keeps clear of the bottom
        // corners instead.
        let inset = rounded_surface::corner_inset(radius);
        let scene = container(self.effects.view(p).map(Message::Effects))
            .padding(Padding {
                top: 0.0,
                right: inset,
                bottom: inset,
                left: inset,
            })
            .width(Length::Fill)
            .height(Length::Fill);
        let layered = stack![body].push_under(scene);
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
        let framed = chrome::wrap_main_view(layered, &ctx, radius);
        // Outermost layer so toasts stay readable over modal backdrops.
        let toasts = self
            .ctx
            .toasts
            .view(p, &self.ctx.clock, chrome::title_bar_inset(ctx.config))
            .map(Message::Toast);
        match self.entity_flow.view(&ctx) {
            Some(dialog) => stack![framed, dialog.map(Message::EntityFlow), toasts].into(),
            None => stack![framed, toasts].into(),
        }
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

fn entity_flow_escape(
    event: iced::Event,
    _status: event::Status,
    _window: window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. })
            if crate::kit::modal::is_escape(&key) =>
        {
            Some(Message::EntityFlowEscape)
        }
        _ => None,
    }
}

fn restart_escape(
    event: iced::Event,
    _status: event::Status,
    _window: window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) => {
            RestartPrompt::on_key(&key, Message::RestartLater)
        }
        _ => None,
    }
}

/// Compositor states from a watch thread; ends at once where there is nothing to watch.
fn compositor_changes() -> impl Stream<Item = Compositing> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    CompositorWatch::start(move |compositing| tx.send(compositing).is_ok());
    stream::unfold(rx, |mut rx| async move {
        let compositing = rx.recv().await?;
        Some((compositing, rx))
    })
}

fn toast_action_message(kind: ToastActionKind) -> Message {
    match kind {
        ToastActionKind::RunAsAdministrator => Message::Elevate,
    }
}

/// Frame and toast ticks only advance animations, so the tray and glass sync can skip them.
fn is_animation_tick(message: &Message) -> bool {
    matches!(
        message,
        Message::Frame(_) | Message::ToastTick(_) | Message::GeometryChanged(_)
    )
}

/// The message that delivers `event` to the consumer that opened subscriptions as `owner`.
fn pillar_message(owner: &str, event: PillarEvent) -> Option<Message> {
    match owner {
        notifications::OWNER => Some(Message::Notifications(notifications::Message::Pillar(
            event,
        ))),
        super::events_feed::OWNER => Some(Message::EventsFeed(
            super::events_feed::Message::Pillar(event),
        )),
        _ => Features::pillar_message(owner, event).map(|m| Message::Feature(Box::new(m))),
    }
}

/// The message that selects the first tab of a route's feature, for the routes that have tabs
/// worth resetting.
fn primary_tab_message(route: Route) -> Option<FeatureMessage> {
    match route {
        Route::Events => Some(FeatureMessage::Events(
            crate::features::events::Message::ShowPrimary,
        )),
        Route::Alerts => Some(FeatureMessage::Alerts(
            crate::features::alerts::Message::ShowPrimary,
        )),
        _ => None,
    }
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
    fn one_frame_stream_serves_every_animating_source() {
        use crate::features::settings;
        use crate::kit::toast::ToastOptions;

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        let _guard = runtime.enter();
        let settled = app.ctx.clock.now() + Duration::from_secs(60);
        app.ctx.clock = crate::motion::MotionClock::new(settled, false);
        let frame_streams =
            |app: &App| crate::motion::frame_stream_count(app.subscription(), Message::Frame);
        assert!(!app.wants_frames(), "an idle app wants no frames");
        assert_eq!(frame_streams(&app), 0);

        app.navigate(Route::Settings);
        let _ = app.features.update(
            FeatureMessage::Settings(settings::Message::Tab(1)),
            &mut app.ctx,
        );
        app.ctx
            .toasts
            .push(ToastOptions::info("moving"), &app.ctx.clock);
        assert!(app.sidebar.is_animating(&app.ctx.clock));
        assert!(app.ctx.toasts.is_animating(&app.ctx.clock));
        assert!(app.features.wants_frames(&app.ctx));
        assert!(app.wants_frames());
        // The hidden-window gate is process-wide state other tests flip, so only a window that
        // showed throughout is held to exactly one stream.
        let shown_before = crate::motion::main_shown();
        let streams = frame_streams(&app);
        if shown_before && crate::motion::main_shown() {
            assert_eq!(streams, 1);
        } else {
            assert!(streams <= 1);
        }

        app.ctx
            .clock
            .tick(app.ctx.clock.now() + Duration::from_secs(60));
        assert!(!app.wants_frames(), "settled sources stop the stream");
        assert_eq!(frame_streams(&app), 0);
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
    fn fresh_navigation_resets_only_events_and_alerts() {
        assert!(matches!(
            primary_tab_message(Route::Events),
            Some(FeatureMessage::Events(
                crate::features::events::Message::ShowPrimary
            ))
        ));
        assert!(matches!(
            primary_tab_message(Route::Alerts),
            Some(FeatureMessage::Alerts(
                crate::features::alerts::Message::ShowPrimary
            ))
        ));
        for route in ROUTES {
            if !matches!(route, Route::Events | Route::Alerts) {
                assert!(primary_tab_message(route).is_none(), "{route:?}");
            }
        }
    }

    #[test]
    fn navigate_fresh_selects_the_route_and_plain_navigate_asks_for_no_reset() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        let _ = app.update(Message::NavigateFresh(Route::Alerts));
        assert_eq!(app.ctx.route, Route::Alerts);
        let plain = app.update(Message::Navigate(Route::Events));
        assert_eq!(app.ctx.route, Route::Events);
        assert_eq!(plain.units(), 0);
    }

    #[test]
    fn a_scoped_navigation_shows_the_route_and_sends_one_feature_message() {
        use super::super::scope::RouteScope;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        app.ctx.navigate_scoped(
            Route::Installs,
            RouteScope::InstallsPackage {
                key: "pkg".into(),
                at_unix_ms: None,
            },
        );
        let task = app.update(Message::Guidance(false));
        assert_eq!(app.ctx.route, Route::Installs);
        assert_eq!(task.units(), 1);
        assert!(app.ctx.take_scope_request().is_none());

        app.ctx.navigate_scoped(
            Route::Installs,
            RouteScope::InstallsPackage {
                key: "pkg".into(),
                at_unix_ms: None,
            },
        );
        app.ctx.navigate(Route::About);
        let plain = app.update(Message::Guidance(false));
        assert_eq!(app.ctx.route, Route::About);
        assert_eq!(plain.units(), 0, "a stale scope must not follow a plain navigation");
    }

    #[test]
    fn a_network_history_scope_shows_the_network_screen_and_sends_one_feature_message() {
        use super::super::scope::RouteScope;
        use crate::features::network::HistoryScope;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        app.ctx.navigate_scoped(
            Route::Network,
            RouteScope::NetworkHistory(HistoryScope {
                app_identity_id: "app-1".into(),
                display_name: "Alpha".into(),
            }),
        );
        let task = app.update(Message::Guidance(false));
        assert_eq!(app.ctx.route, Route::Network);
        assert_eq!(task.units(), 1);
        assert!(app.ctx.take_scope_request().is_none());
    }

    #[test]
    fn an_incident_scope_shows_reachability_and_sends_one_feature_message() {
        use super::super::scope::RouteScope;
        use crate::features::reachability::IncidentLink;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        app.ctx.navigate_scoped(
            Route::Reachability,
            RouteScope::ReachabilityIncident(IncidentLink {
                kind: uplink_proto::reachability::ReachabilityEventKind::EndpointDown,
                target_id: "t".into(),
                ts_unix_ms: 7,
            }),
        );
        let task = app.update(Message::Guidance(false));
        assert_eq!(app.ctx.route, Route::Reachability);
        assert_eq!(task.units(), 1);
    }

    #[test]
    fn a_destination_selects_its_tab_and_one_without_a_tab_resets_to_the_first() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        let task = app.update(Message::NavigateDestination(
            Destination::parse("settings/os").unwrap(),
        ));
        assert_eq!(app.ctx.route, Route::Settings);
        assert_eq!(task.units(), 1);

        app.ctx
            .navigate_destination(Destination::parse("events/types").unwrap());
        let task = app.update(Message::Guidance(false));
        assert_eq!(app.ctx.route, Route::Events);
        assert_eq!(task.units(), 1);

        let plain = app.update(Message::NavigateDestination(Route::Network.into()));
        assert_eq!(app.ctx.route, Route::Network);
        assert_eq!(plain.units(), 0);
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

    fn unread_event(subscription: u64, count: u32) -> HostEvent {
        use uplink_host::ipc::{PillarMessage, RouteMode};
        use uplink_proto::events::Event;
        let message = PillarMessage::Event {
            source: RouteMode::Agent,
            data: serde_json::to_value(Event::UnreadCount(count)).unwrap(),
        };
        HostEvent::Pillar {
            subscription,
            data: serde_json::to_value(message).unwrap(),
        }
    }

    #[test]
    fn a_pillar_batch_reaches_each_owner_in_order_within_one_update() {
        use uplink_proto::client::ConnectionStatus;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut app = app(&runtime);
        let unread = app
            .ctx
            .events_feed
            .unread_subscription()
            .expect("the unread subscription opens detached");
        let _ = app.update(Message::Host(vec![
            HostEvent::Connection(ConnectionStatus::Connected {
                protocol_version: 1,
                agent_version: "x".into(),
            }),
            unread_event(unread, 3),
            unread_event(unread, 7),
        ]));
        assert_eq!(app.ctx.sidebar.events_unread, 7);
        let _ = app.update(Message::Host(vec![
            unread_event(unread, 9),
            HostEvent::PillarLagged {
                subscription: unread,
            },
        ]));
        assert_eq!(app.ctx.sidebar.events_unread, 9);
    }

    #[test]
    fn pillar_events_route_to_the_owner_that_opened_the_subscription() {
        let event = || PillarEvent::resync();
        for owner in [
            "alerts",
            "installs",
            "network",
            "overview",
            "reachability",
            "resources",
            "updates",
        ] {
            assert!(
                matches!(pillar_message(owner, event()), Some(Message::Feature(_))),
                "{owner}"
            );
        }
        assert!(matches!(
            pillar_message("notifications", event()),
            Some(Message::Notifications(_))
        ));
        assert!(matches!(
            pillar_message("events-feed", event()),
            Some(Message::EventsFeed(_))
        ));
        assert!(pillar_message("nobody", event()).is_none());
    }

    mod elevation {
        use super::*;
        use crate::client::Failure;
        use crate::kit::toast::{ToastKind, ERROR_DURATION};

        fn relaunch_ok(_: &[String]) -> Result<ElevatedChild, ElevationError> {
            Ok(ElevatedChild::untracked(Some(4242)))
        }

        fn relaunch_cancelled(_: &[String]) -> Result<ElevatedChild, ElevationError> {
            Err(ElevationError::Cancelled)
        }

        fn relaunch_failed(_: &[String]) -> Result<ElevatedChild, ElevationError> {
            Err(ElevationError::Failed("no shell".into()))
        }

        fn relaunch_forbidden(_: &[String]) -> Result<ElevatedChild, ElevationError> {
            panic!("must not relaunch");
        }

        fn elevatable(runtime: &tokio::runtime::Runtime, relaunch: Relaunch) -> App {
            let mut app = app(runtime);
            app.ctx.can_request_elevation = true;
            app.relaunch = relaunch;
            app
        }

        /// Delivers the answer the app's relaunch function gives, as the worker thread would.
        fn answer_prompt(app: &mut App) {
            let answer = (app.relaunch)(&[]);
            let _ = app.update(Message::Relaunched(Arc::new(Mutex::new(Some(answer)))));
        }

        fn toasts_of(app: &App, kind: ToastKind) -> Vec<ToastOptions> {
            app.ctx
                .toasts
                .options()
                .filter(|o| o.kind == kind)
                .cloned()
                .collect()
        }

        #[test]
        fn the_run_as_administrator_action_maps_to_elevate() {
            assert!(matches!(
                toast_action_message(ToastActionKind::RunAsAdministrator),
                Message::Elevate
            ));
        }

        #[test]
        fn an_action_on_a_live_elevation_toast_yields_elevate() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = elevatable(&runtime, relaunch_forbidden);
            let t0 = app.ctx.clock.now();
            let id = app.ctx.toast_failure("Could not save", &Failure::Denied);
            app.ctx.clock.tick(t0 + Duration::from_secs(9));
            assert!(matches!(
                app.toast_action(ToastMessage::Action(id)),
                Some(Message::Elevate)
            ));
            assert!(app.toast_action(ToastMessage::Action(id)).is_none());
        }

        #[test]
        fn an_expired_elevation_toast_yields_nothing() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = elevatable(&runtime, relaunch_forbidden);
            let t0 = app.ctx.clock.now();
            let id = app.ctx.toast_failure("Could not save", &Failure::Denied);
            app.ctx
                .clock
                .tick(t0 + ERROR_DURATION + Duration::from_millis(1));
            assert!(app.toast_action(ToastMessage::Action(id)).is_none());
        }

        #[test]
        fn closing_an_elevation_toast_yields_nothing() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = elevatable(&runtime, relaunch_forbidden);
            let id = app.ctx.toast_failure("Could not save", &Failure::Denied);
            assert!(app.toast_action(ToastMessage::Dismiss(id)).is_none());
            assert!(app.toast_action(ToastMessage::Action(id)).is_none());
        }

        #[test]
        fn a_successful_relaunch_hands_over_on_the_current_route_and_exits() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = elevatable(&runtime, relaunch_ok);
            let _ = app.update(Message::Navigate(Route::Settings));
            let _ = app.update(Message::Elevate);
            assert_eq!(app.relaunching, Relaunching::Prompting);

            answer_prompt(&mut app);
            assert_eq!(
                app.relaunching,
                Relaunching::HandingOver(RelaunchKind::Elevate)
            );

            let _ = app.update(Message::Handover(single_instance::Handover::Done));
            assert_eq!(app.relaunching, Relaunching::Exiting);
        }

        #[test]
        fn a_second_elevate_while_prompting_is_ignored() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = elevatable(&runtime, relaunch_forbidden);
            let _ = app.update(Message::Elevate);
            assert_eq!(app.relaunching, Relaunching::Prompting);
            let _ = app.update(Message::Elevate);
            assert_eq!(app.relaunching, Relaunching::Prompting);
        }

        #[test]
        fn an_answer_without_a_prompt_is_ignored() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = elevatable(&runtime, relaunch_ok);
            answer_prompt(&mut app);
            assert_eq!(app.relaunching, Relaunching::Idle);
        }

        #[test]
        fn an_abandoned_handover_keeps_running_and_reports_it() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = elevatable(&runtime, relaunch_ok);
            let _ = app.update(Message::Elevate);
            answer_prompt(&mut app);
            let _ = app.update(Message::Handover(single_instance::Handover::Abandoned));
            assert_eq!(app.relaunching, Relaunching::Idle);
            assert_eq!(toasts_of(&app, ToastKind::Error).len(), 1);
        }

        #[test]
        fn a_cancelled_relaunch_keeps_running_with_an_info_toast() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = elevatable(&runtime, relaunch_cancelled);
            let _ = app.update(Message::Elevate);
            answer_prompt(&mut app);
            assert_eq!(app.relaunching, Relaunching::Idle);
            let infos = toasts_of(&app, ToastKind::Info);
            assert_eq!(infos.len(), 1);
            assert_eq!(infos[0].message, "Administrator request was cancelled");
            assert!(toasts_of(&app, ToastKind::Error).is_empty());
        }

        #[test]
        fn a_failed_relaunch_keeps_running_with_an_error_toast() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = elevatable(&runtime, relaunch_failed);
            let _ = app.update(Message::Elevate);
            answer_prompt(&mut app);
            assert_eq!(app.relaunching, Relaunching::Idle);
            let errors = toasts_of(&app, ToastKind::Error);
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].message, ELEVATION_FAILED);
        }

        #[test]
        fn elevate_does_nothing_when_elevation_cannot_be_requested() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = elevatable(&runtime, relaunch_forbidden);
            app.ctx.can_request_elevation = false;
            let _ = app.update(Message::Elevate);
            assert_eq!(app.relaunching, Relaunching::Idle);
        }

        fn running_elevated(runtime: &tokio::runtime::Runtime, relaunch: Relaunch) -> App {
            let mut app = elevatable(runtime, relaunch);
            app.ctx.ui.run_elevated = true;
            app
        }

        #[test]
        fn the_setting_relaunches_at_start_with_the_launch_args_and_holds_the_window() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = running_elevated(&runtime, relaunch_ok);
            let _ = app.elevate_at_start(AdminAccess::Administrator);
            assert_eq!(app.relaunching, Relaunching::Prompting);

            let _ = app.update(Message::WindowOpened(app.main));
            assert!(app.held_start.main_opened);
            assert!(!app.ctx.main_visible);

            answer_prompt(&mut app);
            assert_eq!(
                app.relaunching,
                Relaunching::HandingOver(RelaunchKind::Elevate)
            );

            let _ = app.update(Message::Handover(single_instance::Handover::Done));
            assert_eq!(app.relaunching, Relaunching::Exiting);
        }

        #[test]
        fn an_abandoned_start_up_handover_releases_what_it_held() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = running_elevated(&runtime, relaunch_ok);
            let _ = app.elevate_at_start(AdminAccess::Administrator);
            answer_prompt(&mut app);
            app.held_start.widgets = Some(Task::none());
            let _ = app.update(Message::Handover(single_instance::Handover::Abandoned));
            assert_eq!(app.relaunching, Relaunching::Idle);
            assert!(app.held_start.widgets.is_none());
            assert!(!app.held_start.main_opened);
            assert_eq!(toasts_of(&app, ToastKind::Error).len(), 1);
        }

        #[test]
        fn a_cancelled_start_up_prompt_continues_unelevated_with_an_info_toast() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = running_elevated(&runtime, relaunch_cancelled);
            let _ = app.elevate_at_start(AdminAccess::Administrator);
            answer_prompt(&mut app);
            assert_eq!(app.relaunching, Relaunching::Idle);
            assert!(!app.held_start.main_opened);
            assert_eq!(toasts_of(&app, ToastKind::Info).len(), 1);
            assert!(toasts_of(&app, ToastKind::Error).is_empty());
        }

        #[test]
        fn cancel_releases_the_held_start() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = running_elevated(&runtime, relaunch_cancelled);
            let _ = app.elevate_at_start(AdminAccess::Administrator);
            let _ = app.update(Message::WindowOpened(app.main));
            app.held_start.widgets = Some(Task::none());
            assert!(app.held_start.main_opened);
            answer_prompt(&mut app);
            assert_eq!(app.relaunching, Relaunching::Idle);
            assert!(!app.held_start.main_opened);
            assert!(app.held_start.widgets.is_none());
        }

        #[test]
        fn nothing_relaunches_at_start_when_the_setting_is_off_or_elevation_is_unavailable() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut off = elevatable(&runtime, relaunch_forbidden);
            off.ctx.ui.run_elevated = false;
            let _ = off.elevate_at_start(AdminAccess::Administrator);
            assert_eq!(off.relaunching, Relaunching::Idle);

            let mut unavailable = running_elevated(&runtime, relaunch_forbidden);
            unavailable.ctx.can_request_elevation = false;
            let _ = unavailable.elevate_at_start(AdminAccess::Administrator);
            assert_eq!(unavailable.relaunching, Relaunching::Idle);
        }
    }

    mod restart {
        use std::cell::RefCell;

        use super::*;
        use crate::config::{TitleBar, UiConfig};
        use crate::kit::toast::ToastKind;

        thread_local! {
            static SPAWNED: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
        }

        fn spawned() -> Vec<Vec<String>> {
            SPAWNED.with(|calls| calls.borrow().clone())
        }

        fn spawn_ok(args: &[String]) -> std::io::Result<RelaunchedChild> {
            SPAWNED.with(|calls| calls.borrow_mut().push(args.to_vec()));
            Ok(RelaunchedChild::untracked())
        }

        fn spawn_failed(_: &[String]) -> std::io::Result<RelaunchedChild> {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "executable missing",
            ))
        }

        fn restartable(runtime: &tokio::runtime::Runtime, restart: Restart) -> App {
            let mut app = app(runtime);
            app.restart = restart;
            app
        }

        fn errors(app: &App) -> Vec<ToastOptions> {
            app.ctx
                .toasts
                .options()
                .filter(|o| o.kind == ToastKind::Error)
                .cloned()
                .collect()
        }

        fn tick(app: &mut App) {
            let _ = app.update(Message::ToastTick(Instant::now()));
        }

        #[test]
        fn a_restart_request_opens_the_prompt_and_later_closes_it() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = restartable(&runtime, spawn_ok);
            app.ctx.chrome.request_restart("Graphics mode");
            tick(&mut app);
            assert_eq!(
                app.restart_prompt,
                Some(RestartPrompt::new("Graphics mode"))
            );
            let _ = app.update(Message::RestartLater);
            assert_eq!(app.restart_prompt, None);
            assert!(spawned().is_empty());
        }

        #[test]
        fn restart_now_spawns_once_on_the_current_route_and_exits_after_the_handover() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = restartable(&runtime, spawn_ok);
            let _ = app.update(Message::Navigate(Route::Settings));
            app.ctx.chrome.request_restart("Rounded window corners");
            tick(&mut app);
            let _ = app.update(Message::RestartNow);
            assert_eq!(app.restart_prompt, None);
            assert_eq!(
                app.relaunching,
                Relaunching::HandingOver(RelaunchKind::Restart)
            );
            let pid = std::process::id().to_string();
            assert_eq!(
                spawned(),
                vec![vec![
                    "--route".to_owned(),
                    "settings".to_owned(),
                    "--replace-pid".to_owned(),
                    pid,
                    "--no-elevate".to_owned(),
                ]]
            );

            let _ = app.update(Message::RestartNow);
            let _ = app.update(Message::Elevate);
            assert_eq!(spawned().len(), 1, "one relaunch per handover");

            let _ = app.update(Message::Handover(single_instance::Handover::Done));
            assert_eq!(app.relaunching, Relaunching::Exiting);
        }

        #[test]
        fn an_abandoned_restart_keeps_running_with_its_own_toast() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = restartable(&runtime, spawn_ok);
            let _ = app.update(Message::RestartNow);
            let _ = app.update(Message::Handover(single_instance::Handover::Abandoned));
            assert_eq!(app.relaunching, Relaunching::Idle);
            let errors = errors(&app);
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].message, "The restarted app did not take over");
            assert_eq!(errors[0].title.as_deref(), Some("Could not restart"));
        }

        #[test]
        fn a_failed_spawn_keeps_running_with_the_reason() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = restartable(&runtime, spawn_failed);
            let _ = app.update(Message::RestartNow);
            assert_eq!(app.relaunching, Relaunching::Idle);
            let errors = errors(&app);
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].message, RESTART_FAILED);
            assert_eq!(errors[0].title.as_deref(), Some("Could not restart"));
        }

        fn linux_surface(rounded: bool, compositing: Compositing) -> RoundedSurface {
            let config = UiConfig {
                rounded_corners: rounded,
                title_bar: TitleBar::Themed,
                ..UiConfig::default()
            };
            RoundedSurface::decide(
                rounded_surface::Os::Linux,
                &config,
                true,
                compositing,
                true,
                false,
            )
        }

        #[test]
        fn turning_rounded_corners_on_after_an_opaque_launch_asks_to_restart() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = restartable(&runtime, spawn_ok);
            app.ctx.update_config(|c| {
                c.rounded_corners = false;
                c.title_bar = TitleBar::Themed;
            });
            tick(&mut app);
            app.rounded = linux_surface(false, Compositing::Composited);
            app.ctx.update_config(|c| c.rounded_corners = true);
            tick(&mut app);
            assert_eq!(
                app.restart_prompt,
                Some(RestartPrompt::new(rounded_surface::RESTART_REASON))
            );
            let _ = app.update(Message::RestartLater);
            app.ctx.update_config(|c| c.rounded_corners = false);
            tick(&mut app);
            assert_eq!(app.restart_prompt, None, "turning off never asks");
        }

        #[test]
        fn a_compositor_appearing_after_an_opaque_launch_asks_to_restart() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = restartable(&runtime, spawn_ok);
            app.ctx.update_config(|c| {
                c.rounded_corners = true;
                c.title_bar = TitleBar::Themed;
            });
            tick(&mut app);
            app.rounded = linux_surface(true, Compositing::NotComposited);
            let _ = app.update(Message::CompositingChanged(Compositing::Composited));
            assert_eq!(
                app.restart_prompt,
                Some(RestartPrompt::new(rounded_surface::RESTART_REASON))
            );
        }

        #[test]
        fn a_transparent_window_paints_square_and_opaque_while_the_compositor_is_off() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let mut app = restartable(&runtime, spawn_ok);
            app.ctx.update_config(|c| {
                c.rounded_corners = true;
                c.title_bar = TitleBar::Themed;
                c.corner_radius = 12;
            });
            tick(&mut app);
            app.rounded = linux_surface(true, Compositing::Composited);
            app.rounded
                .on_main_opened(crate::theme::glass::SurfaceAlpha::Composited);
            assert_eq!(app.main_radius(), 12.0);
            assert_eq!(app.theme(app.main).palette().background.a, 0.0);

            let _ = app.update(Message::CompositingChanged(Compositing::NotComposited));
            assert_eq!(app.main_radius(), 0.0);
            assert_eq!(app.theme(app.main).palette().background.a, 1.0);
            assert_eq!(app.restart_prompt, None);

            let _ = app.update(Message::CompositingChanged(Compositing::Composited));
            assert_eq!(app.main_radius(), 12.0);
        }
    }
}
