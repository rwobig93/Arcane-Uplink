//! Settings: a tabbed screen over the UI preferences (written to `ui.json` and applied live)
//! and the agent-backed settings (loaded on entering a tab, saved through Configure commands).
//!
//! The Appearance tab is its own feature module. The Updates tab renders the shared updates
//! state, which `Features` owns and routes [`Message::Updates`] to.

mod agent;
pub mod appearance;
mod client;
mod compact;
mod data;
mod disk_setup;
mod excluded;
mod form;
mod general;
mod hardware;
mod local_api;
mod location;
mod lookups;
mod network;
mod proxy;
mod startup;
#[cfg(test)]
mod testing;
pub mod validation;

pub(crate) use agent::{disk_health_supported, exclusion_patterns_supported};
pub(crate) use disk_setup::problem_text as disk_health_problem_text;

use iced::futures::{stream, Stream, StreamExt};
use iced::widget::{column, container, text};
use iced::{Element, Length, Subscription, Task};
use uplink_proto::client::ConnectionStatus;

use self::client::SettingsClient;
use self::form::{action, hint, panel, scroll_page, switch};
use crate::features::{updates, Route};
use crate::kit::modal;
use crate::kit::tabs::{TabItem, Tabs, TabsState};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::selection::{Progress, Selection};
use crate::theme::ButtonKind;

/// The settings tabs, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Appearance,
    Data,
    Network,
    Notifications,
    Service,
    Os,
    Updates,
}

impl Tab {
    pub const ALL: [Tab; 7] = [
        Tab::Appearance,
        Tab::Data,
        Tab::Network,
        Tab::Notifications,
        Tab::Service,
        Tab::Os,
        Tab::Updates,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Appearance => "Appearance",
            Tab::Data => "Data storage",
            Tab::Network => "Network",
            Tab::Notifications => "Notifications",
            Tab::Service => "Service",
            Tab::Os => "OS",
            Tab::Updates => "Updates",
        }
    }

    /// Stable lowercase name used by deep links; unlike the label it never changes wording.
    pub const fn slug(self) -> &'static str {
        match self {
            Tab::Appearance => "appearance",
            Tab::Data => "data",
            Tab::Network => "network",
            Tab::Notifications => "notifications",
            Tab::Service => "service",
            Tab::Os => "os",
            Tab::Updates => "updates",
        }
    }
}

#[derive(Debug)]
pub struct State {
    tab: Tab,
    tabs: TabsState,
    items: Vec<TabItem>,
    client: SettingsClient,
    appearance: appearance::State,
    data: data::State,
    excluded: excluded::State,
    location: location::State,
    lookups: lookups::State,
    hardware: hardware::State,
    network: network::State,
    agent: agent::State,
    local_api: local_api::State,
    proxy: proxy::State,
    startup: startup::State,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// Settings was shown or the agent connection changed; reloads the visible tab.
    Entered,
    Tab(usize),
    Appearance(appearance::Message),
    Updates(Box<updates::Message>),
    Data(data::Message),
    Excluded(excluded::Message),
    Location(location::Message),
    Lookups(lookups::Message),
    Hardware(hardware::Message),
    Network(network::Message),
    Agent(agent::Message),
    LocalApi(local_api::Message),
    Proxy(proxy::Message),
    Startup(startup::Message),
    OpenAlerts,
    SystemNotifications(bool),
}

impl State {
    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            tab: Tab::Appearance,
            tabs: TabsState::new(0),
            items: Tab::ALL.iter().map(|t| TabItem::new(t.label())).collect(),
            client: SettingsClient::new(ctx.host.clone()),
            appearance: appearance::State::new(ctx),
            data: data::State::default(),
            excluded: excluded::State::new(ctx),
            location: location::State::default(),
            lookups: lookups::State::default(),
            hardware: hardware::State::default(),
            network: network::State::default(),
            agent: agent::State::default(),
            local_api: local_api::State::default(),
            proxy: proxy::State::default(),
            startup: startup::State::new(ctx),
        }
    }

    /// Brings the sign-in entries in line, once the app has started.
    pub fn start(&mut self, ctx: &AppCtx) -> Task<Message> {
        self.startup
            .start(ctx.ui.run_elevated)
            .map(Message::Startup)
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// Applies a deep link's selection. It only counts on the tab that holds its target, so
    /// switching tabs while it waits ends it.
    pub fn apply_selection(
        &mut self,
        selection: &Selection,
        ctx: &mut AppCtx,
    ) -> Progress<Message> {
        if selection.get("focus") != Some("disk-health") || self.tab != Tab::Data {
            return Progress::done(Task::none());
        }
        self.data
            .focus_disk_health(&ctx.connection)
            .map(Message::Data)
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Entered => return self.enter_tab(ctx),
            Message::Tab(index) => {
                if let Some(&tab) = Tab::ALL.get(index) {
                    self.tab = tab;
                    self.tabs.select(index, &ctx.clock);
                    return self.enter_tab(ctx);
                }
            }
            Message::Appearance(appearance::Message::Hardware(m)) => {
                return self
                    .hardware
                    .update(m, ctx, &self.client)
                    .map(|m| Message::Appearance(appearance::Message::Hardware(m)));
            }
            Message::Appearance(m) => {
                return self.appearance.update(m, ctx).map(Message::Appearance)
            }
            // Routed to the shared updates state by `Features` before it reaches here.
            Message::Updates(_) => {}
            Message::Data(m) => {
                return self.data.update(m, &self.client, ctx).map(Message::Data);
            }
            Message::Excluded(m) => {
                return self.excluded.update(m, ctx).map(Message::Excluded);
            }
            Message::Location(m) => return self.location.update(m, ctx).map(Message::Location),
            Message::Hardware(m) => {
                return self
                    .hardware
                    .update(m, ctx, &self.client)
                    .map(Message::Hardware);
            }
            Message::Lookups(m) => self.lookups.update(m, ctx),
            Message::Network(m) => {
                return self
                    .network
                    .update(m, ctx, &self.client)
                    .map(Message::Network);
            }
            Message::Agent(m) => {
                return self.agent.update(m, &self.client, ctx).map(Message::Agent);
            }
            Message::LocalApi(m) => {
                return self
                    .local_api
                    .update(m, &self.client, ctx)
                    .map(Message::LocalApi);
            }
            Message::Proxy(m) => {
                return self.proxy.update(m, &self.client, ctx).map(Message::Proxy);
            }
            Message::Startup(m) => return self.startup.update(m, ctx).map(Message::Startup),
            Message::OpenAlerts => ctx.navigate(Route::Alerts),
            Message::SystemNotifications(enabled) => {
                ctx.update_config(|c| c.system_notifications = enabled)
            }
        }
        Task::none()
    }

    /// Reloads whatever the visible tab shows from the agent or the OS.
    fn enter_tab(&mut self, ctx: &AppCtx) -> Task<Message> {
        match self.tab {
            Tab::Appearance => self
                .hardware
                .load(&self.client)
                .map(|m| Message::Appearance(appearance::Message::Hardware(m))),
            Tab::Network => Task::batch([
                self.network.load(&self.client).map(Message::Network),
                self.hardware.load(&self.client).map(Message::Hardware),
            ]),
            Tab::Service => Task::batch([
                self.proxy.load(&self.client).map(Message::Proxy),
                self.local_api.load(&self.client).map(Message::LocalApi),
            ]),
            Tab::Data => self.data.load(&self.client).map(Message::Data),
            Tab::Notifications => self.excluded.load(&ctx.connection).map(Message::Excluded),
            Tab::Os => Task::batch([
                self.startup.refresh(ctx).map(Message::Startup),
                self.startup.detect_tray_host().map(Message::Startup),
            ]),
            _ => Task::none(),
        }
    }

    /// Whether a restart of the app would lose an open dialog, a running save or an unsaved
    /// edit on any tab.
    pub fn blocks_restart(&self, ctx: &AppCtx) -> bool {
        self.appearance.blocks_restart()
            || self.data.blocks_restart()
            || self.excluded.blocks_restart()
            || self.location.blocks_restart(&ctx.ui)
            || self.lookups.blocks_restart()
            || self.hardware.blocks_restart()
            || self.network.blocks_restart()
            || self.agent.blocks_restart()
            || self.local_api.blocks_restart()
            || self.proxy.blocks_restart()
            || self.startup.blocks_restart()
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx, updates: &'a updates::State) -> Element<'a, Message> {
        let p = ctx.palette;
        let tabs = Tabs::new(&self.items, &self.tabs, Message::Tab)
            .fill_width()
            .view(p, ctx.clock);
        let header = container(column![text("Settings").size(22).color(p.text), tabs].spacing(10))
            .padding([14, 16]);

        let body: Element<'a, Message> = match self.tab {
            Tab::Appearance => self
                .appearance
                .view(ctx, &self.hardware)
                .map(Message::Appearance),
            Tab::Data => self.data.view(ctx).map(Message::Data),
            Tab::Network => scroll_page(
                column![
                    self.location.view_panel(ctx).map(Message::Location),
                    self.network.view_idle(ctx).map(Message::Network),
                    self.network.view_unit(ctx).map(Message::Network),
                    self.lookups.view(ctx).map(Message::Lookups),
                    self.hardware.view_link_speed(ctx).map(Message::Hardware),
                ]
                .spacing(16),
                p,
            ),
            Tab::Notifications => scroll_page(notifications_view(self, ctx), p),
            Tab::Service => scroll_page(
                column![self.agent.view(ctx).map(Message::Agent)]
                    .extend(self.proxy.view(ctx).map(|v| v.map(Message::Proxy)))
                    .push(self.local_api.view(ctx).map(Message::LocalApi))
                    .spacing(16),
                p,
            ),
            Tab::Os => self.startup.view(ctx).map(Message::Startup),
            Tab::Updates => scroll_page(
                updates
                    .section_view(ctx)
                    .map(|m| Message::Updates(Box::new(m))),
                p,
            ),
        };
        column![header, body].height(Length::Fill).into()
    }

    /// The open dialog, which the shell draws over the whole window.
    pub fn dialog<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        if self.agent.confirm_dialog() {
            let blank = modal::blank();
            return Some(self.agent.confirm_modal(blank, ctx.palette, Message::Agent));
        }
        match self.tab {
            Tab::Appearance => Some(self.appearance.dialog(ctx)?.map(Message::Appearance)),
            Tab::Data => Some(self.data.dialog(ctx)?.map(Message::Data)),
            Tab::Network => self
                .location
                .help_dialog(ctx, Message::Location(location::Message::CloseHelp)),
            Tab::Os => Some(self.startup.dialog(ctx)?.map(Message::Startup)),
            Tab::Service | Tab::Notifications | Tab::Updates => None,
        }
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let shown = ctx.route == Route::Settings && ctx.main_visible;
        let connected = matches!(ctx.connection, ConnectionStatus::Connected { .. });
        let mut subscriptions = vec![Subscription::run_with(
            (connected, shown, ctx.unconfirmed_changes),
            entered,
        )];
        if shown && self.tab == Tab::Appearance {
            subscriptions.push(self.appearance.subscription(ctx).map(Message::Appearance));
        }
        if shown && self.agent.confirm_dialog() {
            subscriptions.push(iced::event::listen_with(restart_escape));
        }
        if self.follows_disk_setup(ctx) {
            subscriptions.push(self.data.subscription().map(Message::Data));
        }
        Subscription::batch(subscriptions)
    }

    /// A disk health setup is only followed while its tab is shown and the service is there.
    fn follows_disk_setup(&self, ctx: &AppCtx) -> bool {
        ctx.route == Route::Settings
            && ctx.main_visible
            && self.tab == Tab::Data
            && matches!(ctx.connection, ConnectionStatus::Connected { .. })
            && self.data.wants_disk_setup_poll()
    }

    /// The theme directory watch reloaded the registry.
    pub fn on_theme_reload(&mut self, ctx: &mut AppCtx) {
        self.appearance.on_theme_reload(ctx);
    }

    /// Whether the shown tab indicator moves.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        ctx.route == Route::Settings && self.tabs.is_animating(&ctx.clock)
    }
}

/// Escape dismisses the restart confirmation.
fn restart_escape(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    modal::escape_pressed(&event, status).then_some(Message::Agent(agent::Message::RestartCancel))
}

/// Emits [`Message::Entered`] when the subscription starts, i.e. whenever Settings is shown or
/// the connection flips or a change is not confirmed while it is.
fn entered(key: &(bool, bool, u64)) -> impl Stream<Item = Message> + use<> {
    let shown = key.1;
    let first = if shown {
        stream::once(std::future::ready(Message::Entered)).left_stream()
    } else {
        stream::empty().right_stream()
    };
    first.chain(stream::pending())
}

fn notifications_view<'a>(state: &State, ctx: &ViewCtx) -> Element<'a, Message> {
    let p = ctx.palette;
    let system = panel(
        "System notifications",
        column![
            switch(
                "Show system notifications",
                ctx.config.system_notifications,
                Some(Message::SystemNotifications),
                p,
            ),
            hint(
                "Desktop notifications for alerts and events. The unread badge and in-app \
                 messages are not affected.",
                p,
            ),
        ]
        .spacing(10),
        p,
    );
    let channels = panel(
        "Notification channels",
        column![
            hint(
                "Choose where alerts are sent (desktop notification, email, Discord, Slack, \
                 ntfy, Gotify or a webhook) on the Alerts page.",
                p,
            ),
            action(
                "Open Alerts > Channels",
                Some(Message::OpenAlerts),
                ButtonKind::Ghost,
                p,
            ),
        ]
        .spacing(10),
        p,
    );
    let excluded = state.excluded.view(ctx).map(Message::Excluded);
    column![system, excluded, channels].spacing(16).into()
}

#[cfg(test)]
impl State {
    /// Opens the shown tab's dialog and returns the message that closes it.
    pub fn open_test_dialog(&mut self) -> Message {
        match self.tab {
            Tab::Appearance => Message::Appearance(self.appearance.open_test_dialog()),
            Tab::Data => Message::Data(self.data.open_test_dialog()),
            Tab::Network => Message::Location(self.location.open_test_dialog()),
            Tab::Service => Message::Agent(self.agent.open_test_dialog()),
            Tab::Os => Message::Startup(self.startup.open_test_dialog()),
            Tab::Notifications | Tab::Updates => unreachable!("no dialog on this tab"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::UiConfig;

    fn fixture() -> (tokio::runtime::Runtime, AppCtx, State) {
        let (runtime, ctx) = testing::ctx();
        let _guard = runtime.enter();
        let state = State::new(&ctx);
        drop(_guard);
        (runtime, ctx, state)
    }

    #[test]
    fn tabs_cover_every_section_once() {
        let mut seen = Tab::ALL.to_vec();
        seen.dedup();
        assert_eq!(seen.len(), 7);
        assert_eq!(Tab::ALL[0], Tab::Appearance);
        assert!(Tab::ALL.iter().all(|t| t.label() != "Display"));
    }

    #[test]
    fn entering_appearance_loads_the_disk_list() {
        let (rt, mut ctx, mut state) = fixture();
        let _guard = rt.enter();
        let _ = state.update(Message::Entered, &mut ctx);
        assert!(state.hardware.is_loading());
    }

    #[test]
    fn the_service_tab_builds_with_the_restart_dialog_open() {
        let (rt, mut ctx, mut state) = fixture();
        let _guard = rt.enter();
        ctx.connection = ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "0.1.0".into(),
        };
        let updates = updates::State::new(&ctx);
        state.tab = Tab::Service;
        let _ = state.update(Message::Agent(agent::Message::RestartAsk), &mut ctx);
        assert!(state.agent.confirm_dialog());
        let view = ViewCtx::new(&ctx);
        let _ = state.view(&view, &updates);
    }

    #[test]
    fn the_os_tab_is_labelled_and_listed() {
        assert_eq!(Tab::Os.label(), "OS");
        assert!(Tab::ALL.contains(&Tab::Os));
    }

    #[test]
    fn system_notifications_switch_writes_its_field() {
        let (rt, mut ctx, mut state) = fixture();
        let _guard = rt.enter();
        let _ = state.update(Message::SystemNotifications(false), &mut ctx);
        assert!(!ctx.ui.system_notifications);
        let _ = state.update(Message::SystemNotifications(true), &mut ctx);
        assert!(ctx.ui.system_notifications);
    }

    #[test]
    fn selecting_a_tab_switches_the_content() {
        let (rt, mut ctx, mut state) = fixture();
        let _guard = rt.enter();
        let _ = state.update(
            Message::Tab(Tab::ALL.iter().position(|&t| t == Tab::Network).unwrap()),
            &mut ctx,
        );
        assert_eq!(state.tab(), Tab::Network);
        assert_eq!(
            state.tabs.selected(),
            Tab::ALL.iter().position(|&t| t == Tab::Network).unwrap()
        );
        let _ = state.update(Message::Tab(99), &mut ctx);
        assert_eq!(state.tab(), Tab::Network);
    }

    #[test]
    fn a_disk_health_selection_waits_only_on_the_data_tab() {
        let (rt, mut ctx, mut state) = fixture();
        let _guard = rt.enter();
        let selection = Selection::parse("focus=disk-health");
        state.tab = Tab::Data;
        assert!(!state.apply_selection(&selection, &mut ctx).done);
        state.tab = Tab::Appearance;
        assert!(state.apply_selection(&selection, &mut ctx).done);
    }

    #[test]
    fn home_location_saves_from_the_network_tab() {
        let (rt, mut ctx, mut state) = fixture();
        let _guard = rt.enter();
        state.tab = Tab::Network;
        let _ = state.update(
            Message::Location(location::Message::Coordinates("1.0, 2.0".into())),
            &mut ctx,
        );
        let _ = state.update(Message::Location(location::Message::Submit), &mut ctx);
        assert_eq!(state.tab(), Tab::Network);
        assert!(ctx.ui.home_location.is_some());
        assert!(Tab::ALL.iter().all(|t| t.label() != "Location"));
    }

    #[test]
    fn a_disk_health_setup_is_not_followed_off_its_page_or_disconnected() {
        let (rt, mut ctx, mut state) = fixture();
        let _guard = rt.enter();
        let running = uplink_proto::agent::DiskHealthSetupView {
            running: true,
            ..Default::default()
        };
        let running = disk_setup::Message::Loaded(Ok(running));
        let _ = state.update(Message::Data(data::Message::DiskSetup(running)), &mut ctx);
        let connected = ConnectionStatus::Connected {
            protocol_version: 1,
            agent_version: "1.9.0".into(),
        };
        ctx.connection = connected.clone();
        ctx.route = Route::Settings;
        ctx.main_visible = true;
        state.tab = Tab::Data;
        assert!(state.follows_disk_setup(&ctx));

        state.tab = Tab::Service;
        assert!(!state.follows_disk_setup(&ctx), "another tab");
        state.tab = Tab::Data;
        ctx.route = Route::Resources;
        assert!(!state.follows_disk_setup(&ctx), "another page");
        ctx.route = Route::Settings;
        ctx.main_visible = false;
        assert!(!state.follows_disk_setup(&ctx), "hidden window");
        ctx.main_visible = true;
        ctx.connection = ConnectionStatus::Connecting { attempt: 1 };
        assert!(!state.follows_disk_setup(&ctx), "disconnected");
        ctx.connection = connected;
        assert!(state.follows_disk_setup(&ctx));
    }

    #[test]
    fn open_alerts_requests_navigation() {
        let (rt, mut ctx, mut state) = fixture();
        let _guard = rt.enter();
        let _ = state.update(Message::OpenAlerts, &mut ctx);
        assert_eq!(ctx.take_route_request(), Some(Route::Alerts));
    }

    #[test]
    fn ui_controls_write_through_the_screen_messages() {
        use crate::config::{ClickTarget, EffectsTier, NetworkRateUnit, ReducedMotion};
        let (rt, mut ctx, mut state) = fixture();
        let _guard = rt.enter();
        let _ = state.update(
            Message::Appearance(appearance::Message::Motion(
                general::Message::ReducedMotion(ReducedMotion::Reduce),
            )),
            &mut ctx,
        );
        let _ = state.update(
            Message::Appearance(appearance::Message::Motion(general::Message::EffectsTier(
                EffectsTier::Low,
            ))),
            &mut ctx,
        );
        let _ = state.update(
            Message::Network(network::Message::Unit(NetworkRateUnit::Bytes)),
            &mut ctx,
        );
        let _ = state.update(
            Message::Appearance(appearance::Message::Hardware(hardware::Message::Disk(
                Some("D:".into()),
            ))),
            &mut ctx,
        );
        let _ = state.update(
            Message::Startup(startup::Message::ClickTarget(ClickTarget::LastView)),
            &mut ctx,
        );
        let expected = UiConfig {
            reduced_motion: ReducedMotion::Reduce,
            effects_tier: EffectsTier::Low,
            network_rate_unit: NetworkRateUnit::Bytes,
            overview_disk: Some("D:".into()),
            click_target: ClickTarget::LastView,
            ..UiConfig::default()
        };
        assert_eq!(ctx.ui, expected);
    }
}
