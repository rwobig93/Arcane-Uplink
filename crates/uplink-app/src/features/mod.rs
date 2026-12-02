//! Feature screens. Every feature module exposes the same contract:
//!
//! - `State` and `Message`
//! - `State::new(&AppCtx) -> State`
//! - `State::update(&mut self, Message, &mut AppCtx) -> Task<Message>`
//! - `State::view(&self, &ViewCtx) -> Element<Message>`
//! - `State::subscription(&self, &AppCtx) -> Subscription<Message>`
//!
//! This file is append-only: a feature item fills its own directory and never
//! edits another feature's lines.

pub mod about;
pub mod alerts;
pub mod events;
pub mod installs;
pub mod network;
pub mod overview;
pub mod reachability;
pub mod resources;
pub mod settings;
pub mod updates;
pub mod widgets;

/// Sidebar destinations. `updates` has no route of its own: it renders inside
/// settings and the sidebar footer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Route {
    #[default]
    Overview,
    Resources,
    Installs,
    Network,
    Reachability,
    Alerts,
    Events,
    Widgets,
    Settings,
    About,
}

/// One variant per feature, wrapping that feature's `Message`.
#[derive(Debug, Clone)]
pub enum FeatureMessage {
    Overview(overview::Message),
    Resources(resources::Message),
    Installs(installs::Message),
    Network(network::Message),
    Reachability(reachability::Message),
    Alerts(alerts::Message),
    Events(events::Message),
    Settings(settings::Message),
    Updates(updates::Message),
    About(about::Message),
    Widgets(widgets::Message),
}
