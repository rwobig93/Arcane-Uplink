//! Subscriptions and live pillar events: activity tracking, the Runs and Events topics, and
//! whether the screen needs animation frames.

use std::time::Duration;

use iced::futures::{stream, Stream, StreamExt};
use iced::{keyboard, Subscription, Task};
use uplink_proto::client::ConnectionStatus;
use uplink_proto::reachability::{Event, ProbeRun, ReachabilityEventRecord, TargetState, Topic};

use super::client::{Failure, StreamMessage};
use super::model::incident_events::live_incident_record;
use super::{Loadable, Message, State, HISTORY_TAB, OWNER, PATH_TAB, STATUS_TAB};
use crate::features::Route;
use crate::kit::modal;
use crate::kit::table::TableKey;
use crate::motion::{Animate, MotionClock};
use crate::shell::ctx::AppCtx;
use crate::shell::pillar::PillarEvent;

/// Redraw pace of the status dot of a down target, about 15 fps.
const STATUS_PULSE: Duration = Duration::from_millis(66);

impl State {
    pub fn subscription(&self, ctx: &AppCtx) -> Subscription<Message> {
        let connected = matches!(ctx.connection, ConnectionStatus::Connected { .. });
        let visible = Self::shown(ctx);
        let pulse = if visible && self.pulses_status(&ctx.clock) {
            iced::time::every(STATUS_PULSE).map(Message::Pulse)
        } else {
            Subscription::none()
        };
        let escape = if self.listens_for_escape() {
            iced::event::listen_with(escape_pressed)
        } else {
            Subscription::none()
        };
        let hop_keys = if visible && self.hop_table_has_keyboard() {
            iced::event::listen_with(hop_key_pressed)
        } else {
            Subscription::none()
        };
        Subscription::batch([
            Subscription::run_with((connected, visible), activity_changes),
            pulse,
            escape,
            hop_keys,
        ])
    }

    /// The screen is on the Reachability route in a visible main window.
    fn shown(ctx: &AppCtx) -> bool {
        ctx.route == Route::Reachability && ctx.main_visible
    }

    /// Whether a down target's status dot pulses; it redraws on its own timer rather than
    /// holding the shell's frame stream.
    fn pulses_status(&self, clock: &MotionClock) -> bool {
        self.tabs.selected() == STATUS_TAB && !clock.reduced() && self.has_down_target()
    }

    /// Whether a dialog is open that Escape dismisses.
    pub(super) fn listens_for_escape(&self) -> bool {
        self.editor.is_some()
            || self.pending_delete.is_some()
            || self.hop_detail.is_some()
            || self.incident_detail.is_some()
            || self.path_history.is_open()
    }

    /// Whether the shown screen moves.
    pub fn wants_frames(&self, ctx: &AppCtx) -> bool {
        Self::shown(ctx) && self.needs_frames(&ctx.clock)
    }

    pub(super) fn needs_frames(&self, clock: &MotionClock) -> bool {
        if self.tabs.is_animating(clock) {
            return true;
        }
        match self.tabs.selected() {
            PATH_TAB => self.path_graph.needs_frames(clock),
            HISTORY_TAB => clock.any_active([
                &self.latency_chart as &dyn Animate,
                &self.loss_chart,
                &self.hop_latency_chart,
                &self.hop_loss_chart,
            ]),
            _ => false,
        }
    }

    pub(super) fn has_down_target(&self) -> bool {
        self.targets
            .ready()
            .is_some_and(|t| t.iter().any(|s| s.state == TargetState::Down))
    }

    pub(super) fn on_activity(
        &mut self,
        connected: bool,
        visible: bool,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let changed = connected != self.connected || visible != self.visible;
        self.connected = connected;
        self.visible = visible;
        if !changed {
            return Task::none();
        }
        self.close_subscriptions();
        if !visible {
            return Task::none();
        }
        if connected {
            let _guard = ctx.runtime.enter();
            self.runs_sub = self
                .client
                .subscribe(OWNER, &Topic::Runs { target_id: None });
            self.events_sub = self.client.subscribe(OWNER, &Topic::Events);
            self.live_problem = None;
        }
        self.reload_all()
    }

    pub(super) fn close_subscriptions(&mut self) {
        for id in [self.runs_sub.take(), self.events_sub.take()]
            .into_iter()
            .flatten()
        {
            self.client.unsubscribe(id);
        }
    }

    pub(super) fn on_pillar(&mut self, event: PillarEvent, ctx: &mut AppCtx) -> Task<Message> {
        if event.is_resync() {
            // Hidden or off-route the subscriptions are closed and showing reloads everything.
            return if Self::shown(ctx) && self.visible {
                self.reload_all()
            } else {
                Task::none()
            };
        }
        let from_runs = self.runs_sub == Some(event.subscription);
        let from_events = self.events_sub == Some(event.subscription);
        if !from_runs && !from_events {
            return Task::none();
        }
        match StreamMessage::parse(&event.data) {
            StreamMessage::Event(Event::Run(run)) if from_runs => {
                self.live_problem = None;
                self.on_run(*run, ctx)
            }
            StreamMessage::Event(event) if from_events => {
                self.live_problem = None;
                match live_incident_record(&event) {
                    Some(record) => {
                        let record = record.clone();
                        self.on_incident(&record, ctx)
                    }
                    // A legacy payload has no summary to render: refetch instead.
                    None => {
                        let mut tasks = vec![self.load_incidents()];
                        if let Some(id) = self.selected.clone() {
                            self.context.reset(Some(id.clone()));
                            tasks.push(self.load_path(id));
                        }
                        Task::batch(tasks)
                    }
                }
            }
            StreamMessage::Degraded(_) => {
                self.live_problem = Some(Failure::NotConnected.message());
                Task::none()
            }
            StreamMessage::Error(failure) => {
                self.live_problem = Some(failure.message());
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub(super) fn on_run(&mut self, run: ProbeRun, ctx: &mut AppCtx) -> Task<Message> {
        if let Loadable::Ready(targets) = &mut self.targets {
            if let Some(status) = targets.iter_mut().find(|s| s.target.id == run.target_id) {
                status.last_run = Some(run.clone());
            }
        }
        let mut tasks = vec![self.reload_targets()];
        if self.selected.as_deref() == Some(run.target_id.as_str()) {
            let target_id = run.target_id.clone();
            self.latest_run = Some(run);
            self.refresh_hop_choices();
            self.recompute_path(&ctx.clock);
            tasks.push(self.refresh_rolling_hops(target_id));
        }
        Task::batch(tasks)
    }

    pub(super) fn on_incident(
        &mut self,
        record: &ReachabilityEventRecord,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        self.incidents.append(record);
        if self.context.append(record) {
            self.recompute_path(&ctx.clock);
        }
        self.reload_targets()
    }
}

fn hop_key_pressed(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    if status == iced::event::Status::Captured {
        return None;
    }
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) => {
            TableKey::from_key(&key).map(Message::HopTableKey)
        }
        _ => None,
    }
}

fn escape_pressed(
    event: iced::Event,
    _status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { key, .. })
            if modal::is_escape(&key) =>
        {
            Some(Message::Escape)
        }
        _ => None,
    }
}

/// Emits the activity once when the subscription starts and again whenever it flips.
fn activity_changes(activity: &(bool, bool)) -> impl Stream<Item = Message> + use<> {
    let (connected, visible) = *activity;
    stream::once(std::future::ready(Message::Activity { connected, visible }))
        .chain(stream::pending())
}
