//! Owns every feature's state and dispatches the fixed feature contract to the right one.

use iced::{Element, Subscription, Task};

use super::ctx::{AppCtx, ViewCtx};
use super::pillar::PillarEvent;
use super::selection::{Progress, Selection};
use super::Message;
use crate::features::{
    about, alerts, events, installs, network, overview, reachability, resources, settings, updates,
    widgets, FeatureMessage, Route,
};

pub struct Features {
    overview: overview::State,
    resources: resources::State,
    installs: installs::State,
    network: network::State,
    reachability: reachability::State,
    alerts: alerts::State,
    events: events::State,
    settings: settings::State,
    updates: updates::State,
    about: about::State,
    widgets: widgets::State,
}

/// The feature a route renders and the feature a message belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureId {
    Overview,
    Resources,
    Installs,
    Network,
    Reachability,
    Alerts,
    Events,
    Settings,
    Updates,
    About,
    Widgets,
}

impl FeatureId {
    pub fn for_route(route: Route) -> Self {
        match route {
            Route::Overview => Self::Overview,
            Route::Resources => Self::Resources,
            Route::Installs => Self::Installs,
            Route::Network => Self::Network,
            Route::Reachability => Self::Reachability,
            Route::Alerts => Self::Alerts,
            Route::Events => Self::Events,
            Route::Widgets => Self::Widgets,
            Route::Settings => Self::Settings,
            Route::About => Self::About,
        }
    }
}

impl Features {
    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            overview: overview::State::new(ctx),
            resources: resources::State::new(ctx),
            installs: installs::State::new(ctx),
            network: network::State::new(ctx),
            reachability: reachability::State::new(ctx),
            alerts: alerts::State::new(ctx),
            events: events::State::new(ctx),
            settings: settings::State::new(ctx),
            updates: updates::State::new(ctx),
            about: about::State::new(ctx),
            widgets: widgets::State::new(ctx),
        }
    }

    /// Work that has to run off the UI thread once the app has started.
    pub fn start(&mut self, ctx: &AppCtx) -> Task<Message> {
        self.settings
            .start(ctx)
            .map(|m| wrap(FeatureMessage::Settings(m)))
    }

    /// The message that delivers `event` to the feature owning the subscription, `None` when no
    /// feature opened subscriptions under `owner`.
    pub fn pillar_message(owner: &str, event: PillarEvent) -> Option<FeatureMessage> {
        Some(match owner {
            alerts::OWNER => FeatureMessage::Alerts(alerts::Message::Pillar(event)),
            installs::OWNER => FeatureMessage::Installs(installs::Message::Pillar(event)),
            network::OWNER => FeatureMessage::Network(network::Message::Pillar(event)),
            overview::OWNER => FeatureMessage::Overview(overview::Message::Pillar(event)),
            reachability::OWNER => {
                FeatureMessage::Reachability(reachability::Message::Pillar(event))
            }
            resources::live::OWNER => FeatureMessage::Resources(resources::Message::Live(
                resources::live::Message::Pillar(event),
            )),
            updates::OWNER => FeatureMessage::Updates(updates::Message::Pillar(event)),
            _ => return None,
        })
    }

    pub fn update(&mut self, message: FeatureMessage, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            FeatureMessage::Overview(m) => self
                .overview
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::Overview(m))),
            FeatureMessage::Resources(m) => self
                .resources
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::Resources(m))),
            FeatureMessage::Installs(m) => self
                .installs
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::Installs(m))),
            FeatureMessage::Network(m) => self
                .network
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::Network(m))),
            FeatureMessage::Reachability(m) => self
                .reachability
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::Reachability(m))),
            FeatureMessage::Alerts(m) => self
                .alerts
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::Alerts(m))),
            FeatureMessage::Events(m) => self
                .events
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::Events(m))),
            FeatureMessage::Settings(settings::Message::Updates(m)) => {
                self.updates.update(*m, ctx).map(|m| {
                    wrap(FeatureMessage::Settings(settings::Message::Updates(
                        Box::new(m),
                    )))
                })
            }
            FeatureMessage::Settings(m) => self
                .settings
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::Settings(m))),
            FeatureMessage::Updates(m) => self
                .updates
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::Updates(m))),
            FeatureMessage::About(m) => self
                .about
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::About(m))),
            FeatureMessage::Widgets(m) => self
                .widgets
                .update(m, ctx)
                .map(|m| wrap(FeatureMessage::Widgets(m))),
        }
    }

    /// Offers a deep link's selection to the screen of `route`; the screen opens what it names
    /// once its data has loaded and reports whether it is finished.
    pub fn select(
        &mut self,
        route: Route,
        selection: &Selection,
        ctx: &mut AppCtx,
    ) -> Progress<Message> {
        match route {
            Route::Resources => self
                .resources
                .apply_selection(selection, ctx)
                .map(|m| wrap(FeatureMessage::Resources(m))),
            Route::Installs => self
                .installs
                .apply_selection(selection, ctx)
                .map(|m| wrap(FeatureMessage::Installs(m))),
            Route::Network => self
                .network
                .apply_selection(selection, ctx)
                .map(|m| wrap(FeatureMessage::Network(m))),
            Route::Reachability => self
                .reachability
                .apply_selection(selection, ctx)
                .map(|m| wrap(FeatureMessage::Reachability(m))),
            Route::Alerts => self
                .alerts
                .apply_selection(selection, ctx)
                .map(|m| wrap(FeatureMessage::Alerts(m))),
            Route::Events => self
                .events
                .apply_selection(selection, ctx)
                .map(|m| wrap(FeatureMessage::Events(m))),
            Route::Settings => self
                .settings
                .apply_selection(selection, ctx)
                .map(|m| wrap(FeatureMessage::Settings(m))),
            Route::Overview | Route::Widgets | Route::About => Progress::done(Task::none()),
        }
    }

    /// The screen for `route`.
    pub fn view<'a>(&'a self, route: Route, ctx: &ViewCtx) -> Element<'a, Message> {
        match route {
            Route::Overview => self
                .overview
                .view(ctx)
                .map(|m| wrap(FeatureMessage::Overview(m))),
            Route::Resources => self
                .resources
                .view(ctx)
                .map(|m| wrap(FeatureMessage::Resources(m))),
            Route::Installs => self
                .installs
                .view(ctx)
                .map(|m| wrap(FeatureMessage::Installs(m))),
            Route::Network => self
                .network
                .view(ctx)
                .map(|m| wrap(FeatureMessage::Network(m))),
            Route::Reachability => self
                .reachability
                .view(ctx)
                .map(|m| wrap(FeatureMessage::Reachability(m))),
            Route::Alerts => self
                .alerts
                .view(ctx)
                .map(|m| wrap(FeatureMessage::Alerts(m))),
            Route::Events => self
                .events
                .view(ctx)
                .map(|m| wrap(FeatureMessage::Events(m))),
            Route::Widgets => self
                .widgets
                .view(ctx)
                .map(|m| wrap(FeatureMessage::Widgets(m))),
            Route::Settings => self
                .settings
                .view(ctx, &self.updates)
                .map(|m| wrap(FeatureMessage::Settings(m))),
            Route::About => self.about.view(ctx).map(|m| wrap(FeatureMessage::About(m))),
        }
    }

    /// The dialog the screen of `route` has open. It blocks the whole window, so the shell layers
    /// it over the sidebar as well as the page, which keeps its scroll offsets and focus.
    pub fn dialog<'a>(&'a self, route: Route, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        Some(match route {
            Route::Resources => self
                .resources
                .dialog(ctx)?
                .map(|m| wrap(FeatureMessage::Resources(m))),
            Route::Installs => self
                .installs
                .dialog(ctx)?
                .map(|m| wrap(FeatureMessage::Installs(m))),
            Route::Network => self
                .network
                .dialog(ctx)?
                .map(|m| wrap(FeatureMessage::Network(m))),
            Route::Alerts => self
                .alerts
                .dialog(ctx)?
                .map(|m| wrap(FeatureMessage::Alerts(m))),
            Route::Reachability => self
                .reachability
                .dialog(ctx)?
                .map(|m| wrap(FeatureMessage::Reachability(m))),
            Route::Events => self
                .events
                .dialog(ctx)?
                .map(|m| wrap(FeatureMessage::Events(m))),
            Route::Widgets => self
                .widgets
                .dialog(ctx)?
                .map(|m| wrap(FeatureMessage::Widgets(m))),
            Route::Settings => self
                .settings
                .dialog(ctx)?
                .map(|m| wrap(FeatureMessage::Settings(m))),
            Route::Overview | Route::About => return None,
        })
    }

    /// The updates feature's compact view for the sidebar footer.
    pub fn footer<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        self.updates
            .view(ctx)
            .map(|m| wrap(FeatureMessage::Updates(m)))
    }

    /// Whether any feature has motion on the main window. Each feature applies its own
    /// visibility rule rather than the route alone: the updates sweep in the sidebar footer
    /// shows on every route.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        self.overview.wants_frames(ctx)
            || self.resources.wants_frames(ctx)
            || self.installs.wants_frames(ctx)
            || self.network.wants_frames(ctx)
            || self.reachability.wants_frames(ctx)
            || self.alerts.wants_frames(ctx)
            || self.events.wants_frames(ctx)
            || self.settings.wants_frames(ctx)
            || self.updates.wants_frames(ctx)
            || self.widgets.wants_frames(ctx)
    }

    /// Whether a restart of the app would lose what any screen has open or has not saved. All
    /// screens count, not only the shown one: they keep their state across navigation.
    pub fn blocks_restart(&self, ctx: &AppCtx) -> bool {
        self.resources.blocks_restart()
            || self.installs.blocks_restart()
            || self.network.blocks_restart(&ctx.ui)
            || self.reachability.blocks_restart()
            || self.alerts.blocks_restart()
            || self.events.blocks_restart()
            || self.settings.blocks_restart(ctx)
            || self.updates.blocks_restart()
            || self.widgets.blocks_restart()
    }

    /// Per-frame bookkeeping after a frame of the shell's stream.
    pub fn on_frame(&mut self, ctx: &AppCtx) -> Task<Message> {
        self.events.on_frame(ctx);
        self.installs
            .on_frame(ctx)
            .map(|m| wrap(FeatureMessage::Installs(m)))
    }

    /// Refreshes what the features keep of the theme registry after the directory watch
    /// reloaded it.
    pub fn on_theme_reload(&mut self, ctx: &mut AppCtx) {
        self.settings.on_theme_reload(ctx);
    }

    /// Re-renders the times the features hold as text after the zone or clock style changed.
    pub fn on_time_settings_changed(&mut self, ctx: &AppCtx) {
        self.events.on_time_settings_changed(ctx);
        self.installs.on_time_settings_changed(ctx);
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        Subscription::batch([
            self.overview
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::Overview(m))),
            self.resources
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::Resources(m))),
            self.installs
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::Installs(m))),
            self.network
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::Network(m))),
            self.reachability
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::Reachability(m))),
            self.alerts
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::Alerts(m))),
            self.events
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::Events(m))),
            self.settings
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::Settings(m))),
            self.updates
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::Updates(m))),
            self.about
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::About(m))),
            self.widgets
                .subscription(ctx)
                .map(|m| wrap(FeatureMessage::Widgets(m))),
        ])
    }
}

#[cfg(test)]
impl Features {
    /// Opens a dialog of the screen of `route`, on the tab it shows, and returns the message
    /// that closes it.
    pub fn open_test_dialog(&mut self, route: Route, ctx: &mut AppCtx) -> FeatureMessage {
        match route {
            Route::Resources => FeatureMessage::Resources(self.resources.open_test_dialog()),
            Route::Network => FeatureMessage::Network(self.network.open_test_dialog()),
            Route::Alerts => FeatureMessage::Alerts(self.alerts.open_test_dialog()),
            Route::Installs => FeatureMessage::Installs(self.installs.open_test_dialog()),
            Route::Reachability => {
                FeatureMessage::Reachability(self.reachability.open_test_dialog(ctx))
            }
            Route::Events => FeatureMessage::Events(self.events.open_test_dialog(ctx)),
            Route::Widgets => FeatureMessage::Widgets(self.widgets.open_test_dialog(ctx)),
            Route::Settings => FeatureMessage::Settings(self.settings.open_test_dialog()),
            Route::Overview | Route::About => {
                unreachable!("no dialog on this screen")
            }
        }
    }
}

fn wrap(message: FeatureMessage) -> Message {
    Message::Feature(Box::new(message))
}
