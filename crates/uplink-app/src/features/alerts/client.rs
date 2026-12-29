//! Typed access to the `alerts` pillar, plus the read-only lookups of other pillars the rule
//! editor offers as choices.

use std::sync::Arc;

use uplink_host::ipc::HostHandle;
use uplink_proto::alerts::{
    AlertFilter, AlertPage, AlertPageRequest, AlertRecord, AlertState, ChannelConfig, ChannelView,
    Command, ConfigureCommand, Event, QuietHours, ReadCommand, Response, Rule, RuleActivity,
    Secret, Topic, MAX_BULK_ALERT_IDS, PILLAR,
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
    /// The single-alert command.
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

    /// The many-alert command for at most `MAX_BULK_ALERT_IDS` ids.
    pub fn ids_command(self, alert_ids: Vec<i64>) -> ConfigureCommand {
        match self {
            Self::Acknowledge => ConfigureCommand::AcknowledgeAlerts { alert_ids },
            Self::Snooze { until_unix_ms } => ConfigureCommand::SnoozeAlerts {
                alert_ids,
                until_unix_ms,
            },
            Self::Unsnooze => ConfigureCommand::UnsnoozeAlerts { alert_ids },
        }
    }

    /// The command for every firing alert fired in `range` that `filter` matches.
    pub fn matching_command(self, filter: AlertFilter, range: TimeRange) -> ConfigureCommand {
        match self {
            Self::Acknowledge => ConfigureCommand::AcknowledgeMatching { filter, range },
            Self::Snooze { until_unix_ms } => ConfigureCommand::SnoozeMatching {
                filter,
                range,
                until_unix_ms,
            },
            Self::Unsnooze => ConfigureCommand::UnsnoozeMatching { filter, range },
        }
    }
}

/// The alerts a bulk run covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkTarget {
    Ids(Vec<i64>),
    /// Every firing alert the filter matches when the agent runs the command, so a selection
    /// spanning pages never sends its ids.
    Matching(AlertFilter),
}

/// How many alerts a bulk run changed and which ones the agent refused.
#[derive(Debug, Clone, PartialEq)]
pub struct BulkOutcome {
    pub done: usize,
    pub failed: Vec<(i64, Failure)>,
    /// Why a filter-based run did not happen at all; it has no ids to put in `failed`.
    pub failure: Option<Failure>,
}

impl BulkOutcome {
    /// The failure to report for the run, if any.
    pub fn first_failure(&self) -> Option<&Failure> {
        self.failed
            .first()
            .map(|(_, failure)| failure)
            .or(self.failure.as_ref())
    }
}

/// Sends `target` to the agent and merges the replies: ids go in ascending order in requests of at
/// most `MAX_BULK_ALERT_IDS`, a single id as the single-alert command, a filter as one request
/// covering `range`. `send` is the seam a test replaces with a fake agent.
pub async fn run_bulk<F, Fut>(
    target: BulkTarget,
    op: BulkOp,
    range: TimeRange,
    mut send: F,
) -> BulkOutcome
where
    F: FnMut(ConfigureCommand) -> Fut,
    Fut: std::future::Future<Output = Result<Response, Failure>>,
{
    let requests: Vec<(ConfigureCommand, Vec<i64>)> = match target {
        BulkTarget::Ids(mut ids) => {
            ids.sort_unstable();
            ids.dedup();
            match ids.as_slice() {
                [id] => vec![(op.command(*id), ids)],
                _ => ids
                    .chunks(MAX_BULK_ALERT_IDS)
                    .map(|chunk| (op.ids_command(chunk.to_vec()), chunk.to_vec()))
                    .collect(),
            }
        }
        BulkTarget::Matching(filter) => vec![(op.matching_command(filter, range), Vec::new())],
    };
    let mut outcome = BulkOutcome {
        done: 0,
        failed: Vec::new(),
        failure: None,
    };
    for (command, ids) in requests {
        let failure = match send(command).await {
            Ok(Response::BulkResult(result)) => {
                outcome.done += result.done as usize;
                outcome
                    .failed
                    .extend(result.failed.into_iter().map(|failed| {
                        (
                            failed.alert_id,
                            Failure::rejected("BadRequest", failed.reason),
                        )
                    }));
                continue;
            }
            Ok(Response::Ack) if ids.len() == 1 => {
                outcome.done += 1;
                continue;
            }
            Ok(_) => Failure::UnexpectedReply,
            Err(failure) => failure,
        };
        match ids.is_empty() {
            true => outcome.failure = Some(failure),
            false => outcome
                .failed
                .extend(ids.into_iter().map(|id| (id, failure.clone()))),
        }
    }
    outcome
}

/// One message of the lifecycle subscription.
pub type StreamMessage = crate::client::StreamMessage<Event>;

fn history_query(now_ms: i64) -> EventQuery {
    EventQuery::new(lookback_range(now_ms), HISTORY_LIMIT)
}

fn page_request(now_ms: i64, filter: AlertFilter, offset: u32, limit: u32) -> AlertPageRequest {
    AlertPageRequest {
        filter,
        range: lookback_range(now_ms),
        offset,
        limit,
    }
}

/// The range reads and filter-based bulk runs cover: everything the service holds. Its retention
/// setting decides how far back that goes, and it keeps active alerts beyond it.
fn lookback_range(now_ms: i64) -> TimeRange {
    TimeRange::new(0, now_ms)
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

    pub async fn bulk(self, target: BulkTarget, op: BulkOp) -> BulkOutcome {
        run_bulk(target, op, lookback_range(now_unix_ms()), |command| {
            self.pillar.request(Command::Configure(command))
        })
        .await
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
    use uplink_proto::alerts::{BulkAlertFailure, BulkAlertResult};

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

    const RANGE: TimeRange = TimeRange::new(10, 20);
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;

    /// Runs `target` against a fake agent that refuses the ids in `refuse` the way the real one
    /// does, and fails any request that carries `unreachable`.
    fn run(
        target: BulkTarget,
        op: BulkOp,
        refuse: &[i64],
        unreachable: Option<i64>,
    ) -> (BulkOutcome, Vec<ConfigureCommand>) {
        let sent = std::cell::RefCell::new(Vec::new());
        let outcome = futures_block_on(run_bulk(target, op, RANGE, |command| {
            let ids = match &command {
                ConfigureCommand::AcknowledgeAlert { alert_id }
                | ConfigureCommand::SnoozeAlert { alert_id, .. }
                | ConfigureCommand::UnsnoozeAlert { alert_id } => vec![*alert_id],
                ConfigureCommand::AcknowledgeAlerts { alert_ids }
                | ConfigureCommand::SnoozeAlerts { alert_ids, .. }
                | ConfigureCommand::UnsnoozeAlerts { alert_ids } => alert_ids.clone(),
                _ => Vec::new(),
            };
            let single = matches!(
                command,
                ConfigureCommand::AcknowledgeAlert { .. }
                    | ConfigureCommand::SnoozeAlert { .. }
                    | ConfigureCommand::UnsnoozeAlert { .. }
            );
            sent.borrow_mut().push(command);
            let failed: Vec<BulkAlertFailure> = ids
                .iter()
                .filter(|id| refuse.contains(id))
                .map(|&alert_id| BulkAlertFailure {
                    alert_id,
                    reason: format!("no {alert_id}"),
                })
                .collect();
            let result = match (unreachable, single) {
                (Some(id), _) if ids.contains(&id) || ids.is_empty() => Err(Failure::NotConnected),
                (_, true) => match failed.first() {
                    Some(failed) => Err(Failure::rejected("BadRequest", failed.reason.clone())),
                    None => Ok(Response::Ack),
                },
                _ => Ok(Response::BulkResult(BulkAlertResult {
                    done: (ids.len() - failed.len()) as u32,
                    failed,
                })),
            };
            std::future::ready(result)
        }));
        (outcome, sent.into_inner())
    }

    fn rejected(id: i64) -> (i64, Failure) {
        (id, Failure::rejected("BadRequest", format!("no {id}")))
    }

    fn futures_block_on<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    #[test]
    fn two_hundred_ids_go_in_one_request_and_refusals_keep_their_reasons() {
        let ids: Vec<i64> = (1..=200).rev().chain([7, 7]).collect();
        let (outcome, sent) = run(BulkTarget::Ids(ids), BulkOp::Acknowledge, &[7, 150], None);
        assert_eq!(
            sent,
            vec![ConfigureCommand::AcknowledgeAlerts {
                alert_ids: (1..=200).collect()
            }]
        );
        assert_eq!(outcome.done, 198);
        assert_eq!(outcome.failed, vec![rejected(7), rejected(150)]);
        assert_eq!(outcome.failure, None);
        assert_eq!(outcome.first_failure(), Some(&rejected(7).1));
    }

    #[test]
    fn ids_beyond_the_cap_split_into_requests_and_a_failed_request_fails_only_its_ids() {
        let count = MAX_BULK_ALERT_IDS as i64 * 2 + 3;
        let (outcome, sent) = run(
            BulkTarget::Ids((1..=count).collect()),
            BulkOp::Unsnooze,
            &[2],
            Some(count),
        );
        let sizes: Vec<usize> = sent
            .iter()
            .map(|command| match command {
                ConfigureCommand::UnsnoozeAlerts { alert_ids } => alert_ids.len(),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(sizes, vec![MAX_BULK_ALERT_IDS, MAX_BULK_ALERT_IDS, 3]);
        assert_eq!(outcome.done, MAX_BULK_ALERT_IDS * 2 - 1);
        assert_eq!(outcome.failed.len(), 4);
        assert_eq!(outcome.failed[0], rejected(2));
        assert!(outcome.failed[1..]
            .iter()
            .all(|(id, failure)| *id > count - 3 && *failure == Failure::NotConnected));
    }

    #[test]
    fn a_single_id_uses_the_single_alert_command() {
        let (outcome, sent) = run(
            BulkTarget::Ids(vec![1]),
            BulkOp::Snooze { until_unix_ms: 77 },
            &[],
            None,
        );
        assert_eq!(
            sent,
            vec![ConfigureCommand::SnoozeAlert {
                alert_id: 1,
                until_unix_ms: 77
            }]
        );
        assert_eq!((outcome.done, outcome.failed.len()), (1, 0));
        let (outcome, sent) = run(BulkTarget::Ids(vec![4]), BulkOp::Unsnooze, &[4], None);
        assert_eq!(sent, vec![ConfigureCommand::UnsnoozeAlert { alert_id: 4 }]);
        assert_eq!(outcome.failed, vec![rejected(4)]);
    }

    #[test]
    fn a_matching_target_sends_one_filter_command_over_the_given_range() {
        let filter = AlertFilter {
            state: Some(AlertState::Firing),
            unacknowledged_only: true,
            text: Some("cpu".into()),
        };
        for (op, expected) in [
            (
                BulkOp::Acknowledge,
                ConfigureCommand::AcknowledgeMatching {
                    filter: filter.clone(),
                    range: RANGE,
                },
            ),
            (
                BulkOp::Snooze { until_unix_ms: 77 },
                ConfigureCommand::SnoozeMatching {
                    filter: filter.clone(),
                    range: RANGE,
                    until_unix_ms: 77,
                },
            ),
            (
                BulkOp::Unsnooze,
                ConfigureCommand::UnsnoozeMatching {
                    filter: filter.clone(),
                    range: RANGE,
                },
            ),
        ] {
            let (outcome, sent) = run(BulkTarget::Matching(filter.clone()), op, &[], None);
            assert_eq!(sent, vec![expected]);
            assert_eq!(outcome.first_failure(), None);
        }
        let (outcome, _) = run(
            BulkTarget::Matching(filter),
            BulkOp::Acknowledge,
            &[],
            Some(0),
        );
        assert_eq!((outcome.done, outcome.failed.len()), (0, 0));
        assert_eq!(outcome.failure, Some(Failure::NotConnected));
        assert_eq!(outcome.first_failure(), Some(&Failure::NotConnected));
    }

    #[test]
    fn a_bulk_reply_to_an_id_list_must_be_a_bulk_result() {
        let outcome = futures_block_on(run_bulk(
            BulkTarget::Ids(vec![1, 2]),
            BulkOp::Acknowledge,
            RANGE,
            |_| std::future::ready(Ok(Response::Ack)),
        ));
        assert_eq!(outcome.done, 0);
        assert_eq!(
            outcome.failed,
            vec![(1, Failure::UnexpectedReply), (2, Failure::UnexpectedReply)]
        );
    }

    #[test]
    fn a_page_request_carries_filter_offset_limit_and_everything_the_service_keeps() {
        let filter = AlertFilter {
            state: Some(AlertState::Firing),
            unacknowledged_only: true,
            text: Some("cpu".into()),
        };
        let now = 400 * DAY_MS;
        let request = page_request(now, filter.clone(), 50, PAGE_SIZE);
        assert_eq!(request.filter, filter);
        assert_eq!((request.offset, request.limit), (50, 25));
        // The longest retention setting is a year; no window of the app's own cuts it short.
        assert_eq!(request.range.start_unix_ms, 0);
        assert_eq!(request.range.end_unix_ms, now);
    }

    #[test]
    fn history_reads_cover_everything_up_to_now() {
        let query = history_query(400 * DAY_MS);
        assert_eq!(query.range.start_unix_ms, 0);
        assert_eq!(query.range.end_unix_ms, 400 * DAY_MS);
        assert_eq!(query.limit, 200);
    }
}
