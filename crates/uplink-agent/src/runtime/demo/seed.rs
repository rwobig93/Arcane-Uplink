//! What the demo agent writes into its scratch store: alert rules and alert
//! history, event settings with exclusions, and the event log.

use std::collections::BTreeMap;

use anyhow::Context;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::alerts::{
    AlertContext, AlertInput, Comparison, ExclusionField, ExclusionPattern, Rule, RuleKind,
    Severity, PILLAR as ALERTS,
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
use crate::alerts::persistence::{AlertsPersistence, StoreAlertsPersistence};
use crate::events::adapters::from_alert_input;
use crate::events::EventDraft;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const GIB: f64 = 1_073_741_824.0;

pub struct DemoSeed;

impl DemoSeed {
    fn rules() -> Vec<Rule> {
        let rule = |id: &str, name: &str, severity, kind| Rule {
            id: id.to_owned(),
            name: name.to_owned(),
            enabled: true,
            severity,
            kind,
            channels: Vec::new(),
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
                .record_fired(rule_id, severity, &context, fired, false)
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
            .collect();
        drafts.sort_by_key(|draft| draft.ts_unix_ms);
        drafts
    }
}
