//! What the demo agent writes into its scratch store: alert rules and alert
//! history, event settings with exclusions, and the event log.

use std::collections::BTreeMap;

use anyhow::Context;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::actions::{
    ActCommand, ActOrigin, DeletePaths, DeleteReport, JobId, JobKind, JobResult, JobState, JobView,
    KillMode, KillProcess, ProcessStart, ProcessTarget,
};
use uplink_proto::alerts::{
    AlertContext, AlertInput, ChannelConfig, ChannelKind, Comparison, ExclusionField,
    ExclusionPattern, Rule, RuleKind, Severity, PILLAR as ALERTS,
};
use uplink_proto::events::{
    EntityExclusion, EventKind, EventSettings, ExclusionList, PILLAR as EVENTS,
};
use uplink_proto::installs::{InstallChangeKind, PackageKey};
use uplink_proto::network::ActivityKind;
use uplink_proto::reachability::ReachabilityEventKind;
use uplink_store::Store;

use super::catalog::APPS;
use super::{host_changes, installs, network, reachability};
use crate::actions::audit::CallerFacts;
use crate::actions::{Account, CallerIdentity};
use crate::alerts::persistence::{AlertsPersistence, StoreAlertsPersistence};
use crate::events::adapters::from_alert_input;
use crate::events::adapters_actions::EntityActionEvents;
use crate::events::EventDraft;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const GIB: f64 = 1_073_741_824.0;

pub struct DemoSeed;

impl DemoSeed {
    /// A channel that holds no secret, so nothing is encrypted or contacted.
    const CHANNEL_ID: &'static str = "demo-desktop";

    fn channels() -> Vec<ChannelConfig> {
        vec![ChannelConfig {
            id: Self::CHANNEL_ID.to_owned(),
            name: "Desktop notifications".to_owned(),
            enabled: true,
            kind: ChannelKind::DesktopToast,
        }]
    }

    fn rules() -> Vec<Rule> {
        let rule = |id: &str, name: &str, severity, kind| Rule {
            id: id.to_owned(),
            name: name.to_owned(),
            enabled: true,
            severity,
            kind,
            channels: vec![Self::CHANNEL_ID.to_owned()],
            cooldown_secs: 600,
        };
        vec![
            rule(
                "demo-cpu-high",
                "CPU stays high",
                Severity::Warning,
                RuleKind::MetricThreshold {
                    series: "resources.cpu.total_pct".to_owned(),
                    comparison: Comparison::Above,
                    threshold: 90.0,
                    hysteresis: 5.0,
                    for_ms: 120_000,
                },
            ),
            rule(
                "demo-memory-high",
                "Memory almost full",
                Severity::Critical,
                RuleKind::MetricThreshold {
                    series: "resources.memory.used_bytes".to_owned(),
                    comparison: Comparison::Above,
                    threshold: 29.0 * GIB,
                    hysteresis: 1.0 * GIB,
                    for_ms: 300_000,
                },
            ),
            rule(
                "demo-branch-down",
                "Branch office unreachable",
                Severity::Critical,
                RuleKind::Reachability {
                    target_id: Some("branch".to_owned()),
                    kinds: vec![
                        ReachabilityEventKind::EndpointDown,
                        ReachabilityEventKind::EndpointRecovered,
                    ],
                },
            ),
            rule(
                "demo-new-network-app",
                "New app goes online",
                Severity::Info,
                RuleKind::NetworkActivity {
                    app_identity_id: None,
                    kinds: vec![ActivityKind::NewAppConnection],
                    exclude: vec![ExclusionPattern {
                        field: ExclusionField::Name,
                        pattern: "^svchost".to_owned(),
                    }],
                },
            ),
            rule(
                "demo-install-problem",
                "Install problems",
                Severity::Warning,
                RuleKind::InstallChange {
                    kinds: vec![InstallChangeKind::Failed, InstallChangeKind::Uninstalled],
                    source: None,
                    exclude: Vec::new(),
                },
            ),
        ]
    }

    fn event_settings() -> EventSettings {
        let mut settings = EventSettings::default();
        let mut apps = ExclusionList::default();
        let dwm = &APPS[10];
        apps.add(EntityExclusion::new(
            dwm.id,
            dwm.process,
            Some(dwm.exe_path.to_owned()),
        ));
        settings
            .exclusions
            .insert(EventKind::NetworkFirstSeen, apps);
        let mut packages = ExclusionList::default();
        packages.add(EntityExclusion::new(
            PackageKey::name_publisher("Fabrikam Runtime 14.40 (x64)", Some("Fabrikam, Inc.")).0,
            "Fabrikam Runtime 14.40 (x64)",
            None,
        ));
        settings
            .exclusions
            .insert(EventKind::InstallUpdated, packages);
        settings
    }

    /// Writes alert rules, alert history and event settings. Call before the
    /// alerts and events hubs load.
    pub async fn apply(
        store: &Store,
        settings: &dyn SettingsStore,
        now: i64,
    ) -> anyhow::Result<()> {
        let save = |pillar: &str, name: &str| settings_key(pillar, name);
        let rules = Self::rules();
        let bytes = uplink_proto::codec::FrameCodec::encode(&rules).context("encoding rules")?;
        settings
            .save(&save(ALERTS, "rules"), bytes)
            .await
            .context("saving alert rules")?;
        let bytes = uplink_proto::codec::FrameCodec::encode(&Self::channels())
            .context("encoding channels")?;
        settings
            .save(&save(ALERTS, "channels"), bytes)
            .await
            .context("saving alert channels")?;
        let bytes = uplink_proto::codec::FrameCodec::encode(&Self::event_settings())
            .context("encoding event settings")?;
        settings
            .save(&save(EVENTS, "settings"), bytes)
            .await
            .context("saving event settings")?;

        let alerts = StoreAlertsPersistence::new(store.alerts());
        let history = [
            (
                "demo-branch-down",
                Severity::Critical,
                "Branch office VPN stopped responding",
                25 * MINUTE_MS,
                None,
            ),
            (
                "demo-install-problem",
                Severity::Warning,
                "Contoso Graphics Driver failed to install",
                6 * HOUR_MS,
                None,
            ),
            (
                "demo-cpu-high",
                Severity::Warning,
                "CPU above 90 percent for 2 minutes",
                29 * HOUR_MS,
                Some(8 * MINUTE_MS),
            ),
            (
                "demo-branch-down",
                Severity::Critical,
                "Branch office VPN stopped responding",
                48 * HOUR_MS,
                Some(14 * MINUTE_MS),
            ),
            (
                "demo-memory-high",
                Severity::Critical,
                "Memory above 29 GiB for 5 minutes",
                75 * HOUR_MS,
                Some(21 * MINUTE_MS),
            ),
        ];
        for (rule_id, severity, summary, ago, resolved_after) in history {
            let fired = now - ago;
            let context = AlertContext {
                summary: summary.to_owned(),
                dedup_key: format!("{rule_id}:{fired}"),
                details: BTreeMap::new(),
            };
            let id = alerts
                .record_fired(rule_id, severity, &context, fired, false, false)
                .await
                .context("recording alert")?;
            if let Some(after) = resolved_after {
                alerts
                    .record_resolved(id, fired + after)
                    .await
                    .context("resolving alert")?;
            }
        }
        Ok(())
    }

    /// Finished Arcane Uplink actions for the event log, built by the same
    /// adapter the action service uses.
    fn action_events(now: i64) -> Vec<EventDraft> {
        let caller = CallerFacts {
            identity: CallerIdentity {
                account: Account::Sid("S-1-5-21-1004336348-1177238915-682003330-1001".to_owned()),
                pid: None,
                start_time: None,
                elevated: true,
                system: false,
            },
            account_name: Some(r"WOODGROVE\avery".to_owned()),
            image: None,
            image_is_agent: false,
            origin: ActOrigin::Direct,
        };
        let finished = |id: &str, kind, ago: i64, result| JobView {
            id: JobId(id.to_owned()),
            kind,
            state: JobState::Succeeded(result),
            progress: None,
            started_at_ms: now - ago - 4_000,
            finished_at_ms: Some(now - ago),
            deleted_items: None,
        };
        let end_build_agent = ActCommand::KillProcess(KillProcess {
            target: ProcessTarget {
                pid: 7344,
                start: ProcessStart::NativeTicks(133_000_000_000_000_000 + 7344 * 1_000_000),
                name: "woodgrove-build.exe".to_owned(),
                exe_path: Some(r"C:\Program Files\Woodgrove\Build\woodgrove-build.exe".to_owned()),
            },
            mode: KillMode::Force,
            acknowledge_warning: false,
        });
        let delete_cache = ActCommand::DeletePaths(DeletePaths {
            paths: vec![r"D:\Fabrikam Installer Cache".to_owned()],
            acknowledge_warning: false,
        });
        [
            (
                end_build_agent,
                finished(
                    "d3a0000000000000000000000000e001",
                    JobKind::KillProcess,
                    3 * HOUR_MS,
                    JobResult::Done,
                ),
            ),
            (
                delete_cache,
                finished(
                    "d3a0000000000000000000000000e002",
                    JobKind::DeletePaths,
                    26 * HOUR_MS,
                    JobResult::Deleted(DeleteReport {
                        items: 214,
                        bytes: 3 * 1_073_741_824,
                        failures: Vec::new(),
                    }),
                ),
            ),
        ]
        .iter()
        .filter_map(|(command, job)| EntityActionEvents::draft(command, &caller, job))
        .collect()
    }

    /// The event log, oldest first, built by the same adapters the live
    /// pillars use so every field has its production shape.
    pub fn event_drafts(now: i64) -> Vec<EventDraft> {
        let inputs = installs::install_events(now)
            .into_iter()
            .map(|event| AlertInput::Install(Box::new(event)))
            .chain(
                reachability::incidents(now)
                    .into_iter()
                    .map(AlertInput::Reachability),
            )
            .chain(
                network::activity_events(now)
                    .into_iter()
                    .map(AlertInput::Network),
            )
            .chain(
                host_changes::changes(now)
                    .into_iter()
                    .map(AlertInput::HostChange),
            );
        let mut drafts: Vec<EventDraft> = inputs
            .filter_map(|input| from_alert_input(&input))
            .chain(Self::action_events(now))
            .collect();
        drafts.sort_by_key(|draft| draft.ts_unix_ms);
        drafts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rule_notifies_a_seeded_channel() {
        let channels = DemoSeed::channels();
        for rule in DemoSeed::rules() {
            assert!(!rule.channels.is_empty(), "{} has no channel", rule.name);
            for id in &rule.channels {
                assert!(channels.iter().any(|channel| &channel.id == id), "{id}");
            }
        }
    }

    #[test]
    fn the_event_log_holds_finished_arcane_uplink_actions() {
        let now = 1_800_000_000_000;
        let actions: Vec<EventDraft> = DemoSeed::event_drafts(now)
            .into_iter()
            .filter(|draft| draft.kind == EventKind::EntityAction)
            .collect();
        assert_eq!(actions.len(), 2);
        let value = |draft: &EventDraft, key: &str| {
            draft
                .fields
                .iter()
                .find(|entry| entry.key == key)
                .map(|entry| entry.value.clone())
        };
        assert!(actions.iter().any(|draft| {
            value(draft, uplink_proto::events::field::ACTION).as_deref() == Some("end_process")
                && value(draft, uplink_proto::events::field::TARGET).as_deref()
                    == Some("woodgrove-build.exe")
        }));
        assert!(actions.iter().any(|draft| {
            value(draft, uplink_proto::events::field::ACTION).as_deref() == Some("delete")
                && value(draft, uplink_proto::events::field::TARGET).as_deref()
                    == Some("Fabrikam Installer Cache")
        }));
        assert!(actions.iter().all(|draft| draft.ts_unix_ms < now));
    }
}
