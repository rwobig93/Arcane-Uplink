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
        Route::Installs => "Software",
        Route::Network => "Network",
        Route::Reachability => "Reachability",
        Route::Alerts => "Alerts",
        Route::Events => "Events",
        Route::Widgets => "Widgets",
        Route::Settings => "Settings",
        Route::About => "About",
    }
}

/// Sidebar hover text. The collapsed sidebar shows the name, Events carries the unread count
/// that the badge only shows as a picture, and Reachability explains its name.
pub fn tooltip(route: Route, unread: u32, collapsed: bool) -> Option<String> {
    match route {
        Route::Events if unread > 0 => Some(format!("Events ({unread} unread)")),
        Route::Reachability if !collapsed => {
            Some("Is my network up, and are my services reachable?".to_owned())
        }
        Route::Reachability => {
            Some("Reachability - is my network up, and are my services reachable?".to_owned())
        }
        _ => collapsed.then(|| label(route).to_owned()),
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

/// The navigation a tray or notification click sends. A configured view opens on its first tab;
/// `LastView` leaves the screen exactly as it was.
pub fn click_navigation(target: ClickTarget, current: Route) -> super::Message {
    let route = click_route(target, current);
    match target {
        ClickTarget::LastView => super::Message::Navigate(route),
        _ => super::Message::NavigateFresh(route),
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
    fn installs_route_is_labelled_software() {
        assert_eq!(label(Route::Installs), "Software");
        assert_eq!(
            tooltip(Route::Installs, 0, true).as_deref(),
            Some("Software")
        );
    }

    #[test]
    fn tooltips_carry_unread_counts_and_explain_reachability() {
        assert_eq!(
            tooltip(Route::Events, 3, false).as_deref(),
            Some("Events (3 unread)")
        );
        assert_eq!(
            tooltip(Route::Events, 3, true).as_deref(),
            Some("Events (3 unread)")
        );
        assert_eq!(tooltip(Route::Events, 0, false), None);
        assert_eq!(tooltip(Route::Events, 0, true).as_deref(), Some("Events"));
        assert_eq!(tooltip(Route::Network, 0, false), None);
        assert!(tooltip(Route::Reachability, 0, false)
            .unwrap()
            .contains("services"));
        assert!(tooltip(Route::Reachability, 0, true)
            .unwrap()
            .starts_with("Reachability"));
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
