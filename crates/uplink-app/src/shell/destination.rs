//! Deep links: a route plus an optional tab, as `route` or `route/tab`.
//!
//! The tab names are the stable slugs each screen publishes next to its tab definition, so a
//! launch argument, a forwarded launch and an in-app link all resolve through the same table.

use super::startup::{route_from_name, route_name};
use crate::features::{
    alerts, events, installs, network, reachability, resources, settings, FeatureMessage, Route,
};

/// A screen and, when the link names one, the tab to open on it. The tab is always one of the
/// route's published slugs, which keeps the type `Copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Destination {
    pub route: Route,
    pub tab: Option<&'static str>,
}

impl Destination {
    pub const fn route(route: Route) -> Self {
        Self { route, tab: None }
    }

    /// The route opened on the tab named `tab`; a name the route does not publish is ignored.
    pub fn with_tab(route: Route, tab: &str) -> Self {
        Self {
            route,
            tab: tab_slugs(route)
                .into_iter()
                .find(|slug| slug.eq_ignore_ascii_case(tab.trim())),
        }
    }

    /// Parses `route` or `route/tab`; `None` when the route is unknown.
    pub fn parse(text: &str) -> Option<Self> {
        let (route, tab) = match text.split_once('/') {
            Some((route, tab)) => (route, Some(tab)),
            None => (text, None),
        };
        let route = route_from_name(route)?;
        Some(tab.map_or(Self::route(route), |tab| Self::with_tab(route, tab)))
    }

    /// The text that [`Destination::parse`] reads back.
    pub fn encode(self) -> String {
        match self.tab {
            Some(tab) => format!("{}/{tab}", route_name(self.route)),
            None => route_name(self.route).to_owned(),
        }
    }

    /// Position of the tab on its screen.
    pub fn tab_index(self) -> Option<usize> {
        let tab = self.tab?;
        tab_slugs(self.route).iter().position(|slug| *slug == tab)
    }

    /// The feature message that selects the tab, when the link names one.
    pub fn tab_message(self) -> Option<FeatureMessage> {
        let index = self.tab_index()?;
        match self.route {
            Route::Resources => Some(FeatureMessage::Resources(resources::Message::Tab(index))),
            Route::Installs => Some(FeatureMessage::Installs(installs::Message::Tab(index))),
            Route::Network => Some(FeatureMessage::Network(network::Message::Tab(index))),
            Route::Reachability => Some(FeatureMessage::Reachability(reachability::Message::Tab(
                index,
            ))),
            Route::Alerts => Some(FeatureMessage::Alerts(alerts::Message::Tab(index))),
            Route::Events => Some(FeatureMessage::Events(events::Message::Tab(index))),
            Route::Settings => Some(FeatureMessage::Settings(settings::Message::Tab(index))),
            Route::Overview | Route::Widgets | Route::About => None,
        }
    }
}

impl From<Route> for Destination {
    fn from(route: Route) -> Self {
        Self::route(route)
    }
}

/// The tab slugs of a route in tab order; empty for a route without tabs.
pub fn tab_slugs(route: Route) -> Vec<&'static str> {
    match route {
        Route::Resources => resources::Tab::ALL.map(resources::Tab::slug).to_vec(),
        Route::Installs => installs::TAB_SLUGS.to_vec(),
        Route::Network => network::TAB_SLUGS.to_vec(),
        Route::Reachability => reachability::TAB_SLUGS.to_vec(),
        Route::Alerts => alerts::TAB_SLUGS.to_vec(),
        Route::Events => events::TAB_SLUGS.to_vec(),
        Route::Settings => settings::Tab::ALL.map(settings::Tab::slug).to_vec(),
        Route::Overview | Route::Widgets | Route::About => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::routing::ROUTES;

    #[test]
    fn parses_route_and_tab() {
        let settings = Destination::parse("settings/appearance").unwrap();
        assert_eq!(settings.route, Route::Settings);
        assert_eq!(settings.tab, Some("appearance"));
        let events = Destination::parse("Events/Types").unwrap();
        assert_eq!((events.route, events.tab), (Route::Events, Some("types")));
        assert_eq!(
            Destination::parse("network"),
            Some(Destination::route(Route::Network))
        );
    }

    #[test]
    fn an_unknown_tab_keeps_the_route_and_an_unknown_route_is_rejected() {
        assert_eq!(
            Destination::parse("settings/nope"),
            Some(Destination::route(Route::Settings))
        );
        assert_eq!(
            Destination::parse("overview/anything"),
            Some(Destination::route(Route::Overview))
        );
        assert_eq!(Destination::parse("nope/appearance"), None);
        assert_eq!(Destination::parse(""), None);
    }

    #[test]
    fn every_published_slug_round_trips() {
        for route in ROUTES {
            for (index, slug) in tab_slugs(route).into_iter().enumerate() {
                let destination = Destination::with_tab(route, slug);
                assert_eq!(destination.tab, Some(slug), "{route:?}/{slug}");
                assert_eq!(destination.tab_index(), Some(index), "{route:?}/{slug}");
                assert_eq!(Destination::parse(&destination.encode()), Some(destination));
                assert!(destination.tab_message().is_some(), "{route:?}/{slug}");
            }
        }
    }

    #[test]
    fn slugs_are_unique_lowercase_and_match_the_tab_bars() {
        for route in ROUTES {
            let slugs = tab_slugs(route);
            for (i, slug) in slugs.iter().enumerate() {
                assert_eq!(*slug, slug.to_lowercase());
                assert!(!slug.contains('/') && !slug.contains(char::is_whitespace));
                assert!(!slugs[..i].contains(slug), "{route:?}/{slug} repeats");
            }
        }
        assert_eq!(tab_slugs(Route::Events).len(), 3);
        assert_eq!(tab_slugs(Route::Settings).len(), settings::Tab::ALL.len());
    }

    #[test]
    fn a_link_without_a_tab_selects_none() {
        assert!(Destination::route(Route::Settings).tab_message().is_none());
    }
}
