//! Live view construction and activity signals (new app first connection,
//! bandwidth threshold crossings). Alert rules live in the alerts engine;
//! this only produces the raw events.

use std::collections::{HashMap, HashSet};

use uplink_core::identity::ProcessKey;
use uplink_proto::network::{
    ActivityEvent, AppRef, AppTraffic, Direction, FlowStat, LiveView, NetworkCapabilities,
    NetworkSettings,
};
use uplink_proto::query::UnixMs;

use super::super::common::{FirstSeenTracker, FlowCounters, FlowKey, LiveFlow};
use super::hosts::HostResolver;

/// Builds a [`LiveView`] from live flows. Byte fields are `None` (never `0`)
/// when the capabilities say byte counts are unavailable.
#[derive(Debug, Clone, Copy, Default)]
pub struct LiveViewBuilder;

impl LiveViewBuilder {
    /// Window counters only, with no open-set idle information (every row's
    /// `idle_secs` is `None`).
    pub fn build(
        &self,
        flows: &[(FlowKey, FlowCounters)],
        app_for: impl Fn(&ProcessKey) -> AppRef,
        hosts: &HostResolver,
        capabilities: &NetworkCapabilities,
        window_ms: u32,
        ts_unix_ms: UnixMs,
    ) -> LiveView {
        let flows: Vec<LiveFlow> = flows
            .iter()
            .map(|(key, counters)| LiveFlow {
                key: *key,
                counters: *counters,
                idle_ms: None,
            })
            .collect();
        self.build_live(&flows, app_for, hosts, capabilities, window_ms, ts_unix_ms)
    }

    /// Every open flow from [`super::super::common::FlowAggregator::live_snapshot`],
    /// idle ones included with their idle time.
    pub fn build_live(
        &self,
        flows: &[LiveFlow],
        app_for: impl Fn(&ProcessKey) -> AppRef,
        hosts: &HostResolver,
        capabilities: &NetworkCapabilities,
        window_ms: u32,
        ts_unix_ms: UnixMs,
    ) -> LiveView {
        let bytes = capabilities.byte_counts_available;
        let window = u64::from(window_ms);
        let mut stats = Vec::with_capacity(flows.len());
        let mut apps: HashMap<String, (AppRef, FlowCounters, u32)> = HashMap::new();
        for flow in flows {
            let (key, counters) = (&flow.key, &flow.counters);
            let app = app_for(&key.process);
            let entry = apps
                .entry(app.app_identity_id.clone())
                .or_insert_with(|| (app.clone(), FlowCounters::default(), 0));
            if entry.0.pid != app.pid {
                entry.0.pid = None;
            }
            for service in &app.services {
                if !entry.0.services.contains(service) {
                    entry.0.services.push(service.clone());
                }
            }
            entry.1.merge(counters);
            entry.2 += 1;
            stats.push(FlowStat {
                app,
                transport: key.transport,
                direction: key.direction,
                remote: hosts.endpoint(key.remote_ip, key.remote_port, ts_unix_ms),
                bytes_sent: bytes.then_some(counters.bytes_sent),
                bytes_recv: bytes.then_some(counters.bytes_recv),
                tx_bps: bytes.then(|| counters.tx_bps(window)),
                rx_bps: bytes.then(|| counters.rx_bps(window)),
                connection_count: counters.connections,
                first_seen_unix_ms: counters.first_seen_unix_ms,
                last_seen_unix_ms: counters.last_seen_unix_ms,
                idle_secs: if bytes { flow.idle_secs() } else { None },
            });
        }
        // Total order over the flow key so rows keep their place between
        // pushes (a partial order let equal-looking rows swap every second).
        stats.sort_by(|a, b| {
            (
                &a.app.display_name,
                a.app.pid,
                a.remote.ip,
                a.remote.port,
                a.transport,
                a.direction,
                &a.app.app_identity_id,
            )
                .cmp(&(
                    &b.app.display_name,
                    b.app.pid,
                    b.remote.ip,
                    b.remote.port,
                    b.transport,
                    b.direction,
                    &b.app.app_identity_id,
                ))
        });
        let mut apps: Vec<AppTraffic> = apps
            .into_values()
            .map(|(app, counters, active_flows)| AppTraffic {
                app,
                tx_bps: bytes.then(|| counters.tx_bps(window)),
                rx_bps: bytes.then(|| counters.rx_bps(window)),
                bytes_sent: bytes.then_some(counters.bytes_sent),
                bytes_recv: bytes.then_some(counters.bytes_recv),
                active_flows,
            })
            .collect();
        apps.sort_by(|a, b| {
            let total = |t: &AppTraffic| t.bytes_sent.unwrap_or(0) + t.bytes_recv.unwrap_or(0);
            total(b)
                .cmp(&total(a))
                .then_with(|| a.app.display_name.cmp(&b.app.display_name))
                .then_with(|| a.app.app_identity_id.cmp(&b.app.app_identity_id))
        });
        LiveView {
            ts_unix_ms,
            window_ms,
            apps,
            flows: stats,
            capabilities: capabilities.clone(),
        }
    }
}

/// Emits `NewAppConnection` once per app identity and
/// `BandwidthThresholdCrossed` on each above/below transition.
#[derive(Debug)]
pub struct ActivityDetector {
    first_seen: FirstSeenTracker<String>,
    /// `(app id, threshold index)` currently above, with the app reference.
    above: HashMap<(String, usize), AppRef>,
}

impl ActivityDetector {
    /// `known` app ids (from persistence) are never announced again.
    pub fn new(known: impl IntoIterator<Item = String>) -> Self {
        Self {
            first_seen: FirstSeenTracker::new(known),
            above: HashMap::new(),
        }
    }

    pub fn detect(&mut self, view: &LiveView, settings: &NetworkSettings) -> Vec<ActivityEvent> {
        let mut events = Vec::new();
        for flow in &view.flows {
            if self.first_seen.observe(flow.app.app_identity_id.clone())
                && settings.first_connection_events
            {
                events.push(ActivityEvent::NewAppConnection {
                    app: flow.app.clone(),
                    remote: flow.remote.clone(),
                    transport: flow.transport,
                    ts_unix_ms: view.ts_unix_ms,
                });
            }
        }
        if !view.capabilities.byte_counts_available {
            return events;
        }
        let mut still_above = HashSet::new();
        for (index, threshold) in settings.bandwidth_thresholds.iter().enumerate() {
            for app in &view.apps {
                if threshold
                    .app_identity_id
                    .as_ref()
                    .is_some_and(|id| id != &app.app.app_identity_id)
                {
                    continue;
                }
                let Some(observed_bps) = observed_bps(app, threshold.direction) else {
                    continue;
                };
                let key = (app.app.app_identity_id.clone(), index);
                if observed_bps > threshold.bps as f64 {
                    still_above.insert(key.clone());
                    if self.above.insert(key, app.app.clone()).is_none() {
                        events.push(crossing(
                            app.app.clone(),
                            threshold,
                            observed_bps,
                            true,
                            view,
                        ));
                    }
                } else if self.above.remove(&key).is_some() {
                    events.push(crossing(
                        app.app.clone(),
                        threshold,
                        observed_bps,
                        false,
                        view,
                    ));
                }
            }
        }
        // Apps that were above but had no traffic this window.
        let idle: Vec<(String, usize)> = self
            .above
            .keys()
            .filter(|key| !still_above.contains(*key))
            .cloned()
            .collect();
        for key in idle {
            if let Some(app) = self.above.remove(&key) {
                if let Some(threshold) = settings.bandwidth_thresholds.get(key.1) {
                    events.push(crossing(app, threshold, 0.0, false, view));
                }
            }
        }
        events
    }
}

fn observed_bps(app: &AppTraffic, direction: Direction) -> Option<f64> {
    match direction {
        Direction::Outbound => app.tx_bps,
        Direction::Inbound => app.rx_bps,
        Direction::Unknown => Some(app.tx_bps? + app.rx_bps?),
    }
}

fn crossing(
    app: AppRef,
    threshold: &uplink_proto::network::BandwidthThreshold,
    observed_bps: f64,
    above: bool,
    view: &LiveView,
) -> ActivityEvent {
    ActivityEvent::BandwidthThresholdCrossed {
        app,
        direction: threshold.direction,
        observed_bps,
        threshold_bps: threshold.bps,
        above,
        ts_unix_ms: view.ts_unix_ms,
    }
}
