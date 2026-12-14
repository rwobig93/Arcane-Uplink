//! Deep links: a route plus an optional tab and selection, as `route`, `route/tab` or
//! `route/tab?key=value&key=value`.
//!
//! The tab names are the stable slugs each screen publishes next to its tab definition, so a
//! launch argument, a forwarded launch and an in-app link all resolve through the same table.
//! The selection keys are listed in [`super::selection::known_keys`].

use super::selection::Selection;
use super::startup::{route_from_name, route_name};
use crate::features::{
    alerts, events, installs, network, reachability, resources, settings, FeatureMessage, Route,
};

/// A screen and, when the link names them, the tab to open on it and what to open there. The
/// tab is always one of the route's published slugs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    pub route: Route,
    pub tab: Option<&'static str>,
    pub selection: Selection,
}

impl Destination {
    pub const fn route(route: Route) -> Self {
        Self {
            route,
            tab: None,
            selection: Selection::none(),
        }
    }

    /// The route opened on the tab named `tab`; a name the route does not publish is ignored.
    pub fn with_tab(route: Route, tab: &str) -> Self {
        Self {
            route,
            tab: tab_slugs(route)
                .into_iter()
                .find(|slug| slug.eq_ignore_ascii_case(tab.trim())),
            selection: Selection::none(),
        }
    }

    /// This destination with `selection` to open on arrival.
    pub fn with_selection(self, selection: Selection) -> Self {
        Self { selection, ..self }
    }

    /// Parses `route`, `route/tab` or either followed by `?key=value&...`; `None` when the
    /// route is unknown. Selector keys the route does not understand are dropped.
    pub fn parse(text: &str) -> Option<Self> {
        let (path, query) = match text.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (text, None),
        };
        let (route, tab) = match path.split_once('/') {
            Some((route, tab)) => (route, Some(tab)),
            None => (path, None),
        };
        let route = route_from_name(route)?;
        let destination = tab.map_or(Self::route(route), |tab| Self::with_tab(route, tab));
        Some(match query {
            Some(query) => destination.with_selection(Selection::parse_for(route, query)),
            None => destination,
        })
    }

    /// The text that [`Destination::parse`] reads back.
    pub fn encode(&self) -> String {
        let mut text = match self.tab {
            Some(tab) => format!("{}/{tab}", route_name(self.route)),
            None => route_name(self.route).to_owned(),
        };
        if !self.selection.is_empty() {
            text.push('?');
            text.push_str(&self.selection.encode());
        }
        text
    }

    /// Position of the tab on its screen.
    pub fn tab_index(&self) -> Option<usize> {
        let tab = self.tab?;
        tab_slugs(self.route).iter().position(|slug| *slug == tab)
    }

    /// The feature message that selects the tab, when the link names one.
    pub fn tab_message(&self) -> Option<FeatureMessage> {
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
                assert_eq!(
                    Destination::parse(&destination.encode()),
                    Some(destination.clone())
                );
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
    fn a_selection_follows_the_tab_after_a_question_mark() {
        let link = Destination::parse("alerts/rules?edit=CPU stays high").unwrap();
        assert_eq!((link.route, link.tab), (Route::Alerts, Some("rules")));
        assert_eq!(link.selection.get("edit"), Some("CPU stays high"));

        let path =
            Destination::parse("reachability/path?target=Branch%20office%20VPN&hop=3").unwrap();
        assert_eq!(path.selection.get("target"), Some("Branch office VPN"));
        assert_eq!(path.selection.get("hop"), Some("3"));

        let no_tab = Destination::parse("overview?fix=open").unwrap();
        assert_eq!((no_tab.route, no_tab.tab), (Route::Overview, None));
        assert_eq!(no_tab.selection.get("fix"), Some("open"));
    }

    #[test]
    fn unknown_selector_keys_are_ignored_and_the_route_still_parses() {
        let link = Destination::parse("events/log?open=first&bogus=1").unwrap();
        assert_eq!(link.selection.get("open"), Some("first"));
        assert_eq!(link.selection.get("bogus"), None);
        let settings = Destination::parse("settings/os?open=first").unwrap();
        assert_eq!(settings, Destination::with_tab(Route::Settings, "os"));
        assert_eq!(Destination::parse("nope?open=first"), None);
    }

    #[test]
    fn a_selection_round_trips_through_encode() {
        let link = Destination::parse("software/inventory?open=Northwind Editor").unwrap();
        let line = link.encode();
        assert!(!line.contains(char::is_whitespace), "{line}");
        assert_eq!(Destination::parse(&line), Some(link));
    }

    #[test]
    fn a_link_without_a_tab_selects_none() {
        assert!(Destination::route(Route::Settings).tab_message().is_none());
    }
}
