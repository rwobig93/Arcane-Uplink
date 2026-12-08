//! Typed access to the `alerts` pillar, plus the read-only lookups of other pillars the rule
//! editor offers as choices.

use std::sync::Arc;

use uplink_host::ipc::HostHandle;
use uplink_proto::alerts::{
    AlertFilter, AlertPage, AlertPageRequest, AlertRecord, AlertState, ChannelConfig, ChannelView,
    Command, ConfigureCommand, Event, QuietHours, ReadCommand, Response, Rule, RuleActivity,
    Secret, Topic, PILLAR,
};
use uplink_proto::network;
use uplink_proto::query::{EventQuery, TimeRange};
use uplink_proto::reachability;
use uplink_proto::resources;

use super::options::{
    app_traffic_to_options, series_descriptors_to_options, target_statuses_to_options, PickOption,
};
pub use crate::client::Failure;
use crate::client::PillarClient;
use uplink_core::time::now_unix_ms;

const HISTORY_LOOKBACK_MS: i64 = 90 * 24 * 60 * 60 * 1000;
const HISTORY_LIMIT: u32 = 200;
/// Alerts shown per page.
pub const PAGE_SIZE: u32 = 25;

/// A command applied to every alert of a selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkOp {
    Acknowledge,
    Snooze { until_unix_ms: i64 },
    Unsnooze,
}

impl BulkOp {
    pub fn command(self, alert_id: i64) -> ConfigureCommand {
        match self {
            Self::Acknowledge => ConfigureCommand::AcknowledgeAlert { alert_id },
            Self::Snooze { until_unix_ms } => ConfigureCommand::SnoozeAlert {
                alert_id,
                until_unix_ms,
            },
            Self::Unsnooze => ConfigureCommand::UnsnoozeAlert { alert_id },
        }
    }
}

/// How many alerts a bulk run changed and which ones the agent refused.
#[derive(Debug, Clone, PartialEq)]
pub struct BulkOutcome {
    pub done: usize,
    pub failed: Vec<(i64, Failure)>,
}

/// Sends one command per alert in ascending id order and carries on after a failure. `send` is the
/// seam a test replaces with a fake agent.
pub async fn run_bulk<F, Fut>(mut ids: Vec<i64>, op: BulkOp, mut send: F) -> BulkOutcome
where
    F: FnMut(ConfigureCommand) -> Fut,
    Fut: std::future::Future<Output = Result<(), Failure>>,
{
    ids.sort_unstable();
    ids.dedup();
    let mut outcome = BulkOutcome {
        done: 0,
        failed: Vec::new(),
    };
    for id in ids {
        match send(op.command(id)).await {
            Ok(()) => outcome.done += 1,
            Err(failure) => outcome.failed.push((id, failure)),
        }
    }
    outcome
}

/// One message of the lifecycle subscription.
pub type StreamMessage = crate::client::StreamMessage<Event>;

fn history_query(now_ms: i64) -> EventQuery {
    EventQuery::new(
        TimeRange::new(now_ms - HISTORY_LOOKBACK_MS, now_ms),
        HISTORY_LIMIT,
    )
}

fn page_request(now_ms: i64, filter: AlertFilter, offset: u32, limit: u32) -> AlertPageRequest {
    AlertPageRequest {
        filter,
        range: TimeRange::new(now_ms - HISTORY_LOOKBACK_MS, now_ms),
        offset,
        limit,
    }
}

#[derive(Debug, Clone)]
pub struct AlertsClient {
    pillar: PillarClient,
}

impl AlertsClient {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            pillar: PillarClient::new(host),
        }
    }

    async fn read(&self, command: ReadCommand) -> Result<Response, Failure> {
        self.pillar.request(Command::Read(command)).await
    }

    pub async fn rules(self) -> Result<Vec<Rule>, Failure> {
        match self.read(ReadCommand::Rules).await? {
            Response::Rules(rules) => Ok(rules),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn rule_activity(self) -> Result<Vec<RuleActivity>, Failure> {
        match self.read(ReadCommand::RuleActivity).await? {
            Response::RuleActivity(activity) => Ok(activity),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn channels(self) -> Result<Vec<ChannelView>, Failure> {
        match self.read(ReadCommand::Channels).await? {
            Response::Channels(channels) => Ok(channels),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn quiet_hours(self) -> Result<QuietHours, Failure> {
        match self.read(ReadCommand::QuietHours).await? {
            Response::QuietHours(quiet_hours) => Ok(quiet_hours),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// Alerts newest first; `state` narrows to firing or resolved ones.
    pub async fn alerts(self, state: Option<AlertState>) -> Result<Vec<AlertRecord>, Failure> {
        let now = now_unix_ms();
        let command = ReadCommand::Alerts {
            query: history_query(now),
            state,
        };
        match self.read(command).await? {
            Response::Alerts(alerts) => Ok(alerts),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    /// One page of alerts newest first with the totals the filter and the state leave.
    pub async fn alerts_page(
        self,
        filter: AlertFilter,
        offset: u32,
        limit: u32,
    ) -> Result<AlertPage, Failure> {
        let request = page_request(now_unix_ms(), filter, offset, limit);
        match self.read(ReadCommand::AlertsPage(request)).await? {
            Response::AlertsPage(page) => Ok(page),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn configure(self, command: ConfigureCommand) -> Result<(), Failure> {
        match self.pillar.request(Command::Configure(command)).await? {
            Response::Ack => Ok(()),
            other => Err(Failure::unexpected(PILLAR, &other)),
        }
    }

    pub async fn bulk(self, ids: Vec<i64>, op: BulkOp) -> BulkOutcome {
        run_bulk(ids, op, |command| self.clone().configure(command)).await
    }

    pub async fn upsert_rule(self, rule: Rule) -> Result<(), Failure> {
        self.configure(ConfigureCommand::UpsertRule(rule)).await
    }

    pub async fn delete_rule(self, rule_id: String) -> Result<(), Failure> {
        self.configure(ConfigureCommand::DeleteRule { rule_id })
            .await
    }

    pub async fn upsert_channel(self, channel: ChannelConfig) -> Result<(), Failure> {
        self.configure(ConfigureCommand::UpsertChannel(channel))
            .await
    }

    pub async fn delete_channel(self, channel_id: String) -> Result<(), Failure> {
        self.configure(ConfigureCommand::DeleteChannel { channel_id })
            .await
    }

    pub async fn set_channel_secret(
        self,
        channel_id: String,
        secret: Secret,
    ) -> Result<(), Failure> {
        self.configure(ConfigureCommand::SetChannelSecret { channel_id, secret })
            .await
    }

    pub async fn test_channel(self, channel_id: String) -> Result<(), Failure> {
        self.configure(ConfigureCommand::TestChannel { channel_id })
            .await
    }

    pub async fn set_quiet_hours(self, quiet_hours: QuietHours) -> Result<(), Failure> {
        self.configure(ConfigureCommand::SetQuietHours(quiet_hours))
            .await
    }

    /// Series the agent has sampled at least once.
    pub async fn series_options(self) -> Result<Vec<PickOption>, Failure> {
        let command = resources::Command::Read(resources::ReadCommand::ListSeries);
        match self.pillar.request(command).await? {
            resources::Response::Series(series) => Ok(series_descriptors_to_options(&series)),
            other => Err(Failure::unexpected(resources::PILLAR, &other)),
        }
    }

    /// Apps with recent network traffic.
    pub async fn app_options(self) -> Result<Vec<PickOption>, Failure> {
        let command = network::Command::Read(network::ReadCommand::Live);
        match self.pillar.request(command).await? {
            network::Response::Live(live) => Ok(app_traffic_to_options(&live.apps)),
            other => Err(Failure::unexpected(network::PILLAR, &other)),
        }
    }

    /// Configured reachability targets.
    pub async fn target_options(self) -> Result<Vec<PickOption>, Failure> {
        let command = reachability::Command::Read(reachability::ReadCommand::Targets);
        match self.pillar.request(command).await? {
            reachability::Response::Targets(targets) => Ok(target_statuses_to_options(&targets)),
            other => Err(Failure::unexpected(reachability::PILLAR, &other)),
        }
    }

    /// Opens the lifecycle topic; `None` means it failed (already logged).
    pub fn subscribe_lifecycle(&self, owner: &str) -> Option<u64> {
        self.pillar.subscription_id(owner, &Topic::Lifecycle)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.pillar.unsubscribe(id);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn lifecycle_events_parse() {
        let event = serde_json::to_value(Event::Toast(uplink_proto::alerts::ToastNotification {
            alert_id: 1,
            title: "t".into(),
            body: "b".into(),
            severity: uplink_proto::alerts::Severity::Info,
            resolved: false,
        }))
        .unwrap();
        assert!(matches!(
            StreamMessage::parse(&json!({ "kind": "event", "source": "agent", "data": event })),
            StreamMessage::Event(Event::Toast(_))
        ));
        assert_eq!(
            StreamMessage::parse(&json!({ "kind": "degraded", "reason": "r" })),
            StreamMessage::Degraded("r".into())
        );
        assert_eq!(StreamMessage::parse(&json!({})), StreamMessage::Ignored);
    }

    fn run(ids: Vec<i64>, op: BulkOp, refuse: &[i64]) -> (BulkOutcome, Vec<ConfigureCommand>) {
        let sent = std::cell::RefCell::new(Vec::new());
        let outcome = futures_block_on(run_bulk(ids, op, |command| {
            let id = match &command {
                ConfigureCommand::AcknowledgeAlert { alert_id }
                | ConfigureCommand::SnoozeAlert { alert_id, .. }
                | ConfigureCommand::UnsnoozeAlert { alert_id } => *alert_id,
                _ => unreachable!("bulk runs only alert commands"),
            };
            sent.borrow_mut().push(command);
            let result = if refuse.contains(&id) {
                Err(Failure::Denied)
            } else {
                Ok(())
            };
            std::future::ready(result)
        }));
        (outcome, sent.into_inner())
    }

    fn futures_block_on<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    #[test]
    fn a_bulk_run_goes_in_ascending_id_order_and_continues_after_a_failure() {
        let (outcome, sent) = run(vec![5, 2, 9, 2], BulkOp::Acknowledge, &[5]);
        assert_eq!(outcome.done, 2);
        assert_eq!(outcome.failed, vec![(5, Failure::Denied)]);
        assert_eq!(
            sent,
            vec![
                ConfigureCommand::AcknowledgeAlert { alert_id: 2 },
                ConfigureCommand::AcknowledgeAlert { alert_id: 5 },
                ConfigureCommand::AcknowledgeAlert { alert_id: 9 },
            ]
        );
    }

    #[test]
    fn each_bulk_op_builds_its_own_command() {
        let (_, sent) = run(vec![1], BulkOp::Snooze { until_unix_ms: 77 }, &[]);
        assert_eq!(
            sent,
            vec![ConfigureCommand::SnoozeAlert {
                alert_id: 1,
                until_unix_ms: 77
            }]
        );
        let (_, sent) = run(vec![1], BulkOp::Unsnooze, &[]);
        assert_eq!(sent, vec![ConfigureCommand::UnsnoozeAlert { alert_id: 1 }]);
    }

    #[test]
    fn a_page_request_carries_filter_offset_limit_and_the_lookback_range() {
        let filter = AlertFilter {
            state: Some(AlertState::Firing),
            unacknowledged_only: true,
            text: Some("cpu".into()),
        };
        let request = page_request(HISTORY_LOOKBACK_MS * 2, filter.clone(), 50, PAGE_SIZE);
        assert_eq!(request.filter, filter);
        assert_eq!((request.offset, request.limit), (50, 25));
        assert_eq!(request.range.start_unix_ms, HISTORY_LOOKBACK_MS);
        assert_eq!(request.range.end_unix_ms, HISTORY_LOOKBACK_MS * 2);
    }

    #[test]
    fn history_reads_cover_ninety_days_up_to_now() {
        let query = history_query(HISTORY_LOOKBACK_MS * 2);
        assert_eq!(query.range.start_unix_ms, HISTORY_LOOKBACK_MS);
        assert_eq!(query.range.end_unix_ms, HISTORY_LOOKBACK_MS * 2);
        assert_eq!(query.limit, 200);
    }
}
