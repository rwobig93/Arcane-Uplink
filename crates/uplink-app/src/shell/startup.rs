//! Lifecycle hooks: whether the main window shows at launch and what closing it does.

use std::sync::OnceLock;

use iced::window;
use uplink_host::hostlog::HostLog;
use uplink_host::startup::{effective_close_to_tray, should_show_main_window_at_startup};
use uplink_host::widgets::desktop_linux::SessionType;

use super::ctx::AppCtx;
use super::destination::Destination;
use crate::features::Route;
use crate::platform::elevation::AdminAccess;

/// Argument the autostart entry launches the app with; such a launch stays in the tray unless the
/// user asked to see the window at sign-in.
pub const AUTOSTART_ARG: &str = "--autostart";
/// Argument naming where a launch wants to land: `--route <route>[/<tab>][?<key>=<value>&...]`
/// or the `=` form.
pub const ROUTE_ARG: &str = "--route";
/// Argument naming the pid of a running instance this launch takes over from.
pub const REPLACE_PID_ARG: &str = "--replace-pid";
/// Argument that forbids this launch from relaunching itself elevated.
pub const NO_ELEVATE_ARG: &str = "--no-elevate";

const ROUTES: [Route; 10] = [
    Route::Overview,
    Route::Resources,
    Route::Installs,
    Route::Network,
    Route::Reachability,
    Route::Alerts,
    Route::Events,
    Route::Widgets,
    Route::Settings,
    Route::About,
];

/// What the command line asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchArgs {
    pub autostart: bool,
    pub route: Option<Destination>,
    /// The instance to take over from instead of forwarding to it.
    pub replace_pid: Option<u32>,
    pub no_elevate: bool,
}

impl LaunchArgs {
    /// Parses arguments excluding the program name. Unknown arguments are ignored.
    pub fn parse<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut parsed = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let arg = arg.as_ref();
            if arg == AUTOSTART_ARG {
                parsed.autostart = true;
            } else if arg == NO_ELEVATE_ARG {
                parsed.no_elevate = true;
            } else if let Some(value) = option_value(arg, ROUTE_ARG, &mut args) {
                parsed.route = value.as_deref().and_then(Destination::parse);
            } else if let Some(value) = option_value(arg, REPLACE_PID_ARG, &mut args) {
                parsed.replace_pid = value
                    .and_then(|pid| pid.trim().parse().ok())
                    .filter(|pid| *pid != 0);
            }
        }
        parsed
    }

    /// Arguments for an elevated relaunch that takes over from the process `replace_pid`.
    pub fn handover(route: Option<Destination>, replace_pid: u32) -> Self {
        Self {
            route,
            replace_pid: Some(replace_pid),
            no_elevate: true,
            ..Self::default()
        }
    }

    /// This launch repeated as an elevated relaunch that takes over from the process
    /// `replace_pid`, keeping its route and autostart.
    pub fn handing_over(self, replace_pid: u32) -> Self {
        Self {
            replace_pid: Some(replace_pid),
            no_elevate: true,
            ..self
        }
    }

    /// The command line that parses back to these arguments.
    pub fn to_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.autostart {
            args.push(AUTOSTART_ARG.to_owned());
        }
        if let Some(route) = &self.route {
            args.extend([ROUTE_ARG.to_owned(), route.encode()]);
        }
        if let Some(pid) = self.replace_pid {
            args.extend([REPLACE_PID_ARG.to_owned(), pid.to_string()]);
        }
        if self.no_elevate {
            args.push(NO_ELEVATE_ARG.to_owned());
        }
        args
    }

    pub fn from_env() -> Self {
        Self::parse(std::env::args().skip(1))
    }
}

/// The value of `arg` when it is the option `name`, given as `name <value>` or `name=<value>`;
/// the inner `None` is a trailing option without a value.
fn option_value<S: AsRef<str>>(
    arg: &str,
    name: &str,
    rest: &mut impl Iterator<Item = S>,
) -> Option<Option<String>> {
    if arg == name {
        return Some(rest.next().map(|value| value.as_ref().to_owned()));
    }
    arg.strip_prefix(name)
        .and_then(|tail| tail.strip_prefix('='))
        .map(|value| Some(value.to_owned()))
}

/// Stable lowercase name of a route as used on the command line and over the instance socket.
pub fn route_name(route: Route) -> &'static str {
    match route {
        Route::Overview => "overview",
        Route::Resources => "resources",
        Route::Installs => "software",
        Route::Network => "network",
        Route::Reachability => "reachability",
        Route::Alerts => "alerts",
        Route::Events => "events",
        Route::Widgets => "widgets",
        Route::Settings => "settings",
        Route::About => "about",
    }
}

/// Former route names that still select a route.
const ROUTE_ALIASES: &[(&str, Route)] = &[("installs", Route::Installs)];

pub fn route_from_name(name: &str) -> Option<Route> {
    let name = name.trim();
    ROUTES
        .into_iter()
        .find(|route| route_name(*route).eq_ignore_ascii_case(name))
        .or_else(|| {
            ROUTE_ALIASES
                .iter()
                .find(|(alias, _)| alias.eq_ignore_ascii_case(name))
                .map(|(_, route)| *route)
        })
}

/// Whether failure toasts may offer an elevated relaunch: only to an unelevated Windows
/// administrator, who consents as themselves (an elevated process's denials are real refusals,
/// and a standard user would start the app as another account), and never from a launch told
/// not to elevate.
pub fn can_request_elevation(admin: AdminAccess, args: &LaunchArgs) -> bool {
    admin == AdminAccess::Administrator && !args.no_elevate
}

/// Whether this launch relaunches itself elevated as it starts: the "always run as administrator"
/// setting is on, the user is an administrator who can consent as themselves, and
/// [`can_request_elevation`] holds. A standard user is never prompted: a setting left on from
/// before would otherwise ask for another account's credentials on every start.
pub fn elevate_at_start(
    run_elevated: bool,
    admin: AdminAccess,
    can_request_elevation: bool,
) -> bool {
    run_elevated && admin == AdminAccess::Administrator && can_request_elevation
}

/// Owned state for the lifecycle hooks.
#[derive(Debug)]
pub struct StartupState {
    args: LaunchArgs,
    tray_created: bool,
    plan: OnceLock<StartupPlan>,
}

impl Default for StartupState {
    fn default() -> Self {
        Self::with_args(LaunchArgs::from_env())
    }
}

impl StartupState {
    pub fn with_args(args: LaunchArgs) -> Self {
        Self {
            args,
            tray_created: false,
            plan: OnceLock::new(),
        }
    }

    pub fn args(&self) -> &LaunchArgs {
        &self.args
    }

    /// Reports whether a tray icon exists. Must be set before the main window opens: hiding at
    /// launch and close-to-tray are only honoured while the user has a way back.
    pub fn set_tray_created(&mut self, created: bool) {
        self.tray_created = created;
    }

    pub fn tray_created(&self) -> bool {
        self.tray_created
    }
}

/// What to do with the main window right after it has been created hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupPlan {
    pub show_main: bool,
}

impl StartupPlan {
    /// `hidden_at_update_exit` is the already consumed relaunch flag.
    pub fn compute(
        args: LaunchArgs,
        show_window_at_sign_in: bool,
        hidden_at_update_exit: bool,
        tray_created: bool,
    ) -> Self {
        let stay_hidden = (args.autostart && !show_window_at_sign_in) || hidden_at_update_exit;
        Self {
            show_main: should_show_main_window_at_startup(stay_hidden, tray_created),
        }
    }

    /// The main window is always created hidden so nothing paints before the plan has been
    /// applied; the boot path reveals it when [`StartupPlan::show_main`] says so.
    pub fn main_window(mut settings: window::Settings) -> window::Settings {
        settings.visible = false;
        settings
    }
}

/// Decided once, on the first call: it consumes the persisted relaunch flag.
pub fn plan(ctx: &AppCtx) -> StartupPlan {
    *ctx.startup.plan.get_or_init(|| {
        let hidden = ctx
            .tray_settings
            .as_ref()
            .is_some_and(|store| store.take_hidden_at_update_exit());
        let show_at_sign_in = ctx.ui.show_window_at_sign_in;
        let plan = StartupPlan::compute(
            ctx.startup.args.clone(),
            show_at_sign_in,
            hidden,
            ctx.startup.tray_created,
        );
        HostLog::record(format_args!(
            "startup: autostart={} show_window_at_sign_in={show_at_sign_in} \
             hidden_at_update_exit={hidden} tray={} show_main={}",
            ctx.startup.args.autostart, ctx.startup.tray_created, plan.show_main
        ));
        plan
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    /// Flush state and exit the process.
    Exit,
    /// Keep running with the main window hidden.
    HideToTray,
}

impl CloseDecision {
    pub fn decide(close_to_tray_requested: bool, tray_created: bool) -> Self {
        Self::from_effective(effective_close_to_tray(
            close_to_tray_requested,
            tray_created,
        ))
    }

    /// `close_to_tray` is the already tray-aware setting.
    pub fn from_effective(close_to_tray: bool) -> Self {
        if close_to_tray {
            Self::HideToTray
        } else {
            Self::Exit
        }
    }
}

/// How the main window leaves the screen when it is hidden to the tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HideStrategy {
    /// Keep the window and set its mode to hidden.
    SetHidden,
    /// Close the window and open a new one when it is shown again. Wayland compositors give a
    /// client no way to unmap a toplevel, so a hidden-mode request leaves the window on screen.
    /// Nor can a window be created hidden there, so a hidden start creates none.
    CloseWindow,
}

impl HideStrategy {
    pub fn for_session(os_is_linux: bool, wayland: bool) -> Self {
        if os_is_linux && wayland {
            Self::CloseWindow
        } else {
            Self::SetHidden
        }
    }

    pub fn current() -> Self {
        Self::for_session(
            cfg!(target_os = "linux"),
            SessionType::detect() == SessionType::Wayland,
        )
    }

    /// Whether the main window can be created without appearing, so the startup plan may be
    /// applied once it is open.
    pub fn creates_hidden_window(self) -> bool {
        match self {
            Self::SetHidden => true,
            Self::CloseWindow => false,
        }
    }
}

pub fn on_close_requested(ctx: &mut AppCtx) -> CloseDecision {
    let requested = ctx
        .tray_settings
        .as_ref()
        .is_some_and(|store| store.requested());
    let decision = CloseDecision::from_effective(ctx.tray.effective_close_to_tray(requested));
    HostLog::record(format_args!(
        "close: main window close requested -> {decision:?}"
    ));
    decision
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_autostart_and_route_forms() {
        let args = LaunchArgs::parse(["--autostart", "--route", "alerts"]);
        assert!(args.autostart);
        assert_eq!(args.route, Some(Route::Alerts.into()));
        assert_eq!(
            LaunchArgs::parse(["--route=Events"]).route,
            Some(Route::Events.into())
        );
        assert_eq!(
            LaunchArgs::parse(["--route=nope", "x"]),
            LaunchArgs::default()
        );
    }

    #[test]
    fn parses_replace_pid_and_no_elevate() {
        let args = LaunchArgs::parse(["--replace-pid", "4242", "--no-elevate"]);
        assert_eq!(args.replace_pid, Some(4242));
        assert!(args.no_elevate);
        assert_eq!(
            LaunchArgs::parse(["--replace-pid=17"]).replace_pid,
            Some(17)
        );
        for bad in [
            &["--replace-pid", "abc"][..],
            &["--replace-pid=0"],
            &["--replace-pid=-3"],
            &["--replace-pid"],
        ] {
            assert_eq!(LaunchArgs::parse(bad), LaunchArgs::default(), "{bad:?}");
        }
        assert!(!LaunchArgs::parse(["--route", "alerts"]).no_elevate);
    }

    #[test]
    fn handover_args_round_trip_through_the_parser() {
        let handover = LaunchArgs::handover(Some(Route::Settings.into()), 1234);
        assert_eq!(
            handover.to_args(),
            [
                "--route",
                "settings",
                "--replace-pid",
                "1234",
                "--no-elevate"
            ]
        );
        assert_eq!(LaunchArgs::parse(handover.to_args()), handover);
        let autostart = LaunchArgs {
            autostart: true,
            ..LaunchArgs::handover(None, 7)
        };
        assert_eq!(LaunchArgs::parse(autostart.to_args()), autostart);
        assert!(LaunchArgs::default().to_args().is_empty());
    }

    #[test]
    fn elevation_is_offered_only_to_an_unelevated_administrator() {
        let normal = LaunchArgs::default();
        assert!(can_request_elevation(AdminAccess::Administrator, &normal));
        assert!(
            !can_request_elevation(AdminAccess::Elevated, &normal),
            "already elevated"
        );
        assert!(
            !can_request_elevation(AdminAccess::Standard, &normal),
            "a standard user would elevate as another account"
        );
        assert!(
            !can_request_elevation(AdminAccess::Unsupported, &normal),
            "off Windows"
        );
        let no_elevate = LaunchArgs::handover(None, 7);
        assert!(!can_request_elevation(
            AdminAccess::Administrator,
            &no_elevate
        ));
    }

    #[test]
    fn the_run_elevated_setting_relaunches_only_an_unelevated_launch_allowed_to_elevate() {
        let at_start = |on, admin, args: LaunchArgs| {
            elevate_at_start(on, admin, can_request_elevation(admin, &args))
        };
        let normal = LaunchArgs::default();
        assert!(at_start(true, AdminAccess::Administrator, normal.clone()));
        assert!(
            !at_start(false, AdminAccess::Administrator, normal.clone()),
            "setting off"
        );
        assert!(
            !at_start(true, AdminAccess::Elevated, normal.clone()),
            "already elevated"
        );
        assert!(
            !at_start(
                true,
                AdminAccess::Administrator,
                LaunchArgs::handover(None, 7)
            ),
            "--no-elevate"
        );
        assert!(
            !at_start(true, AdminAccess::Unsupported, normal.clone()),
            "off Windows"
        );
        for access in [AdminAccess::Standard, AdminAccess::Elevated] {
            assert!(!elevate_at_start(true, access, true), "{access:?}");
        }
    }

    #[test]
    fn a_start_up_handover_keeps_the_launch_route_and_autostart() {
        let launch = LaunchArgs {
            autostart: true,
            route: Some(Route::Alerts.into()),
            ..LaunchArgs::default()
        };
        let handover = launch.clone().handing_over(99);
        assert_eq!(
            handover,
            LaunchArgs {
                replace_pid: Some(99),
                no_elevate: true,
                ..launch
            }
        );
        assert_eq!(LaunchArgs::parse(handover.to_args()), handover);
        assert_eq!(
            LaunchArgs::default().handing_over(5),
            LaunchArgs::handover(None, 5)
        );
    }

    #[test]
    fn route_arguments_carry_an_optional_tab() {
        let route = |args: &[&str]| LaunchArgs::parse(args.iter().copied()).route;
        let settings = route(&["--route", "settings/appearance"]).unwrap();
        assert_eq!(
            (settings.route, settings.tab),
            (Route::Settings, Some("appearance"))
        );
        let events = route(&["--route", "events/types"]).unwrap();
        assert_eq!((events.route, events.tab), (Route::Events, Some("types")));
        assert_eq!(route(&["--route", "network"]), Some(Route::Network.into()));
        assert_eq!(
            route(&["--route", "settings/nope"]),
            Some(Route::Settings.into())
        );
        assert_eq!(route(&["--route", "nope/os"]), None);
        let os = route(&["--route=settings/os"]).unwrap();
        assert_eq!((os.route, os.tab), (Route::Settings, Some("os")));
    }

    #[test]
    fn a_route_with_a_tab_round_trips_through_the_command_line() {
        let launch = LaunchArgs::handover(Destination::parse("events/types"), 9);
        assert_eq!(launch.to_args()[..2], ["--route", "events/types"]);
        assert_eq!(LaunchArgs::parse(launch.to_args()), launch);
    }

    #[test]
    fn route_names_round_trip() {
        for route in ROUTES {
            assert_eq!(route_from_name(route_name(route)), Some(route));
            assert_eq!(
                route_from_name(&route_name(route).to_uppercase()),
                Some(route)
            );
        }
    }

    #[test]
    fn installs_is_accepted_as_an_alias_for_software() {
        assert_eq!(route_name(Route::Installs), "software");
        assert_eq!(route_from_name("installs"), Some(Route::Installs));
        assert_eq!(route_from_name(" Installs "), Some(Route::Installs));
        assert_eq!(route_from_name("Software"), Some(Route::Installs));
    }

    #[test]
    fn close_decision_from_effective_setting() {
        assert_eq!(
            CloseDecision::from_effective(true),
            CloseDecision::HideToTray
        );
        assert_eq!(CloseDecision::from_effective(false), CloseDecision::Exit);
    }

    #[test]
    fn only_a_wayland_session_on_linux_closes_the_window_to_hide_it() {
        assert_eq!(
            HideStrategy::for_session(true, true),
            HideStrategy::CloseWindow
        );
        assert_eq!(
            HideStrategy::for_session(true, false),
            HideStrategy::SetHidden,
            "X11"
        );
        assert_eq!(
            HideStrategy::for_session(false, true),
            HideStrategy::SetHidden,
            "not Linux"
        );
        assert_eq!(
            HideStrategy::for_session(false, false),
            HideStrategy::SetHidden
        );
    }

    #[test]
    fn only_a_wayland_session_on_linux_cannot_create_the_window_hidden() {
        for (linux, wayland, hidden) in [
            (true, true, false),
            (true, false, true),
            (false, true, true),
            (false, false, true),
        ] {
            let strategy = HideStrategy::for_session(linux, wayland);
            assert_eq!(
                strategy.creates_hidden_window(),
                hidden,
                "linux={linux} wayland={wayland}"
            );
        }
    }

    #[test]
    fn close_without_a_created_tray_exits_even_when_requested() {
        let tray = crate::platform::tray::State::default();
        assert_eq!(
            CloseDecision::from_effective(tray.effective_close_to_tray(true)),
            CloseDecision::Exit
        );
    }

    #[test]
    fn close_decision_hides_only_when_close_to_tray_is_on_and_a_tray_exists() {
        assert_eq!(CloseDecision::decide(true, true), CloseDecision::HideToTray);
        assert_eq!(CloseDecision::decide(true, false), CloseDecision::Exit);
        assert_eq!(CloseDecision::decide(false, true), CloseDecision::Exit);
        assert_eq!(CloseDecision::decide(false, false), CloseDecision::Exit);
    }
}
