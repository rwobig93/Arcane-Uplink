//! Lifecycle hooks: whether the main window shows at launch and what closing it does.

use std::sync::OnceLock;

use iced::window;
use uplink_host::hostlog::HostLog;
use uplink_host::startup::{effective_close_to_tray, should_show_main_window_at_startup};

use super::ctx::AppCtx;
use crate::features::Route;

/// Argument the autostart entry launches the app with; such a launch stays in the tray.
pub const AUTOSTART_ARG: &str = "--autostart";
/// Argument naming the route a launch wants to land on (`--route <name>` or `--route=<name>`).
pub const ROUTE_ARG: &str = "--route";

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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LaunchArgs {
    pub autostart: bool,
    pub route: Option<Route>,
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
            } else if arg == ROUTE_ARG {
                parsed.route = args.next().and_then(|name| route_from_name(name.as_ref()));
            } else if let Some(name) = arg
                .strip_prefix(ROUTE_ARG)
                .and_then(|rest| rest.strip_prefix('='))
            {
                parsed.route = route_from_name(name);
            }
        }
        parsed
    }

    pub fn from_env() -> Self {
        Self::parse(std::env::args().skip(1))
    }
}

/// Stable lowercase name of a route as used on the command line and over the instance socket.
pub fn route_name(route: Route) -> &'static str {
    match route {
        Route::Overview => "overview",
        Route::Resources => "resources",
        Route::Installs => "installs",
        Route::Network => "network",
        Route::Reachability => "reachability",
        Route::Alerts => "alerts",
        Route::Events => "events",
        Route::Widgets => "widgets",
        Route::Settings => "settings",
        Route::About => "about",
    }
}

pub fn route_from_name(name: &str) -> Option<Route> {
    let name = name.trim();
    ROUTES
        .into_iter()
        .find(|route| route_name(*route).eq_ignore_ascii_case(name))
}

/// Owned state for the lifecycle hooks.
#[derive(Debug)]
pub struct StartupState {
    args: LaunchArgs,
    tray_created: bool,
    keep_widgets_open: bool,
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
            keep_widgets_open: false,
            plan: OnceLock::new(),
        }
    }

    pub fn args(&self) -> LaunchArgs {
        self.args
    }

    /// Reports whether a tray icon exists. Must be set before the main window opens: hiding at
    /// launch and close-to-tray are only honoured while the user has a way back.
    pub fn set_tray_created(&mut self, created: bool) {
        self.tray_created = created;
    }

    pub fn tray_created(&self) -> bool {
        self.tray_created
    }

    /// Reports whether any widget window is set to outlive the main window.
    pub fn set_keep_widgets_open(&mut self, keep: bool) {
        self.keep_widgets_open = keep;
    }
}

/// What to do with the main window right after it has been created hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupPlan {
    pub show_main: bool,
}

impl StartupPlan {
    /// `hidden_at_update_exit` is the already consumed relaunch flag.
    pub fn compute(args: LaunchArgs, hidden_at_update_exit: bool, tray_created: bool) -> Self {
        let stay_hidden = args.autostart || hidden_at_update_exit;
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
        let plan = StartupPlan::compute(ctx.startup.args, hidden, ctx.startup.tray_created);
        HostLog::record(format_args!(
            "startup: autostart={} hidden_at_update_exit={hidden} tray={} show_main={}",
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
    pub fn decide(
        close_to_tray_requested: bool,
        tray_created: bool,
        keep_widgets_open: bool,
    ) -> Self {
        Self::from_effective(
            effective_close_to_tray(close_to_tray_requested, tray_created),
            keep_widgets_open,
        )
    }

    /// `close_to_tray` is the already tray-aware setting.
    pub fn from_effective(close_to_tray: bool, keep_widgets_open: bool) -> Self {
        if close_to_tray || keep_widgets_open {
            Self::HideToTray
        } else {
            Self::Exit
        }
    }
}

pub fn on_close_requested(ctx: &mut AppCtx) -> CloseDecision {
    let requested = ctx
        .tray_settings
        .as_ref()
        .is_some_and(|store| store.requested());
    let decision = CloseDecision::from_effective(
        ctx.tray.effective_close_to_tray(requested),
        ctx.startup.keep_widgets_open,
    );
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
        assert_eq!(args.route, Some(Route::Alerts));
        assert_eq!(
            LaunchArgs::parse(["--route=Events"]).route,
            Some(Route::Events)
        );
        assert_eq!(
            LaunchArgs::parse(["--route=nope", "x"]),
            LaunchArgs::default()
        );
    }

    #[test]
    fn route_names_round_trip() {
        for route in ROUTES {
            assert_eq!(route_from_name(route_name(route)), Some(route));
        }
    }

    #[test]
    fn close_decision_from_effective_setting() {
        assert_eq!(
            CloseDecision::from_effective(true, false),
            CloseDecision::HideToTray
        );
        assert_eq!(
            CloseDecision::from_effective(false, false),
            CloseDecision::Exit
        );
        assert_eq!(
            CloseDecision::from_effective(false, true),
            CloseDecision::HideToTray
        );
    }

    #[test]
    fn close_without_a_created_tray_exits_even_when_requested() {
        let tray = crate::platform::tray::State::default();
        assert_eq!(
            CloseDecision::from_effective(tray.effective_close_to_tray(true), false),
            CloseDecision::Exit
        );
    }

    #[test]
    fn close_decision_never_hides_without_a_tray_or_kept_widget() {
        assert_eq!(
            CloseDecision::decide(true, true, false),
            CloseDecision::HideToTray
        );
        assert_eq!(
            CloseDecision::decide(true, false, false),
            CloseDecision::Exit
        );
        assert_eq!(
            CloseDecision::decide(false, true, false),
            CloseDecision::Exit
        );
        assert_eq!(
            CloseDecision::decide(false, false, true),
            CloseDecision::HideToTray
        );
    }
}
