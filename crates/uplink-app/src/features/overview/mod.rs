//! Overview screen: live summary tiles and the latest alerts and installs.

mod client;
mod recent;
mod tile;
mod tiles;
mod view;

use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::futures::{stream, Stream, StreamExt};
use iced::{Element, Subscription, Task};
use uplink_core::time::now_unix_ms;
use uplink_proto::alerts::AlertRecord;
use uplink_proto::client::ConnectionStatus;
use uplink_proto::events::{self as events_proto, EventRecord};
use uplink_proto::installs::InstallEvent;
use uplink_proto::network::{self, LiveView};
use uplink_proto::reachability::TargetStatus;
use uplink_proto::resources::{self, ResourceSnapshot};

use self::client::{Failure, OverviewClient, StreamMessage};
use self::recent::event_reloads_recent;
use self::tile::{Tile, Visual};
use self::tiles::Feed;
use crate::config::keys::OVERVIEW_ZEN;
use crate::features::Route;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::pillar::PillarEvent;

pub(crate) const OWNER: &str = "overview";
/// Minimum gap between target reloads triggered by probe runs.
const TARGET_RELOAD_GAP: Duration = Duration::from_secs(5);

const ZEN_DEFAULT: bool = false;

/// Frame rate of the loading-skeleton pulse (4 Hz).
const SLOW_PULSE: Duration = Duration::from_millis(250);

/// How many frames the overview asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameDemand {
    None,
    /// Low-rate timer of its own that only keeps a loading skeleton pulsing.
    Slow,
}

impl FrameDemand {
    /// Gauges, bars and sparklines ease on paced canvases that redraw their own window, so
    /// they never ask for the shell's frame stream.
    fn decide(visible: bool, reduced: bool, connected: bool, loading: bool) -> Self {
        if !visible || reduced {
            Self::None
        } else if loading && connected {
            Self::Slow
        } else {
            Self::None
        }
    }
}

#[derive(Debug, Default)]
struct Subscriptions {
    resources: Option<u64>,
    network: Option<u64>,
    runs: Option<u64>,
    alerts: Option<u64>,
    events: Option<u64>,
    installs: Option<u64>,
}

impl Subscriptions {
    fn ids(&mut self) -> [&mut Option<u64>; 6] {
        [
            &mut self.resources,
            &mut self.network,
            &mut self.runs,
            &mut self.alerts,
            &mut self.events,
            &mut self.installs,
        ]
    }
}

#[derive(Debug)]
pub struct State {
    client: OverviewClient,
    subs: Subscriptions,
    resources: Feed<ResourceSnapshot>,
    network: Feed<Arc<LiveView>>,
    targets: Feed<Vec<TargetStatus>>,
    alerts: Feed<Vec<AlertRecord>>,
    events: Feed<Vec<EventRecord>>,
    installs: Feed<Vec<InstallEvent>>,
    targets_loaded: Option<Instant>,
    /// Compact layout without gauges, sparklines or long lists.
    zen: bool,
    cpu: Tile,
    memory: Tile,
    disk: Tile,
    space: Tile,
    network_tile: Tile,
    reachability: Tile,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// Whether the agent is connected and this screen is the one on show.
    Mode {
        connected: bool,
        visible: bool,
    },
    Pillar(PillarEvent),
    /// Redraws the loading skeleton at [`SLOW_PULSE`].
    Pulse(Instant),
    Resources(Result<Box<ResourceSnapshot>, Failure>),
    Network(Result<Box<LiveView>, Failure>),
    Targets(Result<Vec<TargetStatus>, Failure>),
    Alerts(Result<Vec<AlertRecord>, Failure>),
    Events(Result<Vec<EventRecord>, Failure>),
    Installs(Result<Vec<InstallEvent>, Failure>),
    Open(Route),
    Zen(bool),
}

impl State {
    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            client: OverviewClient::new(ctx.host.clone()),
            subs: Subscriptions::default(),
            resources: Feed::default(),
            network: Feed::default(),
            targets: Feed::default(),
            alerts: Feed::default(),
            events: Feed::default(),
            installs: Feed::default(),
            targets_loaded: None,
            zen: ctx.ui.ui_state_bool(OVERVIEW_ZEN, ZEN_DEFAULT),
            cpu: Tile::new("CPU", Route::Resources, Visual::gauge()),
            memory: Tile::new("Memory", Route::Resources, Visual::gauge()),
            disk: Tile::new("Disk activity", Route::Resources, Visual::gauge()),
            space: Tile::new("Disk space", Route::Resources, Visual::bar()),
            network_tile: Tile::new("Network", Route::Network, Visual::spark()),
            reachability: Tile::new("Reachability", Route::Reachability, Visual::bar()),
        }
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Mode { connected, visible } => self.on_mode(connected, visible, ctx),
            Message::Pillar(event) => self.on_pillar(event, ctx),
            Message::Pulse(_) => Task::none(),
            Message::Resources(result) => {
                absorb(&mut self.resources, result.map(|boxed| *boxed));
                self.refresh_resource_tiles(ctx);
                Task::none()
            }
            Message::Network(result) => {
                absorb(&mut self.network, result.map(Into::into));
                self.refresh_network_tile(ctx);
                Task::none()
            }
            Message::Targets(result) => {
                absorb(&mut self.targets, result);
                self.refresh_reachability_tile(ctx);
                Task::none()
            }
            Message::Alerts(result) => {
                absorb(&mut self.alerts, result);
                Task::none()
            }
            Message::Events(result) => {
                absorb(&mut self.events, result);
                Task::none()
            }
            Message::Installs(result) => {
                absorb(&mut self.installs, result);
                Task::none()
            }
            Message::Open(route) => {
                ctx.navigate(route);
                Task::none()
            }
            Message::Zen(on) => {
                self.zen = on;
                ctx.set_ui_state(OVERVIEW_ZEN, on, ZEN_DEFAULT);
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Element<'a, Message> {
        view::screen(self, ctx)
    }

    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let connected = matches!(ctx.connection, ConnectionStatus::Connected { .. });
        let visible = Self::shown(ctx);
        let pulse = if self.frame_demand(ctx) == FrameDemand::Slow {
            iced::time::every(SLOW_PULSE).map(Message::Pulse)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            Subscription::run_with((connected, visible), mode_changes),
            pulse,
        ])
    }

    /// Whether the screen needs the shell's frame stream; tile easing is paced by the canvases
    /// and a loading skeleton pulses on its own timer, so it never does.
    pub fn wants_frames(&self, _ctx: &AppCtx) -> bool {
        false
    }

    /// The screen is on the Overview route in a visible main window.
    fn shown(ctx: &AppCtx) -> bool {
        ctx.route == Route::Overview && ctx.main_visible
    }

    fn frame_demand(&self, ctx: &AppCtx) -> FrameDemand {
        FrameDemand::decide(
            Self::shown(ctx),
            ctx.clock.reduced(),
            matches!(ctx.connection, ConnectionStatus::Connected { .. }),
            self.any_loading(),
        )
    }

    fn tiles(&self) -> impl Iterator<Item = &Tile> {
        [
            &self.cpu,
            &self.memory,
            &self.disk,
            &self.space,
            &self.network_tile,
            &self.reachability,
        ]
        .into_iter()
    }

    fn any_loading(&self) -> bool {
        self.tiles().any(Tile::is_loading)
            || self.alerts.loading
            || self.events.loading
            || self.installs.loading
    }

    fn on_mode(&mut self, connected: bool, visible: bool, ctx: &mut AppCtx) -> Task<Message> {
        for slot in self.subs.ids() {
            if let Some(id) = slot.take() {
                self.client.unsubscribe(id);
            }
        }
        if !connected {
            let away = Failure::NotConnected.message();
            self.network.degrade(away.clone());
            self.resources.degrade(away.clone());
            self.targets.degrade(away.clone());
            self.alerts.degrade(away.clone());
            self.events.degrade(away.clone());
            self.installs.degrade(away);
            self.refresh_all_tiles(ctx);
            return Task::none();
        }
        if !visible {
            return Task::none();
        }

        let _guard = ctx.runtime.enter();
        self.subs.resources = self.client.subscribe_resources(OWNER);
        self.subs.network = self.client.subscribe_network(OWNER);
        self.subs.runs = self.client.subscribe_runs(OWNER);
        self.subs.alerts = self.client.subscribe_alerts(OWNER);
        self.subs.events = self.client.subscribe_events(OWNER);
        self.subs.installs = self.client.subscribe_installs(OWNER);
        self.reload_everything()
    }

    fn reload_everything(&mut self) -> Task<Message> {
        Task::batch([
            Task::perform(self.client.clone().resource_snapshot(), |result| {
                Message::Resources(result.map(Box::new))
            }),
            Task::perform(self.client.clone().network_live(), |result| {
                Message::Network(result.map(Box::new))
            }),
            self.reload_targets(),
            self.reload_alerts(),
            self.reload_events(),
            self.reload_installs(),
        ])
    }

    fn on_pillar(&mut self, event: PillarEvent, ctx: &mut AppCtx) -> Task<Message> {
        if event.is_resync() {
            // Hidden or off-route the subscriptions are closed and showing reloads everything.
            return if Self::shown(ctx) {
                self.reload_everything()
            } else {
                Task::none()
            };
        }
        let id = Some(event.subscription);
        if id == self.subs.resources {
            match StreamMessage::<resources::Event>::parse(&event.data) {
                StreamMessage::Event(resources::Event::Snapshot(snapshot)) => {
                    self.resources.set(*snapshot);
                }
                other => absorb_stream(&mut self.resources, other),
            }
            self.refresh_resource_tiles(ctx);
        } else if id == self.subs.network {
            match StreamMessage::<network::Event>::parse(&event.data) {
                StreamMessage::Event(network::Event::Live(live)) => self.network.set(live),
                StreamMessage::Event(_) | StreamMessage::Ignored => {}
                other => absorb_stream(&mut self.network, other),
            }
            self.refresh_network_tile(ctx);
        } else if id == self.subs.runs {
            let due = self
                .targets_loaded
                .is_none_or(|at| at.elapsed() >= TARGET_RELOAD_GAP);
            if due
                && matches!(
                    StreamMessage::<serde::de::IgnoredAny>::parse(&event.data),
                    StreamMessage::Event(_)
                )
            {
                return self.reload_targets();
            }
        } else if id == self.subs.alerts {
            if matches!(
                StreamMessage::<serde::de::IgnoredAny>::parse(&event.data),
                StreamMessage::Event(_)
            ) {
                return self.reload_alerts();
            }
        } else if id == self.subs.events {
            if let StreamMessage::Event(parsed) =
                StreamMessage::<events_proto::Event>::parse(&event.data)
            {
                if event_reloads_recent(&parsed, now_unix_ms()) {
                    return self.reload_events();
                }
            }
        } else if id == self.subs.installs
            && matches!(
                StreamMessage::<serde::de::IgnoredAny>::parse(&event.data),
                StreamMessage::Event(_)
            )
        {
            return self.reload_installs();
        }
        Task::none()
    }

    fn reload_targets(&mut self) -> Task<Message> {
        self.targets_loaded = Some(Instant::now());
        Task::perform(self.client.clone().targets(), Message::Targets)
    }

    fn reload_alerts(&self) -> Task<Message> {
        Task::perform(self.client.clone().alerts(), Message::Alerts)
    }

    fn reload_events(&self) -> Task<Message> {
        Task::perform(self.client.clone().events(), Message::Events)
    }

    fn reload_installs(&self) -> Task<Message> {
        Task::perform(self.client.clone().install_events(), Message::Installs)
    }

    fn refresh_all_tiles(&mut self, ctx: &AppCtx) {
        self.refresh_resource_tiles(ctx);
        self.refresh_network_tile(ctx);
        self.refresh_reachability_tile(ctx);
    }

    fn refresh_resource_tiles(&mut self, ctx: &AppCtx) {
        let disk = ctx.ui.overview_disk.as_deref();
        self.cpu.apply(tiles::cpu_tile(&self.resources), &ctx.clock);
        self.memory
            .apply(tiles::memory_tile(&self.resources), &ctx.clock);
        self.disk
            .apply(tiles::disk_tile(&self.resources, disk), &ctx.clock);
        self.space
            .apply(tiles::disk_space_tile(&self.resources, disk), &ctx.clock);
    }

    fn refresh_network_tile(&mut self, ctx: &AppCtx) {
        self.network_tile.apply(
            tiles::network_tile(&self.network, ctx.ui.network_rate_unit),
            &ctx.clock,
        );
    }

    fn refresh_reachability_tile(&mut self, ctx: &AppCtx) {
        self.reachability
            .apply(tiles::reachability_tile(&self.targets), &ctx.clock);
    }
}

/// Folds a one-shot read into its feed.
fn absorb<T>(feed: &mut Feed<T>, result: Result<T, Failure>) {
    match result {
        Ok(data) => feed.set(data),
        Err(failure) if failure.is_unavailable() => feed.degrade(failure.message()),
        Err(failure) => feed.fail(failure.message()),
    }
}

/// Folds a non-data stream message into its feed.
fn absorb_stream<E, T>(feed: &mut Feed<T>, message: StreamMessage<E>) {
    match message {
        StreamMessage::Degraded(_) => feed.degrade(Failure::NotConnected.message()),
        StreamMessage::Error(failure) if failure.is_unavailable() => {
            feed.degrade(failure.message());
        }
        StreamMessage::Error(failure) => feed.fail(failure.message()),
        StreamMessage::Event(_) | StreamMessage::Ignored => {}
    }
}

/// Emits the mode once when the subscription starts and again whenever it changes.
fn mode_changes(key: &(bool, bool)) -> impl Stream<Item = Message> + use<> {
    let (connected, visible) = *key;
    stream::once(std::future::ready(Message::Mode { connected, visible })).chain(stream::pending())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::{Animate, MotionClock};

    fn state() -> (tokio::runtime::Runtime, AppCtx, State) {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let ctx = AppCtx::detached(runtime.handle().clone());
        let state = State::new(&ctx);
        (runtime, ctx, state)
    }

    #[test]
    fn the_zen_toggle_persists_and_is_restored() {
        let (_runtime, mut ctx, mut state) = state();
        assert!(!state.zen);
        let _ = state.update(Message::Zen(true), &mut ctx);
        assert!(state.zen);
        assert!(ctx.ui.ui_state_bool(OVERVIEW_ZEN, ZEN_DEFAULT));
        assert!(State::new(&ctx).zen);
        let _ = state.update(Message::Zen(false), &mut ctx);
        assert!(!ctx.ui.ui_state.contains_key(OVERVIEW_ZEN));
        assert!(!State::new(&ctx).zen);
    }

    #[test]
    fn both_layouts_build_with_and_without_data() {
        let (_runtime, mut ctx, mut state) = state();
        state.alerts.set(Vec::new());
        state.events.set(Vec::new());
        state.installs.set(Vec::new());
        for zen in [false, true] {
            let _ = state.update(Message::Zen(zen), &mut ctx);
            let _ = state.view(&ViewCtx::new(&ctx));
        }
        state.events.set(vec![event_record(2), event_record(1)]);
        for zen in [false, true] {
            let _ = state.update(Message::Zen(zen), &mut ctx);
            let _ = state.view(&ViewCtx::new(&ctx));
        }
        state.events.degrade(Failure::NotConnected.message());
        for zen in [false, true] {
            let _ = state.update(Message::Zen(zen), &mut ctx);
            let _ = state.view(&ViewCtx::new(&ctx));
        }
    }

    fn event_record(id: i64) -> EventRecord {
        EventRecord {
            id,
            ts_unix_ms: 1_000 * id,
            kind: events_proto::EventKind::InstallAdded,
            criticality: events_proto::Criticality::Notify,
            title: "title".into(),
            summary: format!("event {id}"),
            details: None,
            source_ref: None,
            dedup_key: None,
            read: false,
            fields: Vec::new(),
            path: None,
        }
    }

    #[test]
    fn zen_shows_one_item_per_list() {
        assert_eq!(recent::ZEN_RECENT_LIMIT, 1);
    }

    #[test]
    fn zen_tiles_request_no_frames() {
        let (_runtime, mut ctx, mut state) = state();
        ctx.route = Route::Overview;
        let _ = state.update(Message::Zen(true), &mut ctx);
        assert!(!state.wants_frames(&ctx));
    }

    #[test]
    fn a_hidden_main_window_does_not_show_the_screen() {
        let (_runtime, mut ctx, state) = state();
        ctx.route = Route::Overview;
        ctx.main_visible = true;
        assert!(State::shown(&ctx));
        ctx.main_visible = false;
        assert!(!State::shown(&ctx));
        assert_eq!(state.frame_demand(&ctx), FrameDemand::None);
        assert!(!state.wants_frames(&ctx));
        ctx.main_visible = true;
        ctx.route = Route::Resources;
        assert!(!State::shown(&ctx));
    }

    #[test]
    fn a_lagged_subscription_reloads_the_shown_screen_and_not_a_hidden_one() {
        let (_runtime, mut ctx, mut state) = state();
        ctx.route = Route::Overview;
        ctx.main_visible = false;
        let hidden = state.on_pillar(PillarEvent::resync(), &mut ctx);
        assert_eq!(hidden.units(), 0);
        ctx.main_visible = true;
        let shown = state.on_pillar(PillarEvent::resync(), &mut ctx);
        assert!(shown.units() > 0);
        assert!(state.targets_loaded.is_some());
    }

    #[test]
    fn reads_fold_into_feeds() {
        let mut feed: Feed<u8> = Feed::default();
        absorb(&mut feed, Ok(3));
        assert_eq!(feed.data, Some(3));
        absorb(&mut feed, Err(Failure::Failed("boom".into())));
        assert_eq!(feed.data, Some(3));
        assert_eq!(feed.error, Some(Failure::Failed("boom".into()).message()));
        absorb(&mut feed, Err(Failure::NotConnected));
        assert_eq!(feed.data, None);
        assert_eq!(feed.unknown_reason(), Failure::NotConnected.message());
    }

    #[test]
    fn loading_without_an_agent_requests_no_frames() {
        assert_eq!(
            FrameDemand::decide(true, false, false, true),
            FrameDemand::None
        );
    }

    #[test]
    fn loading_with_an_agent_pulses_slowly() {
        assert_eq!(
            FrameDemand::decide(true, false, true, true),
            FrameDemand::Slow
        );
        assert!(SLOW_PULSE >= Duration::from_millis(250));
    }

    #[test]
    fn reduced_motion_and_hidden_screens_request_no_frames() {
        assert_eq!(
            FrameDemand::decide(true, true, true, true),
            FrameDemand::None
        );
        assert_eq!(
            FrameDemand::decide(false, false, true, true),
            FrameDemand::None
        );
    }

    #[test]
    fn a_retargeted_tile_eases_without_the_shell_frame_stream() {
        let (_runtime, mut ctx, mut state) = state();
        ctx.route = Route::Overview;
        ctx.main_visible = true;
        let reading = |reading| tiles::TileView {
            value: Some(format!("{reading}%")),
            detail: None,
            tone: crate::kit::badge::Tone::Neutral,
            reason: None,
            loading: false,
            reading: Some(reading),
        };
        let clock = MotionClock::new(Instant::now(), false);
        for tile in [&mut state.cpu, &mut state.space, &mut state.network_tile] {
            tile.apply(reading(10.0), &clock);
        }
        let settled = MotionClock::new(clock.now() + Duration::from_secs(1), false);
        for tile in [&mut state.cpu, &mut state.space, &mut state.network_tile] {
            tile.apply(reading(80.0), &settled);
        }
        let mid = MotionClock::new(settled.now() + Duration::from_millis(100), false);
        assert!(
            state.tiles().any(|tile| tile.is_animating(&mid)),
            "the retarget must be easing for this test to mean anything"
        );
        ctx.clock = mid;
        assert!(!state.wants_frames(&ctx));
        assert_eq!(state.frame_demand(&ctx), FrameDemand::None);
    }

    #[test]
    fn reduced_motion_snaps_the_tiles_to_the_target() {
        let (_runtime, _ctx, mut state) = state();
        let reduced = MotionClock::new(Instant::now(), true);
        let view = tiles::TileView {
            value: Some("80%".into()),
            detail: None,
            tone: crate::kit::badge::Tone::Danger,
            reason: None,
            loading: false,
            reading: Some(80.0),
        };
        state.cpu.apply(view, &reduced);
        assert!(!state.cpu.is_animating(&reduced));
    }

    #[test]
    fn stream_degradation_clears_the_feed() {
        let mut feed = Feed::with_data(1_u8);
        absorb_stream(&mut feed, StreamMessage::<u8>::Degraded("no agent".into()));
        assert_eq!(feed.data, None);
        assert_eq!(feed.degraded, Some(Failure::NotConnected.message()));
    }
}
