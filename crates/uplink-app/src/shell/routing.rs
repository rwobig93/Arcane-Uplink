//! Route bookkeeping shared by the sidebar, tray and notifications.

use crate::config::ClickTarget;
use crate::features::Route;
use crate::kit::icon::Icon;

/// Sidebar order.
pub const ROUTES: [Route; 10] = [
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

pub fn label(route: Route) -> &'static str {
    match route {
        Route::Overview => "Overview",
        Route::Resources => "Resources",
        Route::Installs => "Installs",
        Route::Network => "Network",
        Route::Reachability => "Reachability",
        Route::Alerts => "Alerts",
        Route::Events => "Events",
        Route::Widgets => "Widgets",
        Route::Settings => "Settings",
        Route::About => "About",
    }
}

pub fn icon(route: Route) -> Icon {
    match route {
        Route::Overview => Icon::LayoutDashboard,
        Route::Resources => Icon::Cpu,
        Route::Installs => Icon::Package,
        Route::Network => Icon::Network,
        Route::Reachability => Icon::Radar,
        Route::Alerts => Icon::Bell,
        Route::Events => Icon::History,
        Route::Widgets => Icon::LayoutGrid,
        Route::Settings => Icon::Settings,
        Route::About => Icon::Info,
    }
}

pub fn index(route: Route) -> usize {
    ROUTES.iter().position(|r| *r == route).unwrap_or(0)
}

/// Where a tray or notification click lands. `LastView` resolves to the route on screen.
pub fn click_route(target: ClickTarget, current: Route) -> Route {
    match target {
        ClickTarget::Events => Route::Events,
        ClickTarget::Overview => Route::Overview,
        ClickTarget::Alerts => Route::Alerts,
        ClickTarget::LastView => current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_route_is_listed_once() {
        for (i, route) in ROUTES.iter().enumerate() {
            assert_eq!(index(*route), i);
        }
    }

    #[test]
    fn click_targets_resolve() {
        assert_eq!(
            click_route(ClickTarget::Events, Route::About),
            Route::Events
        );
        assert_eq!(
            click_route(ClickTarget::Overview, Route::About),
            Route::Overview
        );
        assert_eq!(
            click_route(ClickTarget::Alerts, Route::About),
            Route::Alerts
        );
        assert_eq!(
            click_route(ClickTarget::LastView, Route::Network),
            Route::Network
        );
    }
}
