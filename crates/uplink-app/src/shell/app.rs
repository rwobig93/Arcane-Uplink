//! The iced daemon: one main window plus widget windows over a shared [`AppCtx`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::futures::stream::{self, Stream};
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
use super::ctx::{AppCtx, SecondaryTransparency, ViewCtx};
use super::degraded::{self, GuidanceBlocks, GuidanceMessage, Platform};
use super::destination::Destination;
use super::features::Features;
use super::pillar::PillarEvent;
use super::popup::{PopupEnv, PopupHost, PopupMessage};
use super::rounded_surface::{self, RoundedSurface, Transition};
use super::scope::scope_message;
use super::selection::{Pending as PendingSelection, Progress, Selection};
use super::sidebar::{self, SidebarState};
use super::startup::{self, CloseDecision, HideStrategy, LaunchArgs};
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
use crate::platform::wayland_activation::ActivationToken;
use crate::platform::{display_server, icon, notifications, renderer, single_instance, tray};
use crate::theme::color::with_alpha;
use crate::theme::fonts;
use crate::theme::glass::{GlassEvent, GlassPlatform, GlassState, SurfaceAlphaProbe};
use crate::theme::Palette;
use crate::widgets;

use self::update_restart::UpdateRestart;

mod elevation;
mod scaling;
pub(crate) mod update_restart;
mod view;
mod windows;

const MAIN_SIZE: Size = Size::new(1280.0, 800.0);
pub(crate) const MAIN_MIN_SIZE: Size = Size::new(960.0, 640.0);
const APP_TITLE: &str = "Arcane Uplink";
const RESTART_FAILED: &str =
    "Could not start a new copy of the app. Close it and open it again from the Start menu or launcher.";
const ELEVATION_FAILED: &str =
    "Windows did not start the app as administrator. Try again, or open it with Run as administrator.";
const PREFERENCES_UNSAVED: &str = "Could not save your preferences";
const PREFERENCES_UNSAVED_HELP: &str =
    "Changes are lost when Arcane Uplink closes. Check that the disk is not full and that you can \
     write to the preferences folder.";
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
    /// The route and tab of a deep link are showing, so its selection may be applied.
    SelectionArmed,
    ShowMain,
    /// [`Message::ShowMain`] asked for by a click the desktop sent an activation token with.
    ShowMainWithToken(ActivationToken),
    HideMain,
    /// The main window gained or lost the keyboard focus; sent on native Wayland only.
    MainFocus {
        window: window::Id,
        focused: bool,
    },
    /// The desktop could not be asked to raise this main window.
    MainNotRaised(window::Id),
    Feature(Box<FeatureMessage>),
    Sidebar(sidebar::Message),
    Toast(ToastMessage),
    ToastTick(Instant),
    /// The preferences file could not be written.
    ConfigSaveFailed,
    /// What the operating system answered about reduced motion.
    SystemMotion(Option<bool>),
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
    /// The work area of the main window's monitor in points; `None` when it cannot be told.
    ScreenMeasured(Option<Size>),
    /// The main window and its work area after an interface scale change.
    MainRefit(WindowSample, Option<iced::Rectangle>),
    /// The system scale of the main window changed.
    MainRescaled(window::Id),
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
    EntityActionDone(
        Result<uplink_host::shell_actions::Outcome, uplink_host::shell_actions::ShellActionError>,
    ),
    /// A step of the privileged action dialog.
    EntityFlow(crate::entity::FlowMessage),
    /// Escape while the privileged action dialog is open.
    EntityFlowEscape,
    /// What the service and Windows allow was read.
    EntityFacts(Box<crate::entity::EntityFacts>),
}

impl Message {
    /// Shows the main window, with the activation token of the click that asked for it, if any.
    pub fn show_main(token: Option<ActivationToken>) -> Self {
        token.map_or(Self::ShowMain, Self::ShowMainWithToken)
    }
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
        ) if crate::motion::is_main_window(id) => Some(Message::GeometryChanged(id)),
        _ => None,
    }
}

fn rescaled_event(event: iced::Event, _status: event::Status, id: window::Id) -> Option<Message> {
    match event {
        iced::Event::Window(window::Event::Rescaled(_)) if crate::motion::is_main_window(id) => {
            Some(Message::MainRescaled(id))
        }
        _ => None,
    }
}

fn main_focus_event(event: iced::Event, _status: event::Status, id: window::Id) -> Option<Message> {
    let focused = match event {
        iced::Event::Window(window::Event::Focused) => true,
        iced::Event::Window(window::Event::Unfocused) => false,
        _ => return None,
    };
    crate::motion::is_main_window(id).then_some(Message::MainFocus {
        window: id,
        focused,
    })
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
    update_restart: UpdateRestart,
    restart_prompt: Option<RestartPrompt>,
    relaunching: Relaunching,
    held_start: HeldStart,
    geometry_generation: u64,
    /// What a deep link asked to open, until its screen has the data to do it.
    pending_selection: Option<PendingSelection>,
    /// A replacement main window was opened after the previous one was closed to hide it;
    /// it is revealed once it reports open.
    main_reopening: bool,
    /// The first main window reported open, so glass and rounded corners know the surface alpha.
    main_surface_confirmed: bool,
    main_focus: windows::MainFocus,
    session: Session,
    /// How many times the main page was built; tests read it to see hidden frames skip it.
    main_page_builds: std::cell::Cell<u64>,
}

/// What the shell takes from the desktop session it runs in; tests pick their own.
#[derive(Clone, Copy)]
struct Session {
    hide: HideStrategy,
    /// Creates the tray icon unless that was already tried, and records whether one exists.
    create_tray: fn(&mut AppCtx),
}

impl Session {
    fn current() -> Self {
        Self {
            hide: HideStrategy::current(),
            create_tray: tray::ensure_created,
        }
    }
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
            App::new(boot, Session::current())
        },
        App::update,
        App::view,
    )
    .title(App::title)
    .scale_factor(App::scale_factor)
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

    // iced_winit logs every pixel of the window icon at info.
    let mut filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,iced_winit=warn"));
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
        ctx.app_scale,
    );
    let mut settings = window::Settings {
        size: placement.size,
        position: match placement.anchor {
            Anchor::Default => window::Position::Default,
            Anchor::Centered => window::Position::SpecificWith(ctx.app_scale.centred()),
            Anchor::At(point) => window::Position::Specific(point),
        },
        maximized: placement.maximized,
        // Unlike the size, iced does not apply the interface scale to it.
        min_size: Some(ctx.app_scale.to_points(MAIN_MIN_SIZE)),
        // Revealed by the startup plan once the host has decided.
        visible: false,
        exit_on_close_request: false,
        icon: icon::window_icon(),
        ..window::Settings::default()
    };
    #[cfg(target_os = "linux")]
    {
        settings.platform_specific.application_id =
            crate::platform::linux_application_id().to_string();
    }
    chrome::configure_main_window(&mut settings, &ctx.ui);
    glass.configure_window(&mut settings);
    rounded.configure_window(&mut settings);
    settings
}

impl App {
    fn new(boot: Boot, session: Session) -> (Self, Task<Message>) {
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
        let settings = main_window_settings(&ctx, &glass, &rounded);
        ctx.secondary_transparency = SecondaryTransparency::for_session(settings.transparent);
        let mut features = Features::new(&ctx);
        // Unit tests never run the boot tasks, so a started one would stay pending for good.
        let feature_start = if cfg!(test) {
            Task::none()
        } else {
            features.start(&ctx)
        };
        let system_motion = ctx.read_system_motion().map(Message::SystemMotion);
        let sidebar = SidebarState::new(&ctx);
        let admin = AdminAccess::current();
        ctx.can_request_elevation = startup::can_request_elevation(admin, ctx.startup.args());

        let hooks = Task::batch([
            tray::init(&mut ctx),
            notifications::init(&mut ctx),
            super::events_feed::init(&mut ctx),
            single_instance::init(&mut ctx),
        ]);
        // Only after the single-instance check: a launch that just forwards to a running instance
        // exits there and must not flash a tray icon.
        let opens_main = session.hide.creates_hidden_window() || {
            // The plan depends on whether a tray exists, so it has to be attempted first.
            (session.create_tray)(&mut ctx);
            startup::plan(&ctx).show_main
        };
        let mut windows = HashMap::new();
        let (main, open) = if opens_main {
            let (main, open) = window::open(settings);
            windows.insert(main, WindowKind::Main);
            (main, open)
        } else {
            // An id without a window, which `show_main` replaces with a real one.
            (window::Id::unique(), Task::none())
        };
        frame_probe::register_main(main);
        crate::motion::set_main_window(main);
        let applied_theme = ctx.ui.theme_id.clone();
        let effects = EffectsHost::for_main_window(&EffectsInputs::from_ctx(&ctx));
        let mut widgets = widgets::Runtime::new(&ctx);
        let restored = widgets
            .sync(&mut ctx, &mut windows)
            .map(Message::WidgetWindow);
        let entity_flow = crate::entity::EntityActionFlow::new(crate::entity::EntityActions::new(
            ctx.host.clone(),
        ));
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
            update_restart: UpdateRestart::new(),
            restart_prompt: None,
            relaunching: Relaunching::Idle,
            held_start: HeldStart::default(),
            geometry_generation: 0,
            pending_selection: None,
            main_reopening: false,
            main_surface_confirmed: false,
            main_focus: windows::MainFocus::default(),
            session,
            main_page_builds: std::cell::Cell::new(0),
        };
        if !opens_main {
            // No window will report open, so the icon gets its native menu here.
            tray::refresh(&mut app.ctx);
        }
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
            .clone()
            .map_or_else(Task::none, |destination| {
                Task::done(Message::NavigateDestination(destination))
            });
        (
            app,
            Task::batch([
                open.map(Message::WindowOpened),
                hooks,
                feature_start,
                system_motion,
                restored,
                elevating,
                landing,
            ]),
        )
    }

    fn scale_factor(&self, _id: window::Id) -> f32 {
        self.ctx.app_scale.factor()
    }

    fn title(&self, id: window::Id) -> String {
        match self.windows.get(&id) {
            Some(WindowKind::Widget(widget)) => {
                match self
                    .ctx
                    .widgets
                    .manager()
                    .view(widget)
                    .ok()
                    .and_then(|view| view.name)
                {
                    Some(name) => format!("{name} - {APP_TITLE} widget"),
                    None => format!("{APP_TITLE} widget"),
                }
            }
            Some(WindowKind::Popup) => format!("{APP_TITLE} menu"),
            _ => APP_TITLE.to_owned(),
        }
    }

    /// The main window carries the glass surface palette, so its backdrop can be translucent
    /// over a confirmed material; widget windows never get an OS material. A rounded main window
    /// clears to transparent and paints its own rounded background. Widget and popup windows
    /// created transparent (X11) must still look opaque, also with a custom theme whose base
    /// colour is translucent.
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
            _ if self.ctx.secondary_transparency != SecondaryTransparency::default() => {
                let palette = self.ctx.palette();
                Palette {
                    base: with_alpha(palette.base, 1.0),
                    ..palette
                }
                .to_theme()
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
            ctx.config
                .save_failures()
                .map(|()| Message::ConfigSaveFailed),
            self.host_events.subscription().map(Message::Host),
            self.themes.subscription().map(Message::ThemeReload),
            window::close_requests().map(Message::CloseRequested),
            window::close_events().map(Message::WindowClosed),
            event::listen_with(rescaled_event),
            chrome::subscription(),
            event::listen_with(geometry_event),
            if self.session.hide == HideStrategy::CloseWindow {
                event::listen_with(main_focus_event)
            } else {
                Subscription::none()
            },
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
        let task = frame_probe::timed(WorkKind::Update, || self.update_untimed(message));
        if self.main_repaints() {
            task
        } else {
            run_through_the_event_loop(task)
        }
    }

    /// Whether the main window is sure to be painted soon, which wakes the event loop. A Wayland
    /// compositor stops painting a covered or minimised window, and winit does not wake the loop
    /// again for a redraw it is already waiting to deliver, so there only a focused window counts.
    fn main_repaints(&self) -> bool {
        self.windows.contains_key(&self.main)
            && (self.session.hide != HideStrategy::CloseWindow || self.main_focus.focused)
    }

    fn update_untimed(&mut self, message: Message) -> Task<Message> {
        // Animations started by this message must begin now, not at the last frame.
        self.ctx.clock.tick(Instant::now());
        // Animation ticks change no tray or window-material input.
        let animation_only = is_animation_tick(&message);
        let mut task = self.handle(message);
        task = Task::batch([task, self.retry_selection()]);
        crate::motion::set_main_shown(self.ctx.main_visible);
        crate::motion::set_effects_off(self.ctx.ui.effects_tier == crate::config::EffectsTier::Off);
        crate::motion::set_smooth_chart_scroll(self.ctx.ui.smooth_chart_scroll);
        self.ctx.toasts.tick(&self.ctx.clock);
        task = Task::batch([task, self.drain_requests()]);
        // After every message, since whatever held the restart back ends through one.
        task = Task::batch([task, self.restart_after_update()]);
        task = Task::batch([task, self.sync_scale()]);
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
            Message::SelectionArmed => {
                if let Some(pending) = self.pending_selection.as_mut() {
                    pending.armed = true;
                }
                Task::none()
            }
            Message::ShowMain => self.show_main(None),
            Message::ShowMainWithToken(token) => self.show_main(Some(token)),
            Message::MainFocus { window, focused } => {
                self.on_main_focus(window, focused);
                Task::none()
            }
            Message::MainNotRaised(window) => self.on_main_not_raised(window),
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
            Message::ConfigSaveFailed => {
                self.ctx.toast(
                    ToastOptions::error(PREFERENCES_UNSAVED_HELP).title(PREFERENCES_UNSAVED),
                );
                Task::none()
            }
            Message::SystemMotion(reduced) => {
                self.ctx.set_system_motion(reduced);
                Task::none()
            }
            Message::Frame(_) => self.features.on_frame(&self.ctx),
            Message::ThemeReload(_) => {
                self.reload_themes();
                self.features.on_theme_reload(&mut self.ctx);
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
            Message::ScreenMeasured(screen) => {
                self.ctx.screen = screen.or(self.ctx.screen);
                Task::none()
            }
            Message::MainRefit(sample, area) => self.on_main_refit(&sample, area),
            Message::MainRescaled(id) => self.apply_main_min_size(id),
            Message::Effects(message) => self
                .effects
                .update(message, self.main)
                .map(Message::Effects),
            Message::Glass(event) => self.glass.update(self.main, event).map(Message::Glass),
            Message::EntityMenu(request) => {
                super::entity_actions::EntityShell::request_menu(*request)
            }
            Message::EntityMenuReady(ready) => {
                super::entity_actions::EntityShell::open_menu(&self.ctx, *ready)
            }
            Message::EntityAction(action) => super::entity_actions::EntityShell::run(
                &mut self.ctx,
                &mut self.entity_flow,
                action,
            ),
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
                    transparency: self.ctx.secondary_transparency,
                    scale: self.ctx.app_scale,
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
                iced::advanced::widget::operate(crate::kit::focus_button::move_focus(backwards))
                    .chain(crate::kit::focus_reveal::reveal_focused())
            }
        }
    }

    fn navigate(&mut self, route: Route) {
        self.ctx.route = route;
        self.sidebar.set_route(route, &self.ctx.clock);
        if self
            .pending_selection
            .as_ref()
            .is_some_and(|pending| pending.route != route)
        {
            self.pending_selection = None;
        }
    }

    /// Shows the destination's route on its tab, or on the first tab when it names none, then
    /// opens what its selection names once the screen has the data.
    fn destination_task(&mut self, destination: Destination) -> Task<Message> {
        self.navigate(destination.route);
        self.pending_selection = None;
        let tab = destination
            .tab_message()
            .or_else(|| primary_tab_message(destination.route))
            .map_or_else(Task::none, |m| Task::done(Message::Feature(Box::new(m))));
        if destination.selection.is_empty() {
            return tab;
        }
        self.pending_selection = Some(PendingSelection::new(
            destination.route,
            destination.selection,
        ));
        tab.chain(Task::done(Message::SelectionArmed))
    }

    /// Offers the pending selection to its screen; called after every message, since the data it
    /// waits for arrives as ordinary messages.
    fn retry_selection(&mut self) -> Task<Message> {
        let Some(pending) = self.pending_selection.as_ref().filter(|p| p.armed) else {
            return Task::none();
        };
        if pending.expired() {
            tracing::info!(route = ?pending.route, "a deep link selection found nothing to open");
            self.pending_selection = None;
            return Task::none();
        }
        let (route, selection) = (pending.route, pending.selection.clone());
        let progress = if route == Route::Overview {
            self.select_overview(&selection)
        } else {
            self.features.select(route, &selection, &mut self.ctx)
        };
        if progress.done {
            self.pending_selection = None;
        }
        progress.task
    }

    /// The Overview screen's own selector: `fix=open` shows the "How to fix this" dialog once the
    /// banner that offers it is up.
    fn select_overview(&mut self, selection: &Selection) -> Progress<Message> {
        if selection.get("fix").is_none() {
            return Progress::done(Task::none());
        }
        if !self.ctx.degraded().degraded {
            return Progress::waiting();
        }
        self.guidance_open = true;
        Progress::done(Task::none())
    }

    /// Applies a toast message and returns what an action pressed on a toast asks for.
    fn toast_action(&mut self, message: ToastMessage) -> Option<Message> {
        // Expire first: a press that lands after the toast ran out must do nothing.
        self.ctx.toasts.tick(&self.ctx.clock);
        self.ctx.toasts.update(message, &self.ctx.clock);
        self.ctx.toasts.take_action().map(toast_action_message)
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
                if kind == RelaunchKind::Restart {
                    self.forget_hidden_window();
                }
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
        // Read again, so a change of the system preference shows up without a restart.
        Task::batch([
            self.ctx.read_system_motion().map(Message::SystemMotion),
            chrome::on_config_changed(&mut self.ctx, self.main, &ui),
        ])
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
        let mut resynced: Vec<String> = Vec::new();
        for event in events {
            if let HostEvent::PillarLagged { subscription } = &event {
                // Several lagged subscriptions of one owner need a single reload.
                if let Some(owner) = self.ctx.host.subscription_owner(*subscription) {
                    if resynced.contains(&owner) {
                        continue;
                    }
                    resynced.push(owner);
                }
            }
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
                self.update_restart.observe(&self.ctx.connection);
                if connected {
                    return self
                        .entity_flow
                        .actions()
                        .refresh()
                        .map(Message::EntityFacts);
                }
            }
            HostEvent::Agent(status) => self.ctx.agent = Some(status),
            HostEvent::ChangeUnconfirmed => self.ctx.unconfirmed_changes += 1,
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
}

/// Makes `task` report "pending" once before it yields anything.
///
/// iced polls a new task at once and queues a message that is ready without waking the event
/// loop: it counts on the redraw it requests from every open window. Without a window that is
/// being painted the message would wait for some unrelated event. A task that is pending on its
/// first poll is spawned on the runtime instead, whose messages do wake the loop. The step has to
/// be the outermost one, because [`Task::batch`] may absorb the pending poll of a task inside it.
fn run_through_the_event_loop(task: Task<Message>) -> Task<Message> {
    // `Task::done` is pending on its first poll.
    Task::done(()).discard().chain(task)
}

fn guidance_escape(
    event: iced::Event,
    status: event::Status,
    _window: window::Id,
) -> Option<Message> {
    crate::kit::modal::escape_pressed(&event, status).then_some(Message::Guidance(false))
}

fn entity_flow_escape(
    event: iced::Event,
    status: event::Status,
    _window: window::Id,
) -> Option<Message> {
    crate::kit::modal::escape_pressed(&event, status).then_some(Message::EntityFlowEscape)
}

fn restart_escape(
    event: iced::Event,
    status: event::Status,
    _window: window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. })
            if status == event::Status::Ignored =>
        {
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
        Message::Frame(_)
            | Message::ToastTick(_)
            | Message::GeometryChanged(_)
            | Message::MainFocus { .. }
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
mod tests;
