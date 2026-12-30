//! Contexts handed to features.
//!
//! [`AppCtx`] is the mutable side available to `update` and `subscription`; [`ViewCtx`] is a
//! cheap read-only borrow built for each `view` call. Features never touch windows or the
//! config file directly: they queue effects here and the shell applies them after the update.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

use iced::{window, Size, Task};
use tokio::runtime::Handle;
use uplink_host::ipc::HostHandle;
use uplink_host::paths;
use uplink_host::tray_settings::TraySettingsStore;
use uplink_host::widgets::WidgetFeedHub;
use uplink_proto::agent::AgentStatus;
use uplink_proto::client::ConnectionStatus;

use super::chrome::ChromeState;
use super::degraded::DegradedMode;
use super::destination::Destination;
use super::events_feed::EventsFeed;
use super::scope::RouteScope;
use super::startup::StartupState;
use super::theming::ThemeSource;
use crate::client::Failure;
use crate::config::{ConfigChanged, ConfigHandle, ConfigStore, ReducedMotion, UiConfig};
use crate::features::network::SharedLiveFeed;
use crate::features::Route;
use crate::kit::toast::{ToastActionKind, ToastHost, ToastOptions};
use crate::motion::{system_prefers_reduced_motion, MotionClock, MotionPreference};
use crate::platform::{notifications, single_instance, tray};
use crate::scale::AppScale;
use crate::theme::{Palette, ThemeRuntime};
use crate::widgets::WidgetsHandle;

/// Footer and badge content the sidebar renders for features that own the data.
#[derive(Debug, Clone, Default)]
pub struct SidebarSlots {
    /// Unread event count shown on the Events entry (0 hides the badge).
    pub events_unread: u32,
    /// One-line update status for the sidebar footer; `None` hides it.
    pub update_label: Option<String>,
}

/// The main window's size, shared with whatever observes window events. Degenerate sizes (a
/// minimised window) are never stored.
#[derive(Debug, Clone, Default)]
pub struct WindowSize(Arc<(AtomicU32, AtomicU32)>);

impl WindowSize {
    pub fn new(size: Size) -> Self {
        let shared = Self::default();
        shared.set(size);
        shared
    }

    /// Records `size`; sizes under one pixel are ignored.
    pub fn set(&self, size: Size) {
        if size.width >= 1.0 && size.height >= 1.0 {
            self.0 .0.store(size.width.to_bits(), Ordering::Relaxed);
            self.0 .1.store(size.height.to_bits(), Ordering::Relaxed);
        }
    }

    /// The last known size, or `None` before the first one.
    pub fn get(&self) -> Option<Size> {
        let size = Size::new(
            f32::from_bits(self.0 .0.load(Ordering::Relaxed)),
            f32::from_bits(self.0 .1.load(Ordering::Relaxed)),
        );
        (size.width >= 1.0 && size.height >= 1.0).then_some(size)
    }
}

/// The `transparent` flag every widget and popup window is created with.
///
/// iced_wgpu reuses the first surface's composite alpha mode for every later surface, so on X11
/// (XWayland included) with Vulkan an opaque window after a transparent main window panics in
/// `Surface::configure`. There the flags must match the main window's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SecondaryTransparency(bool);

impl SecondaryTransparency {
    pub fn new(x11: bool, main_transparent: bool) -> Self {
        Self(x11 && main_transparent)
    }

    pub fn for_session(main_transparent: bool) -> Self {
        #[cfg(target_os = "linux")]
        // The rule winit picks its backend by; the session type can say Wayland for an app that was
        // started without a Wayland display.
        let x11 = !["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
            .iter()
            .any(|name| std::env::var(name).is_ok_and(|value| !value.is_empty()));
        #[cfg(not(target_os = "linux"))]
        let x11 = false;
        Self::new(x11, main_transparent)
    }

    pub fn apply(self, settings: &mut window::Settings) {
        settings.transparent = self.0;
    }
}

pub struct AppCtx {
    pub host: Arc<HostHandle>,
    pub runtime: Handle,
    /// Persisted configuration. Change it through [`AppCtx::update_config`] so the shell reacts.
    pub config: ConfigHandle,
    /// Latest configuration, kept in sync with `config`.
    pub ui: UiConfig,
    pub theme: ThemeRuntime,
    pub clock: MotionClock,
    pub connection: ConnectionStatus,
    /// Counts changes that the service never answered. Part of the key of every subscription that
    /// reloads a screen, so each count makes the shown screen read its state again.
    pub unconfirmed_changes: u64,
    pub agent: Option<AgentStatus>,
    /// Whether pillar calls are currently served by the agent rather than the in-process fallback.
    pub pillars_via_agent: bool,
    pub route: Route,
    pub toasts: ToastHost,
    pub sidebar: SidebarSlots,
    /// Ids of the shared events subscriptions.
    pub events_feed: EventsFeed,
    /// Widget feed shared by every widget window; the shell routes its pillar events.
    pub feed_hub: Arc<WidgetFeedHub>,
    /// The Network screen's live feed, which the network map widgets read.
    pub network_live: SharedLiveFeed,
    /// Network map widget windows showing; while any does, the live network topic stays open.
    pub network_map_widgets: usize,
    /// Widget manager (config, modes, visibility); the Widgets page manages widgets through it.
    pub widgets: WidgetsHandle,
    pub tray_settings: Option<Arc<TraySettingsStore>>,
    pub main_visible: bool,
    /// Size of the main window, kept current by the effects host.
    pub window_size: WindowSize,
    /// The interface scale in use: the saved one, or a smaller one the screen has room for.
    pub app_scale: AppScale,
    /// The work area of the monitor the main window is on, in points; `None` until measured.
    pub screen: Option<Size>,
    /// Fixed once the main window's settings are built.
    pub secondary_transparency: SecondaryTransparency,
    pub startup: StartupState,
    pub chrome: ChromeState,
    pub tray: tray::State,
    pub notifications: notifications::State,
    pub single_instance: single_instance::State,
    /// Whether the process can relaunch itself elevated; failure toasts then offer it.
    pub can_request_elevation: bool,
    /// When the service restart in progress was acknowledged; the shell banner reads it.
    pub service_restart_since: Option<Instant>,
    /// An entity action dialog is open; no second one opens until it closes.
    pub entity_flow_open: bool,
    /// The last answer of the operating system about reduced motion.
    system_reduced_motion: Option<bool>,
    /// Asks the operating system; it starts a process or waits for the desktop on Linux.
    motion_query: fn() -> Option<bool>,
    pending_config: Option<ConfigChanged>,
    pending_route: Option<Route>,
    pending_tab: Option<Destination>,
    pending_scope: Option<RouteScope>,
    pending_entity_menu: Option<super::entity_menu::EntityMenuRequest>,
}

impl AppCtx {
    /// Builds the context around an already started host. Must run inside the tokio runtime.
    pub fn new(
        host: Arc<HostHandle>,
        runtime: Handle,
        config: ConfigHandle,
        themes: &ThemeSource,
    ) -> Self {
        let ui = config.get();
        let now = Instant::now();
        let mut clock = MotionClock::new(now, false);
        let mut theme = ThemeRuntime::new(themes.registry(), &ui.theme_id, now);
        // Windows answers at once; elsewhere the answer follows from `read_system_motion`.
        let system_reduced_motion = if cfg!(windows) {
            system_prefers_reduced_motion()
        } else {
            None
        };
        apply_motion(&ui, system_reduced_motion, &mut clock, &mut theme);
        let feed_hub = Arc::new(WidgetFeedHub::new(host.clone(), runtime.clone()));
        let widgets = WidgetsHandle::new(paths::app_config_dir(), Arc::clone(&feed_hub));
        let tray_settings =
            paths::app_config_dir().map(|dir| Arc::new(TraySettingsStore::in_dir(&dir)));
        let app_scale = AppScale::nearest(f64::from(ui.interface_scale));
        let window_size = ui.main_window().map_or_else(WindowSize::default, |g| {
            WindowSize::new(app_scale.to_content(Size::new(g.width, g.height)))
        });
        Self {
            connection: host.connection_status(),
            unconfirmed_changes: 0,
            host,
            runtime,
            config,
            ui,
            theme,
            clock,
            agent: None,
            pillars_via_agent: false,
            route: Route::default(),
            toasts: ToastHost::new(),
            sidebar: SidebarSlots::default(),
            events_feed: EventsFeed::default(),
            feed_hub,
            network_live: SharedLiveFeed::default(),
            network_map_widgets: 0,
            widgets,
            tray_settings,
            main_visible: false,
            window_size,
            app_scale,
            screen: None,
            secondary_transparency: SecondaryTransparency::default(),
            startup: StartupState::default(),
            chrome: ChromeState::default(),
            tray: tray::State::default(),
            notifications: notifications::State::default(),
            single_instance: single_instance::State::default(),
            can_request_elevation: false,
            service_restart_since: None,
            entity_flow_open: false,
            system_reduced_motion,
            motion_query: system_prefers_reduced_motion,
            pending_config: None,
            pending_route: None,
            pending_tab: None,
            pending_scope: None,
            pending_entity_menu: None,
        }
    }

    /// A context that talks to no real agent and keeps its configuration in a scratch
    /// directory; for feature tests. Must run inside a tokio runtime.
    pub fn detached(runtime: Handle) -> Self {
        let _guard = runtime.enter();
        let bridge = super::bridge::HostBridge::new();
        let host = Arc::new(HostHandle::start(bridge.events));
        // Per context: a shared directory lets one test's persisted settings preset another's.
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "uplink-app-detached-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // An earlier run can have had the same process id.
        let _ = std::fs::remove_dir_all(&dir);
        let config = ConfigHandle::with_store(
            ConfigStore::new(dir.join(crate::config::FILE_NAME)),
            std::time::Duration::from_millis(50),
        );
        let mut ctx = Self::new(host, runtime, config, &ThemeSource::detached());
        ctx.widgets = WidgetsHandle::new(Some(dir), Arc::clone(&ctx.feed_hub));
        ctx
    }

    /// Builds lookup and search links from the providers chosen in Settings.
    pub fn url_builder(&self) -> uplink_host::shell_actions::UrlBuilder {
        uplink_host::shell_actions::UrlBuilder::new(&self.ui.lookup_providers)
    }

    /// Applies a configuration change and queues the shell's reaction to it.
    pub fn update_config(&mut self, change: impl FnOnce(&mut UiConfig)) {
        if let Some(changed) = self.config.update(change) {
            self.ui = (*changed.0).clone();
            self.pending_config = Some(changed);
        }
    }

    /// Persists UI state under `key`; a value equal to `default` removes the key.
    pub fn set_ui_state<T: serde::Serialize>(&mut self, key: &str, value: T, default: T) {
        self.update_config(|c| c.set_ui_state_or(key, value, default));
    }

    /// Asks the shell to show `route`.
    pub fn navigate(&mut self, route: Route) {
        self.pending_route = Some(route);
        self.pending_tab = None;
        self.pending_scope = None;
    }

    /// Asks the shell to show `destination`, selecting its tab when it names one.
    pub fn navigate_destination(&mut self, destination: Destination) {
        self.navigate(destination.route);
        self.pending_tab = Some(destination);
    }

    /// Asks the shell to show `route` and hand `scope` to the screen that owns it.
    pub fn navigate_scoped(&mut self, route: Route, scope: RouteScope) {
        self.navigate(route);
        self.pending_scope = Some(scope);
    }

    pub fn toast(&mut self, options: ToastOptions) -> u64 {
        self.toasts.push(options, &self.clock)
    }

    /// Shows `failure` as an error toast titled `title`, with a "Run as administrator" action
    /// when elevation would fix it and this process can request it.
    pub fn toast_failure(&mut self, title: &str, failure: &Failure) -> u64 {
        let options = failure_toast(title, failure, self.can_request_elevation);
        self.toast(options)
    }

    pub fn degraded(&self) -> DegradedMode {
        DegradedMode::derive(&self.connection)
    }

    pub fn palette(&self) -> Palette {
        self.theme.palette(self.clock.now())
    }

    pub fn take_config_change(&mut self) -> Option<ConfigChanged> {
        self.pending_config.take()
    }

    pub fn take_route_request(&mut self) -> Option<Route> {
        self.pending_route.take()
    }

    pub fn take_tab_request(&mut self) -> Option<Destination> {
        self.pending_tab.take()
    }

    pub fn take_scope_request(&mut self) -> Option<RouteScope> {
        self.pending_scope.take()
    }

    /// Asks the shell to open the context menu of an entity.
    pub fn request_entity_menu(&mut self, request: super::entity_menu::EntityMenuRequest) {
        self.pending_entity_menu = Some(request);
    }

    pub fn take_entity_menu_request(&mut self) -> Option<super::entity_menu::EntityMenuRequest> {
        self.pending_entity_menu.take()
    }

    /// Re-resolves reduced motion from the setting and the last known OS preference.
    pub fn refresh_motion(&mut self) {
        apply_motion(
            &self.ui,
            self.system_reduced_motion,
            &mut self.clock,
            &mut self.theme,
        );
    }

    /// Reads the OS preference off the UI thread; hand the answer to
    /// [`AppCtx::set_system_motion`].
    pub fn read_system_motion(&self) -> Task<Option<bool>> {
        let query = self.motion_query;
        Task::perform(
            async move { tokio::task::spawn_blocking(query).await.ok().flatten() },
            std::convert::identity,
        )
    }

    pub fn set_system_motion(&mut self, reduced: Option<bool>) {
        self.system_reduced_motion = reduced;
        self.refresh_motion();
    }
}

fn apply_motion(
    ui: &UiConfig,
    system_reduced: Option<bool>,
    clock: &mut MotionClock,
    theme: &mut ThemeRuntime,
) {
    let preference = match ui.reduced_motion {
        ReducedMotion::Auto => MotionPreference::Auto,
        ReducedMotion::Reduce => MotionPreference::Reduce,
        ReducedMotion::Full => MotionPreference::Full,
    };
    let reduced = preference.resolve(system_reduced);
    clock.set_reduced(reduced);
    theme.set_reduced_motion(reduced);
}

/// Read-only snapshot for one `view` call.
pub struct ViewCtx<'a> {
    pub palette: Palette,
    pub clock: &'a MotionClock,
    pub config: &'a UiConfig,
    pub connection: &'a ConnectionStatus,
    pub agent: Option<&'a AgentStatus>,
    pub route: Route,
    pub degraded: DegradedMode,
    pub sidebar: &'a SidebarSlots,
    pub service_restarting: bool,
    /// Main window size, when known.
    pub window_size: Option<Size>,
    pub app_scale: AppScale,
    /// See [`AppCtx::screen`].
    pub screen: Option<Size>,
}

impl<'a> ViewCtx<'a> {
    pub fn new(ctx: &'a AppCtx) -> Self {
        Self {
            palette: ctx.palette(),
            clock: &ctx.clock,
            config: &ctx.ui,
            connection: &ctx.connection,
            agent: ctx.agent.as_ref(),
            route: ctx.route,
            degraded: ctx.degraded(),
            sidebar: &ctx.sidebar,
            service_restarting: ctx.service_restart_since.is_some(),
            window_size: ctx.window_size.get(),
            app_scale: ctx.app_scale,
            screen: ctx.screen,
        }
    }
}

impl std::fmt::Debug for AppCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppCtx")
            .field("route", &self.route)
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

fn failure_toast(title: &str, failure: &Failure, can_request_elevation: bool) -> ToastOptions {
    // The title of a caller says that the change failed, which nobody knows here.
    if *failure == Failure::Unconfirmed {
        return ToastOptions::warning(failure.message()).title("Change not confirmed");
    }
    let options = ToastOptions::error(failure.message()).title(title);
    if failure.requires_elevation() && can_request_elevation {
        options.action("Run as administrator", ToastActionKind::RunAsAdministrator)
    } else {
        options
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failures() -> [Failure; 4] {
        [
            Failure::Denied,
            Failure::NotConnected,
            Failure::Failed("io".into()),
            Failure::rejected("BadRequest", "Port must be 1024-65535."),
        ]
    }

    #[test]
    fn window_size_is_unknown_until_set_and_ignores_minimised_sizes() {
        let shared = WindowSize::default();
        assert_eq!(shared.get(), None);
        shared.set(Size::new(1000.0, 700.0));
        assert_eq!(shared.get(), Some(Size::new(1000.0, 700.0)));
        shared.set(Size::ZERO);
        assert_eq!(shared.clone().get(), Some(Size::new(1000.0, 700.0)));
    }

    #[test]
    fn a_denial_offers_elevation_when_the_process_can_request_it() {
        let options = failure_toast("Could not save", &Failure::Denied, true);
        let action = options.action.expect("action");
        assert_eq!(action.label, "Run as administrator");
        assert_eq!(action.kind, ToastActionKind::RunAsAdministrator);
        assert_ne!(options.duration, None);
        assert_eq!(options.title.as_deref(), Some("Could not save"));
        assert_eq!(options.message, Failure::Denied.message());
    }

    #[test]
    fn a_denial_with_a_reason_offers_elevation_too() {
        let failure = Failure::DeniedBecause("turning it off needs an administrator".into());
        let options = failure_toast("Could not save", &failure, true);
        let action = options.action.expect("action");
        assert_eq!(action.kind, ToastActionKind::RunAsAdministrator);
        assert_eq!(options.message, failure.message());
        assert_eq!(failure_toast("t", &failure, false).action, None);
    }

    #[test]
    fn a_denial_has_no_action_when_elevation_is_unavailable() {
        assert_eq!(failure_toast("t", &Failure::Denied, false).action, None);
    }

    #[test]
    fn other_failures_never_have_an_action() {
        for failure in failures().iter().filter(|f| !f.is_denied()) {
            assert_eq!(
                failure_toast("t", failure, true).action,
                None,
                "{failure:?}"
            );
        }
    }

    #[test]
    fn an_unconfirmed_change_is_not_called_a_failure() {
        let options = failure_toast("Could not save", &Failure::Unconfirmed, true);
        assert_eq!(options.kind, ToastOptions::warning("").kind);
        assert_eq!(options.title.as_deref(), Some("Change not confirmed"));
        assert!(options.message.contains("may or may not have been made"));
        assert!(options.action.is_none());
    }

    #[test]
    fn a_slow_motion_query_does_not_hold_up_an_update() {
        fn slow() -> Option<bool> {
            std::thread::sleep(std::time::Duration::from_secs(2));
            Some(true)
        }
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        ctx.motion_query = slow;
        ctx.system_reduced_motion = None;

        let started = Instant::now();
        ctx.update_config(|c| c.reduced_motion = ReducedMotion::Auto);
        ctx.refresh_motion();
        let read = ctx.read_system_motion();
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(!ctx.clock.reduced());

        let actions = runtime.block_on(async {
            use iced::futures::StreamExt;
            iced_runtime::task::into_stream(read)
                .expect("a task")
                .collect::<Vec<_>>()
                .await
        });
        for action in actions {
            if let iced_runtime::Action::Output(reduced) = action {
                ctx.set_system_motion(reduced);
            }
        }
        assert!(ctx.clock.reduced());
    }

    #[test]
    fn failure_toasts_are_errors() {
        for failure in failures() {
            for can in [false, true] {
                let options = failure_toast("t", &failure, can);
                assert_eq!(options.kind, ToastOptions::error("").kind);
            }
        }
    }
}
