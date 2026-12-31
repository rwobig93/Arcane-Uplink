//! Live resource tabs: Overview (gauges and per-core grid), Temperatures and Waiting, all fed
//! by one shared snapshot subscription.

pub mod buffer;
pub mod client;
mod cpu_sensor_details;
mod cpu_sensor_repair;
mod disk_health;
mod heatmap;
mod hud;
pub mod labels;
pub mod metrics;
mod pressure;
mod temperatures;

use iced::widget::{column, Row};
use iced::{Element, Task};
use uplink_proto::query::TimeRange;
use uplink_proto::resources::{
    Command, CpuSensorStatus, Event, ReadCommand, ResourceCapabilities, ResourceSettings,
    ResourceSnapshot, Response, SeriesHistory, SeriesKey, PILLAR,
};

use self::client::{Failure, ResourcesClient, StreamMessage};
use self::hud::{Reading, Ring, RingKind};
use crate::config::keys::RESOURCES_LIVE_CORES_OPEN;
use crate::features::settings::disk_health_supported;
use crate::features::Route;
use crate::kit::collapsible::UiStateToggle;
use crate::kit::empty_state::EmptyState;
use crate::kit::heatgrid::HeatGridState;
use crate::kit::last_updated::now_ms;
use crate::motion::{Animate, MotionClock};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::shell::destination::Destination;
use crate::shell::pillar::PillarEvent;
use crate::shell::selection::Selection;
use crate::theme::Palette;
use uplink_core::time::now_unix_ms;

pub(crate) const OWNER: &str = "resources";
const GAUGE_SPACING: f32 = 16.0;
const CORES_DEFAULT_OPEN: bool = false;

/// State of the snapshot feed itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Feed {
    Loading,
    Live,
    Degraded(String),
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum Message {
    Pillar(PillarEvent),
    Seeded {
        kind: RingKind,
        key: SeriesKey,
        result: Result<SeriesHistory, Failure>,
    },
    ToggleCores(UiStateToggle),
    CheckAgain,
    Repair(cpu_sensor_repair::RepairMessage),
    Details(cpu_sensor_details::DetailsMessage),
    HowTo(temperatures::HowToMessage),
    Rechecked(Result<Box<CpuSensorStatus>, Failure>),
    SnapshotRechecked(Result<Box<ResourceSnapshot>, Failure>),
    Pressure(pressure::Message),
    /// The resources settings, which say whether disk health is on.
    Settings(Result<ResourceSettings, Failure>),
    OpenDiskHealthSettings,
}

/// One-off snapshot read; its capabilities say whether the agent can read temperatures now.
async fn read_snapshot(client: ResourcesClient) -> Result<Box<ResourceSnapshot>, Failure> {
    match client.call(Command::Read(ReadCommand::Snapshot)).await? {
        Response::Snapshot(snapshot) => Ok(snapshot),
        other => Err(Failure::unexpected(PILLAR, &other)),
    }
}

async fn read_settings(client: ResourcesClient) -> Result<ResourceSettings, Failure> {
    match client.call(Command::Read(ReadCommand::Settings)).await? {
        Response::Settings(settings) => Ok(settings),
        other => Err(Failure::unexpected(PILLAR, &other)),
    }
}

#[derive(Debug)]
pub struct State {
    client: ResourcesClient,
    subscription: Option<u64>,
    feed: Feed,
    snapshot: Option<Box<ResourceSnapshot>>,
    received_ms: Option<u64>,
    rings: Vec<Ring>,
    heat: HeatGridState,
    pressure: pressure::State,
    repair: cpu_sensor_repair::CpuSensorRepair,
    check: cpu_sensor_repair::CheckPhase,
    details: cpu_sensor_details::CpuSensorDetails,
    how_to_enable: temperatures::HowToEnable,
    disk_health_on: bool,
}

impl State {
    /// A sensor dialog is open or a repair is running.
    pub fn blocks_restart(&self) -> bool {
        self.repair.busy() || self.details.is_open() || self.how_to_enable.is_open()
    }

    pub fn new(ctx: &AppCtx) -> Self {
        Self {
            client: ResourcesClient::new(ctx.host.clone()),
            subscription: None,
            feed: Feed::Loading,
            snapshot: None,
            received_ms: None,
            rings: RingKind::ALL.into_iter().map(Ring::new).collect(),
            heat: HeatGridState::new(),
            pressure: pressure::State::new(),
            repair: Default::default(),
            check: Default::default(),
            details: Default::default(),
            how_to_enable: Default::default(),
            disk_health_on: false,
        }
    }

    pub fn client(&self) -> &ResourcesClient {
        &self.client
    }

    pub fn snapshot(&self) -> Option<&ResourceSnapshot> {
        self.snapshot.as_deref()
    }

    pub fn received_ms(&self) -> Option<u64> {
        self.received_ms
    }

    pub fn capabilities(&self) -> Option<&ResourceCapabilities> {
        self.snapshot().map(|s| &s.capabilities)
    }

    /// Opens or closes the snapshot subscription; the feed is only live while the screen is
    /// visible and the agent is connected.
    pub fn set_active(&mut self, active: bool, ctx: &AppCtx) {
        if !active {
            if let Some(id) = self.subscription.take() {
                self.client.unsubscribe(id);
            }
            return;
        }
        if self.subscription.is_some() {
            return;
        }
        let _guard = ctx.runtime.enter();
        match self.client.subscribe_snapshots(OWNER) {
            Ok(id) => {
                self.subscription = Some(id);
                for ring in &mut self.rings {
                    ring.invalidate_seed();
                }
                if self.snapshot.is_none() {
                    self.feed = Feed::Loading;
                }
            }
            Err(failure) => self.fail(failure),
        }
    }

    /// Loads the pressure history charts; called when the Pressure tab opens.
    pub fn load_pressure(&mut self) -> Task<Message> {
        self.pressure.load(&self.client).map(Message::Pressure)
    }

    /// Reads whether disk health is on; called when the screen is shown, after a change there.
    pub fn load_settings(&self) -> Task<Message> {
        Task::perform(read_settings(self.client.clone()), Message::Settings)
    }

    pub fn update(&mut self, message: Message, ctx: &mut AppCtx) -> Task<Message> {
        match message {
            Message::Pillar(event) => self.on_pillar(event, ctx),
            Message::Seeded { kind, key, result } => {
                self.on_seeded(kind, &key, result, &ctx.clock);
                Task::none()
            }
            Message::ToggleCores(toggle) => {
                UiStateToggle::apply(ctx, &toggle, CORES_DEFAULT_OPEN);
                Task::none()
            }
            Message::CheckAgain => self.check_again(),
            Message::Repair(message) => {
                if let cpu_sensor_repair::RepairMessage::Probed {
                    result: Ok(status), ..
                } = &message
                {
                    self.store_cpu_sensor((**status).clone());
                }
                let status = self
                    .snapshot
                    .as_deref()
                    .and_then(|snapshot| snapshot.capabilities.cpu_sensor.as_ref());
                self.repair
                    .update(message, status, &self.client)
                    .map(Message::Repair)
            }
            Message::Details(message) => self.details.update(message, ctx).map(Message::Details),
            Message::HowTo(message) => {
                let remedy = self.offered_remedy();
                self.how_to_enable
                    .update(message, remedy.as_ref(), ctx)
                    .map(Message::HowTo)
            }
            Message::Rechecked(result) => {
                self.check = cpu_sensor_repair::CheckPhase::of_result(&result);
                match result {
                    Ok(status) => self.store_cpu_sensor(*status),
                    Err(failure) => {
                        ctx.toast_failure("Could not check the CPU sensor", &failure);
                    }
                }
                Task::none()
            }
            // A failed re-read keeps what the live feed last showed.
            Message::SnapshotRechecked(result) => match result {
                Ok(snapshot) => self.ingest(snapshot, ctx),
                Err(_) => Task::none(),
            },
            Message::Pressure(message) => self
                .pressure
                .update(message, &self.client, &ctx.clock)
                .map(Message::Pressure),
            Message::Settings(result) => {
                if let Ok(settings) = result {
                    self.disk_health_on = settings.smart_enabled;
                }
                Task::none()
            }
            Message::OpenDiskHealthSettings => {
                let settings = Destination::with_tab(Route::Settings, "data")
                    .with_selection(Selection::parse("focus=disk-health"));
                ctx.navigate_destination(settings);
                Task::none()
            }
        }
    }

    fn on_pillar(&mut self, event: PillarEvent, ctx: &AppCtx) -> Task<Message> {
        if self.subscription != Some(event.subscription) {
            return Task::none();
        }
        match StreamMessage::parse(&event.data) {
            StreamMessage::Event(Event::Snapshot(snapshot)) => self.ingest(snapshot, ctx),
            StreamMessage::Degraded(_) => {
                self.fail(Failure::NotConnected);
                Task::none()
            }
            StreamMessage::Error(failure) => {
                self.fail(failure);
                Task::none()
            }
            StreamMessage::Ignored => Task::none(),
        }
    }

    fn fail(&mut self, failure: Failure) {
        self.snapshot = None;
        self.feed = if failure.is_unavailable() {
            Feed::Degraded(failure.message())
        } else {
            Feed::Failed(failure.message())
        };
    }

    fn ingest(&mut self, snapshot: Box<ResourceSnapshot>, ctx: &AppCtx) -> Task<Message> {
        let clock = ctx.clock;
        let disk = ctx.ui.overview_disk.as_deref();
        for ring in &mut self.rings {
            let reading = Reading::of(ring.kind(), &snapshot, disk);
            ring.observe(reading, snapshot.ts_unix_ms, &clock);
        }
        self.heat
            .set(&heatmap::loads(&snapshot.cpu.per_core_pct), &clock);
        self.pressure.set_availability(
            snapshot.capabilities.pressure_available,
            snapshot.capabilities.pressure_requires.as_deref(),
        );
        self.pressure.observe(snapshot.pressure.as_ref(), &clock);
        self.received_ms = Some(now_ms());
        self.feed = Feed::Live;
        let cpu_sensor = snapshot.capabilities.cpu_sensor.as_ref();
        self.repair.observe(cpu_sensor);
        self.details.sync(cpu_sensor);
        self.snapshot = Some(snapshot);
        self.seed_requests()
    }

    /// `Check again`: makes the agent probe the CPU package sensor now. An agent without the
    /// sensor status (Linux, or an older service) gets the plain snapshot read instead.
    fn check_again(&mut self) -> Task<Message> {
        if self.check.checking() {
            return Task::none();
        }
        let has_status = self
            .snapshot()
            .is_some_and(|snapshot| snapshot.capabilities.cpu_sensor.is_some());
        if !has_status {
            return Task::perform(
                read_snapshot(self.client.clone()),
                Message::SnapshotRechecked,
            );
        }
        self.check = cpu_sensor_repair::CheckPhase::Checking;
        Task::perform(self.client.clone().probe_cpu_sensor(), |result| {
            Message::Rechecked(result.map(Box::new))
        })
    }

    /// Replaces the held snapshot's sensor status, so the panel updates before the next push.
    fn store_cpu_sensor(&mut self, status: CpuSensorStatus) {
        self.repair.observe(Some(&status));
        self.details.sync(Some(&status));
        if let Some(snapshot) = self.snapshot.as_mut() {
            snapshot.capabilities.cpu_sensor = Some(status);
        }
    }

    /// The remedy the Temperatures tab offers right now.
    fn offered_remedy(&self) -> Option<uplink_proto::resources::CpuSensorRemedy> {
        let status = self
            .snapshot()
            .and_then(|s| s.capabilities.cpu_sensor.as_ref())?;
        self.repair.remedy_for(status)
    }

    /// History requests for rings whose series has not been fetched yet.
    fn seed_requests(&mut self) -> Task<Message> {
        let now = now_unix_ms();
        let window = TimeRange::new(now - buffer::WINDOW_MS, now);
        let mut tasks = Vec::new();
        for ring in &mut self.rings {
            let Some(key) = ring.take_seed_request() else {
                continue;
            };
            let kind = ring.kind();
            let request = key.clone();
            tasks.push(Task::perform(
                self.client.clone().history(request, window, 300),
                move |result| Message::Seeded {
                    kind,
                    key: key.clone(),
                    result,
                },
            ));
        }
        Task::batch(tasks)
    }

    fn on_seeded(
        &mut self,
        kind: RingKind,
        key: &SeriesKey,
        result: Result<SeriesHistory, Failure>,
        clock: &MotionClock,
    ) {
        // A failed history request leaves the sparkline live-only.
        let Ok(history) = result else { return };
        let memory_total = self
            .snapshot()
            .map_or(0, |snapshot| snapshot.memory.total_bytes);
        let points: Vec<(i64, f32)> = history
            .points
            .iter()
            .filter_map(|point| {
                let value = match kind {
                    RingKind::Memory if memory_total > 0 => {
                        point.value / memory_total as f64 * 100.0
                    }
                    RingKind::Memory => return None,
                    _ => point.value,
                };
                value
                    .is_finite()
                    .then(|| (point.ts_unix_ms, value.clamp(0.0, 100.0) as f32))
            })
            .collect();
        if let Some(ring) = self.rings.iter_mut().find(|ring| ring.kind() == kind) {
            ring.apply_seed(key, &points, clock);
        }
    }

    pub fn is_animating(&self, clock: &MotionClock) -> bool {
        self.rings.iter().any(|ring| ring.is_animating(clock))
            || self.heat.is_animating(clock)
            || self.pressure.is_animating(clock)
    }

    pub fn overview<'a>(&'a self, p: Palette, ctx: &ViewCtx) -> Element<'a, Message> {
        let clock = ctx.clock;
        let Some(snapshot) = self.snapshot() else {
            return self.feed_empty_state("Loading live data...", "Live data unavailable", p);
        };
        let cards = self
            .rings
            .iter()
            .filter(|ring| ring.visible())
            .map(|ring| ring.view(p, clock));
        let hud = Row::with_children(cards)
            .spacing(GAUGE_SPACING)
            .wrap()
            .vertical_spacing(GAUGE_SPACING);
        let disk_problem = disk_health::problem(snapshot, self.disk_health_on)
            .filter(|_| disk_health_supported(ctx.connection));
        column![
            hud,
            heatmap::view(
                &self.heat,
                ctx.config
                    .ui_state_bool(RESOURCES_LIVE_CORES_OPEN, CORES_DEFAULT_OPEN),
                Message::ToggleCores,
                p,
                clock,
            ),
        ]
        .extend(disk_health::view(
            snapshot,
            disk_problem,
            Message::OpenDiskHealthSettings,
            p,
        ))
        .spacing(16)
        .into()
    }

    /// The "How to enable" dialog of the Temperatures tab.
    pub fn dialog<'a>(&'a self, p: Palette) -> Option<Element<'a, Message>> {
        self.how_to_enable.dialog(Message::HowTo, p)
    }

    #[cfg(test)]
    pub fn open_test_dialog(&mut self) -> Message {
        Message::HowTo(self.how_to_enable.open_test_dialog())
    }

    pub fn temperatures<'a>(&'a self, p: Palette) -> Element<'a, Message> {
        match self.snapshot() {
            Some(snapshot) => {
                let panels = temperatures::view_with_enable(
                    &snapshot.temperatures,
                    &snapshot.gpus,
                    &snapshot.capabilities,
                    Message::CheckAgain,
                    Some(temperatures::CpuControls {
                        repair: &self.repair,
                        on_repair: Message::Repair,
                        check: &self.check,
                        details: &self.details,
                        on_details: Message::Details,
                        open_how_to: Message::HowTo(temperatures::HowToMessage::Open),
                    }),
                    p,
                );
                panels
            }
            None => self.feed_empty_state("Loading sensor data...", "Sensor data unavailable", p),
        }
    }

    /// Whether the agent's waiting values are estimates rather than kernel pressure.
    pub fn pressure_is_estimate(&self) -> bool {
        self.pressure.is_estimate()
    }

    pub fn pressure<'a>(&'a self, p: Palette, clock: &MotionClock) -> Element<'a, Message> {
        self.pressure.view(p, clock).map(Message::Pressure)
    }

    fn feed_empty_state<'a>(
        &self,
        loading: &'static str,
        unavailable: &'static str,
        p: Palette,
    ) -> Element<'a, Message> {
        match &self.feed {
            Feed::Loading | Feed::Live => EmptyState::new(loading).view(p),
            Feed::Degraded(reason) | Feed::Failed(reason) => EmptyState::new(unavailable)
                .description(reason.clone())
                .view(p),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::features::resources::live::metrics::tests::snapshot;

    fn ctx() -> (tokio::runtime::Runtime, AppCtx) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = AppCtx::detached(runtime.handle().clone());
        (runtime, ctx)
    }

    #[test]
    fn the_disk_health_problem_follows_the_setting_and_leads_to_it() {
        let (runtime, mut ctx) = ctx();
        let _guard = runtime.enter();
        let mut state = State::new(&ctx);
        let settings = ResourceSettings {
            smart_enabled: true,
            ..ResourceSettings::default()
        };
        let _ = state.update(Message::Settings(Ok(settings)), &mut ctx);
        assert!(state.disk_health_on);
        let _ = state.update(Message::Settings(Err(Failure::NotConnected)), &mut ctx);
        assert!(state.disk_health_on, "a failed read keeps what was known");

        let _ = state.update(Message::OpenDiskHealthSettings, &mut ctx);
        assert_eq!(ctx.take_route_request(), Some(Route::Settings));
        let to = ctx.take_tab_request().expect("a destination");
        assert_eq!(to.tab, Some("data"));
        assert_eq!(to.selection.get("focus"), Some("disk-health"));
    }

    #[test]
    fn cores_toggle_persists_and_defaults_closed() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::new(&ctx);
        assert!(!UiStateToggle::is_open(
            &ctx,
            RESOURCES_LIVE_CORES_OPEN,
            CORES_DEFAULT_OPEN
        ));
        let open = UiStateToggle {
            key: RESOURCES_LIVE_CORES_OPEN.into(),
            open: true,
        };
        let _ = state.update(Message::ToggleCores(open), &mut ctx);
        assert!(ctx.ui.ui_state_bool(RESOURCES_LIVE_CORES_OPEN, false));
        let _ = state.overview(ctx.palette(), &ViewCtx::new(&ctx));
        let close = UiStateToggle {
            key: RESOURCES_LIVE_CORES_OPEN.into(),
            open: false,
        };
        let _ = state.update(Message::ToggleCores(close), &mut ctx);
        assert!(!ctx.ui.ui_state.contains_key(RESOURCES_LIVE_CORES_OPEN));
    }

    #[test]
    fn a_snapshot_fills_the_gauges_and_requests_history_once() {
        let (_rt, ctx) = ctx();
        let mut state = State::new(&ctx);
        state.subscription = Some(7);
        let _ = state.ingest(Box::new(snapshot()), &ctx);
        assert_eq!(state.feed, Feed::Live);
        let cpu = state
            .rings
            .iter()
            .find(|r| r.kind() == RingKind::Cpu)
            .unwrap();
        assert_eq!(cpu.value(), Some(10.0));
        assert!(cpu.visible());
        let gpu = state
            .rings
            .iter()
            .find(|r| r.kind() == RingKind::Gpu)
            .unwrap();
        assert!(!gpu.visible());
        assert!(state.received_ms().is_some());
    }

    #[test]
    fn memory_history_is_converted_to_a_percentage() {
        let (_rt, ctx) = ctx();
        let clock = MotionClock::new(Instant::now(), true);
        let mut state = State::new(&ctx);
        state.subscription = Some(1);
        let _ = state.ingest(Box::new(snapshot()), &ctx);
        let key = SeriesKey::new(
            uplink_proto::resources::ResourceMetric::MemoryUsedBytes,
            None,
        );
        let history = SeriesHistory {
            key: key.clone(),
            points: vec![uplink_proto::query::SeriesPoint {
                ts_unix_ms: -1000,
                value: 500.0,
            }],
        };
        state.on_seeded(RingKind::Memory, &key, Ok(history), &clock);
        let memory = state
            .rings
            .iter()
            .find(|r| r.kind() == RingKind::Memory)
            .unwrap();
        assert_eq!(memory.history(), vec![Some(50.0), Some(25.0)]);
    }

    #[test]
    fn check_again_without_a_sensor_status_issues_one_snapshot_read() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::new(&ctx);
        assert_eq!(state.update(Message::CheckAgain, &mut ctx).units(), 1);
        assert!(!state.check.checking());
    }

    #[test]
    fn check_again_probes_once_and_disables_itself_while_in_flight() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::new(&ctx);
        let mut held = snapshot();
        held.capabilities.cpu_sensor = Some(CpuSensorStatus::default());
        let _ = state.ingest(Box::new(held), &ctx);
        assert_eq!(state.update(Message::CheckAgain, &mut ctx).units(), 1);
        assert!(state.check.checking());
        assert_eq!(state.update(Message::CheckAgain, &mut ctx).units(), 0);
    }

    #[test]
    fn a_probe_reply_replaces_the_held_sensor_status() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::new(&ctx);
        let _ = state.ingest(Box::new(snapshot()), &ctx);
        assert_eq!(state.capabilities().unwrap().cpu_sensor, None);
        let status = CpuSensorStatus {
            detail: "PawnIO's device is missing.".into(),
            checked_unix_ms: 5,
            ..CpuSensorStatus::default()
        };
        let _ = state.update(Message::Rechecked(Ok(Box::new(status.clone()))), &mut ctx);
        assert_eq!(state.capabilities().unwrap().cpu_sensor, Some(status));
        assert!(matches!(
            state.check,
            cpu_sensor_repair::CheckPhase::Checked { at_unix_ms: 5, .. }
        ));
    }

    #[test]
    fn a_failed_probe_is_shown_and_toasted_not_dropped() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::new(&ctx);
        let _ = state.ingest(Box::new(snapshot()), &ctx);
        let _ = state.update(Message::Rechecked(Err(Failure::NotConnected)), &mut ctx);
        assert_eq!(
            state.check,
            cpu_sensor_repair::CheckPhase::Failed(Failure::NotConnected.message())
        );
        assert!(!state.check.checking());
        assert_eq!(state.capabilities().unwrap().cpu_sensor, None);
    }

    #[test]
    fn a_snapshot_recheck_replaces_the_snapshot_and_a_failed_one_keeps_it() {
        let (_rt, mut ctx) = ctx();
        let mut state = State::new(&ctx);
        let _ = state.ingest(Box::new(snapshot()), &ctx);
        assert!(!state.capabilities().unwrap().temperatures_available);
        let mut fresh = snapshot();
        fresh.capabilities.temperatures_available = true;
        let _ = state.update(Message::SnapshotRechecked(Ok(Box::new(fresh))), &mut ctx);
        assert!(state.capabilities().unwrap().temperatures_available);
        let _ = state.update(
            Message::SnapshotRechecked(Err(Failure::NotConnected)),
            &mut ctx,
        );
        assert!(state.capabilities().unwrap().temperatures_available);
    }

    #[test]
    fn foreign_subscription_events_are_ignored() {
        let (_rt, ctx) = ctx();
        let mut state = State::new(&ctx);
        state.subscription = Some(1);
        let _ = state.on_pillar(
            PillarEvent {
                subscription: 2,
                data: serde_json::json!({ "kind": "degraded", "reason": "x" }),
            },
            &ctx,
        );
        assert_eq!(state.feed, Feed::Loading);
    }

    #[test]
    fn a_degraded_feed_drops_the_snapshot_instead_of_showing_stale_values() {
        let (_rt, ctx) = ctx();
        let mut state = State::new(&ctx);
        state.subscription = Some(1);
        let _ = state.ingest(Box::new(snapshot()), &ctx);
        let _ = state.on_pillar(
            PillarEvent {
                subscription: 1,
                data: serde_json::json!({ "kind": "degraded", "reason": "paused" }),
            },
            &ctx,
        );
        assert!(state.snapshot().is_none());
        assert_eq!(state.feed, Feed::Degraded(Failure::NotConnected.message()));
    }
}
