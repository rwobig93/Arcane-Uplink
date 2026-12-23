//! Live view construction and activity signals (new app first connection,
//! bandwidth threshold crossings). Alert rules live in the alerts engine;
//! this only produces the raw events.

use std::collections::{HashMap, HashSet};

use uplink_core::identity::ProcessKey;
use uplink_proto::network::{
    ActivityEvent, AppRef, AppTraffic, BandwidthThreshold, Direction, FlowStat, LiveView,
    NetworkCapabilities, NetworkSettings,
};
use uplink_proto::query::UnixMs;

use super::super::common::{FirstSeenTracker, FlowCounters, FlowKey, LiveFlow};
use super::hosts::HostResolver;
use crate::network::throughput_watch::{is_above, is_watch_slot, watch_slot, MAX_WATCH_THRESHOLDS};

/// Windows shorter than this are too noisy to turn into a rate: the first
/// flush drains the startup buffer and timer jitter can shrink a tick.
const MIN_RATE_WINDOW_MS: u32 = 250;

/// Kernel pseudo-processes (System Idle Process, System) whose traffic is not
/// attributable to an application.
fn is_pseudo_process(app: &AppRef) -> bool {
    matches!(app.pid, Some(0 | 4))
}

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
        self.build_totals(
            flows,
            app_for,
            hosts,
            capabilities,
            window_ms,
            ts_unix_ms,
            |_| true,
        )
    }

    /// Per-app totals for every flow, but flow rows only for apps accepted by
    /// `wants_rows`. This is what the activity detector reads when nobody is
    /// subscribed to the full view; the kept rows keep their relative order.
    #[allow(clippy::too_many_arguments)]
    pub fn build_totals(
        &self,
        flows: &[LiveFlow],
        app_for: impl Fn(&ProcessKey) -> AppRef,
        hosts: &HostResolver,
        capabilities: &NetworkCapabilities,
        window_ms: u32,
        ts_unix_ms: UnixMs,
        wants_rows: impl Fn(&AppRef) -> bool,
    ) -> LiveView {
        let bytes = capabilities.byte_counts_available;
        let window = u64::from(window_ms);
        let mut stats = Vec::new();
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
            if !wants_rows(&app) {
                continue;
            }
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
        // Sort by stable app identity, not by byte totals: totals change
        // every tick, so a bytes-first sort is a total order in theory (the
        // old tiebreak did cover exact ties) but its primary key itself
        // moves every push, so apps swap rows constantly. That fights the
        // virtualised Live table, which unmounts and remounts any row whose
        // index shifts out of the rendered window - the reported "flash".
        // Matches `linux/engine.rs`'s `apps.sort_by(|a, b|
        // a.app.app_identity_id.cmp(&b.app.app_identity_id))` so both
        // platforms agree, and mirrors the flow-key fix above: rows keep
        // their place between pushes. Busiest-first is still available to
        // the user via the Live table's own "Total" column sort.
        apps.sort_by(|a, b| a.app.app_identity_id.cmp(&b.app.app_identity_id));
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
    watch: Vec<BandwidthThreshold>,
}

impl ActivityDetector {
    /// `known` app ids (from persistence) are never announced again.
    pub fn new(known: impl IntoIterator<Item = String>) -> Self {
        Self {
            first_seen: FirstSeenTracker::new(known),
            above: HashMap::new(),
            watch: Vec::new(),
        }
    }

    /// Replaces the runtime-only throughput watch threshold.
    pub fn set_watch_threshold(&mut self, watch: Option<BandwidthThreshold>) {
        self.set_watch_thresholds(watch.into_iter().collect());
    }

    /// Replaces the runtime-only throughput watch thresholds (combined,
    /// inbound and outbound, each with its own hysteresis). A changed set
    /// restarts its state; removing it emits nothing.
    pub fn set_watch_thresholds(&mut self, mut watch: Vec<BandwidthThreshold>) {
        watch.truncate(MAX_WATCH_THRESHOLDS);
        if watch != self.watch {
            self.above.retain(|(_, index), _| !is_watch_slot(*index));
            self.watch = watch;
        }
    }

    /// `true` while `app_identity_id` has not been announced yet.
    pub fn is_new_app(&self, app_identity_id: &str) -> bool {
        self.first_seen.is_new(app_identity_id)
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
        if view.window_ms < MIN_RATE_WINDOW_MS {
            // Threshold state is left untouched until a full window arrives.
            return events;
        }
        let mut still_above = HashSet::new();
        let thresholds = settings.bandwidth_thresholds.iter().enumerate().chain(
            self.watch
                .iter()
                .enumerate()
                .map(|(n, watch)| (watch_slot(n), watch)),
        );
        for (index, threshold) in thresholds {
            for app in &view.apps {
                if is_pseudo_process(&app.app) {
                    continue;
                }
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
                if is_above(threshold, observed_bps, self.above.contains_key(&key)) {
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
                let threshold = if is_watch_slot(key.1) {
                    self.watch.get(usize::MAX - key.1)
                } else {
                    settings.bandwidth_thresholds.get(key.1)
                };
                if let Some(threshold) = threshold {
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
        source: threshold.source,
    }
}

#[cfg(test)]
mod tests {
    //! Guards the `apps` ordering fix: a stable identity sort so rows in the
    //! Live table keep their place between pushes, matching
    //! `linux/engine.rs`. Revert the sort in `build_live` back to a
    //! bytes-first comparator to watch these fail.

    use std::net::{IpAddr, Ipv4Addr};

    use uplink_proto::network::{
        CollectionMode, Direction, NetworkCapabilities, ThresholdSource, Transport,
    };

    use super::*;

    fn capabilities() -> NetworkCapabilities {
        NetworkCapabilities {
            mode: CollectionMode::Full,
            byte_counts_available: true,
            all_processes_visible: true,
            dns_names_available: false,
            service_attribution_available: false,
            events_lost: 0,
            degraded_reason: None,
            geoip: Default::default(),
        }
    }

    /// One flow per `pid`, each attributed to app `app-{pid}` with
    /// `bytes_sent + bytes_recv == total_bytes`.
    fn flow(pid: u32, total_bytes: u64) -> (FlowKey, FlowCounters) {
        let key = FlowKey {
            process: ProcessKey {
                pid,
                start_time_ticks: 0,
            },
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            remote_ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            remote_port: 443,
        };
        let counters = FlowCounters {
            bytes_sent: total_bytes / 2,
            bytes_recv: total_bytes - total_bytes / 2,
            packets_sent: 0,
            packets_recv: 0,
            connections: 1,
            first_seen_unix_ms: 0,
            last_seen_unix_ms: 0,
        };
        (key, counters)
    }

    /// `app_identity_id` is `app-{pid}`, so alphabetical order over the id
    /// and numeric order over the pid agree only for single-digit pids -
    /// tests below stay in that range so the expected order is legible.
    fn app_for(key: &ProcessKey) -> AppRef {
        AppRef {
            app_identity_id: format!("app-{}", key.pid),
            display_name: format!("proc{}", key.pid),
            exe_path: None,
            pid: Some(key.pid),
            services: Vec::new(),
            systemd_unit: None,
            system_process: false,
        }
    }

    fn app_ids(view: &LiveView) -> Vec<String> {
        view.apps
            .iter()
            .map(|a| a.app.app_identity_id.clone())
            .collect()
    }

    /// Total order: apps with identical byte totals still sort into one
    /// deterministic sequence, regardless of the order flows are supplied
    /// in. Reverting to the old bytes-first comparator keeps this passing
    /// too (equal totals hit its tiebreak) - this test alone does not
    /// distinguish the two sorts; `stable_order_survives_changing_totals`
    /// below is the one that catches the regression.
    #[test]
    fn identical_totals_sort_into_one_deterministic_order() {
        let flows = [flow(1, 100), flow(2, 100), flow(3, 100)];
        let hosts = HostResolver::default();
        let expected = vec![
            "app-1".to_string(),
            "app-2".to_string(),
            "app-3".to_string(),
        ];

        // Same three flows, four different input orderings.
        let orderings: [[usize; 3]; 4] = [[0, 1, 2], [2, 1, 0], [1, 2, 0], [2, 0, 1]];
        for ordering in orderings {
            let input: Vec<_> = ordering.iter().map(|&i| flows[i]).collect();
            let view = LiveViewBuilder.build(&input, app_for, &hosts, &capabilities(), 1_000, 1);
            assert_eq!(
                app_ids(&view),
                expected,
                "ordering {ordering:?} produced a different sequence"
            );
        }
    }

    /// Stability across ticks: the same set of apps, with byte totals that
    /// change between ticks (as they do every second in production), must
    /// still emit the same row order both times. This is the case a
    /// bytes-first primary sort fails: swapping which app leads in bytes
    /// swaps their rows.
    #[test]
    fn stable_order_survives_changing_totals() {
        let hosts = HostResolver::default();

        let tick_a = [flow(1, 10), flow(2, 500), flow(3, 50)];
        let view_a = LiveViewBuilder.build(&tick_a, app_for, &hosts, &capabilities(), 1_000, 1);

        // Same three apps next tick, totals now favour a different app.
        let tick_b = [flow(1, 900), flow(2, 20), flow(3, 60)];
        let view_b = LiveViewBuilder.build(&tick_b, app_for, &hosts, &capabilities(), 1_000, 2);

        assert_eq!(
            app_ids(&view_a),
            app_ids(&view_b),
            "row order changed between ticks even though the app set did not"
        );
        assert_eq!(app_ids(&view_a), vec!["app-1", "app-2", "app-3"]);
    }

    /// Guard the tiebreak: two apps equal on every field but their identity
    /// id (same display name, same byte total) still sort deterministically
    /// by that id.
    #[test]
    fn equal_apps_break_ties_on_identity_id() {
        let key_a = FlowKey {
            process: ProcessKey {
                pid: 9,
                start_time_ticks: 0,
            },
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            remote_ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            remote_port: 443,
        };
        let key_b = FlowKey {
            process: ProcessKey {
                pid: 5,
                start_time_ticks: 0,
            },
            transport: Transport::Tcp,
            direction: Direction::Outbound,
            remote_ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            remote_port: 443,
        };
        let counters = |t: u64| FlowCounters {
            bytes_sent: t / 2,
            bytes_recv: t - t / 2,
            packets_sent: 0,
            packets_recv: 0,
            connections: 1,
            first_seen_unix_ms: 0,
            last_seen_unix_ms: 0,
        };
        // Same display name for both pids, so only the identity id differs.
        let same_name = |key: &ProcessKey| AppRef {
            app_identity_id: format!("app-{}", key.pid),
            display_name: "shared-name".to_string(),
            exe_path: None,
            pid: Some(key.pid),
            services: Vec::new(),
            systemd_unit: None,
            system_process: false,
        };
        let hosts = HostResolver::default();
        let input = [(key_a, counters(100)), (key_b, counters(100))];
        let view = LiveViewBuilder.build(&input, same_name, &hosts, &capabilities(), 1_000, 1);
        assert_eq!(app_ids(&view), vec!["app-5", "app-9"]);
    }

    fn watch(bps: u64) -> BandwidthThreshold {
        BandwidthThreshold {
            app_identity_id: None,
            direction: Direction::Unknown,
            bps,
            source: ThresholdSource::EventWatch,
        }
    }

    /// Crossing verdicts (`above`) produced for one window of `total` bytes
    /// (or no traffic at all when `None`).
    fn crossings(
        detector: &mut ActivityDetector,
        total: Option<u64>,
        ts: i64,
    ) -> Vec<(bool, ThresholdSource)> {
        let flows: Vec<_> = total.map(|bytes| flow(1, bytes)).into_iter().collect();
        let view = LiveViewBuilder.build(
            &flows,
            app_for,
            &HostResolver::default(),
            &capabilities(),
            1_000,
            ts,
        );
        detector
            .detect(&view, &NetworkSettings::default())
            .into_iter()
            .filter_map(|event| match event {
                ActivityEvent::BandwidthThresholdCrossed { above, source, .. } => {
                    Some((above, source))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn watch_threshold_fires_once_and_holds_until_ninety_percent() {
        let mut detector = ActivityDetector::new([]);
        detector.set_watch_threshold(Some(watch(1_000)));
        let up = vec![(true, ThresholdSource::EventWatch)];
        let down = vec![(false, ThresholdSource::EventWatch)];

        assert_eq!(crossings(&mut detector, Some(1_500), 1), up);
        assert!(crossings(&mut detector, Some(1_500), 2).is_empty());
        assert!(crossings(&mut detector, Some(950), 3).is_empty());
        assert!(crossings(&mut detector, Some(1_200), 4).is_empty());
        assert!(crossings(&mut detector, Some(900), 5).is_empty());
        assert_eq!(crossings(&mut detector, Some(800), 6), down);
        assert!(crossings(&mut detector, Some(950), 7).is_empty());
        assert_eq!(crossings(&mut detector, Some(1_500), 8), up);
    }

    fn crossings_for(
        detector: &mut ActivityDetector,
        pid: u32,
        total: u64,
        window_ms: u32,
        ts: i64,
    ) -> usize {
        let view = LiveViewBuilder.build(
            &[flow(pid, total)],
            app_for,
            &HostResolver::default(),
            &capabilities(),
            window_ms,
            ts,
        );
        detector
            .detect(&view, &NetworkSettings::default())
            .into_iter()
            .filter(|e| matches!(e, ActivityEvent::BandwidthThresholdCrossed { .. }))
            .count()
    }

    #[test]
    fn short_window_never_fires() {
        let mut detector = ActivityDetector::new([]);
        detector.set_watch_threshold(Some(watch(1_000)));
        assert_eq!(crossings_for(&mut detector, 1, 1_000_000, 5, 1), 0);
        assert_eq!(crossings_for(&mut detector, 1, 1_500, 1_000, 2), 1);
    }

    #[test]
    fn pseudo_processes_never_fire() {
        let mut detector = ActivityDetector::new([]);
        detector.set_watch_threshold(Some(watch(1_000)));
        assert_eq!(crossings_for(&mut detector, 0, 1_000_000, 1_000, 1), 0);
        assert_eq!(crossings_for(&mut detector, 4, 1_000_000, 1_000, 2), 0);
        assert_eq!(crossings_for(&mut detector, 1, 1_500, 1_000, 3), 1);
    }

    #[test]
    fn watch_threshold_rearms_when_the_app_disappears() {
        let mut detector = ActivityDetector::new([]);
        detector.set_watch_threshold(Some(watch(1_000)));
        assert_eq!(crossings(&mut detector, Some(1_500), 1).len(), 1);
        assert_eq!(
            crossings(&mut detector, None, 2),
            vec![(false, ThresholdSource::EventWatch)]
        );
        assert_eq!(crossings(&mut detector, Some(1_500), 3).len(), 1);
    }

    fn directional(direction: Direction, bps: u64) -> BandwidthThreshold {
        BandwidthThreshold {
            direction,
            ..watch(bps)
        }
    }

    /// Directions of every crossing in a one-second window where app 1
    /// sent `sent` and received `recv` bytes.
    fn directions(
        detector: &mut ActivityDetector,
        sent: u64,
        recv: u64,
        ts: i64,
    ) -> Vec<(Direction, bool)> {
        let (key, mut counters) = flow(1, 0);
        counters.bytes_sent = sent;
        counters.bytes_recv = recv;
        let view = LiveViewBuilder.build(
            &[(key, counters)],
            app_for,
            &HostResolver::default(),
            &capabilities(),
            1_000,
            ts,
        );
        detector
            .detect(&view, &NetworkSettings::default())
            .into_iter()
            .filter_map(|event| match event {
                ActivityEvent::BandwidthThresholdCrossed {
                    direction, above, ..
                } => Some((direction, above)),
                _ => None,
            })
            .collect()
    }

    fn three_directions() -> ActivityDetector {
        let mut detector = ActivityDetector::new([]);
        detector.set_watch_thresholds(vec![
            directional(Direction::Unknown, 10_000),
            directional(Direction::Inbound, 1_000),
            directional(Direction::Outbound, 1_000),
        ]);
        detector
    }

    #[test]
    fn only_the_exceeded_direction_fires() {
        let mut detector = three_directions();
        assert_eq!(
            directions(&mut detector, 0, 1_500, 1),
            vec![(Direction::Inbound, true)]
        );
        assert!(directions(&mut detector, 0, 1_500, 2).is_empty());
    }

    #[test]
    fn each_direction_keeps_its_own_hysteresis() {
        let mut detector = three_directions();
        let first = directions(&mut detector, 1_500, 1_500, 1);
        assert_eq!(first.len(), 2);
        assert!(first.contains(&(Direction::Inbound, true)));
        assert!(first.contains(&(Direction::Outbound, true)));
        // Outbound drops below 90 percent while inbound holds in its band.
        assert_eq!(
            directions(&mut detector, 800, 950, 2),
            vec![(Direction::Outbound, false)]
        );
        assert_eq!(
            directions(&mut detector, 800, 800, 3),
            vec![(Direction::Inbound, false)]
        );
    }

    #[test]
    fn changing_or_removing_the_watch_threshold_resets_state_silently() {
        let mut detector = ActivityDetector::new([]);
        detector.set_watch_threshold(Some(watch(1_000)));
        assert_eq!(crossings(&mut detector, Some(1_500), 1).len(), 1);

        detector.set_watch_threshold(Some(watch(1_200)));
        assert_eq!(crossings(&mut detector, Some(1_500), 2).len(), 1);

        detector.set_watch_threshold(None);
        assert!(crossings(&mut detector, Some(1_500), 3).is_empty());
        assert!(crossings(&mut detector, None, 4).is_empty());
    }
}
