//! Source-agnostic attribution engine: folds [`FlowEvent`]s and
//! [`DnsObservation`]s into live views, 1-minute rollups, identity upserts
//! and activity signals. Pure state machine (no I/O), unit-testable.
//!
//! Nothing here is Linux-specific; it is a candidate for hoisting into
//! `network/common` (kept private to `linux/` per the ownership rules).

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use uplink_core::identity::{AppIdentity, ProcessKey};
use uplink_core::time::Timestamp;
use uplink_proto::network::{
    ActivityEvent, AppRef, AppTraffic, BandwidthThreshold, CollectionMode, Direction, FlowRollup,
    FlowStat, HostSource, LiveView, NetworkCapabilities, NetworkSettings, RemoteEndpoint,
    Transport,
};
use uplink_proto::query::UnixMs;
use uplink_proto::reachability::HopEnrichment;

use super::identity::ResolvedApp;
use super::SOURCE_POLL;
use crate::network::common::{
    DnsCache, DnsObservation, FirstSeenTracker, FlowAggregator, FlowCounters, FlowEvent,
};
use crate::network::throughput_watch::{is_above, is_watch_slot, watch_slot, MAX_WATCH_THRESHOLDS};

/// Process attributions unused for this long are forgotten.
const APP_IDLE_MS: i64 = 10 * 60_000;
const ENRICH_BATCH: usize = 64;
const ENRICH_CAPACITY: usize = 16_384;

pub struct LiveTick {
    pub view: LiveView,
    pub activities: Vec<ActivityEvent>,
    /// Remote IPs not yet sent to enrichment.
    pub enrich: Vec<IpAddr>,
}

/// Times live windows on the monotonic clock, which also stands still while
/// the machine is suspended, so rates divide by the time traffic could flow.
#[derive(Debug)]
pub struct LiveClock {
    closed: Instant,
}

impl LiveClock {
    pub fn new(now: Instant) -> Self {
        Self { closed: now }
    }

    /// How often to close a window for the configured live interval.
    pub fn period(configured_ms: u32) -> Duration {
        Duration::from_millis(u64::from(configured_ms)).max(SOURCE_POLL)
    }

    /// Ends the current window and returns its length, never below the
    /// source poll.
    pub fn close(&mut self, now: Instant) -> u32 {
        let elapsed = now.saturating_duration_since(self.closed).max(SOURCE_POLL);
        self.closed = now;
        u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX)
    }
}

type RollupKey = (UnixMs, String, Transport, IpAddr, u16);

pub struct NetworkEngine {
    aggregator: FlowAggregator,
    dns: DnsCache,
    /// One entry per IP already sent to enrichment; an entry whose `rdns`
    /// is `None` means it answered without a name (do not ask again).
    enrichment: HashMap<IpAddr, HopEnrichment>,
    enrichment_generation: u64,
    apps: HashMap<ProcessKey, (ResolvedApp, UnixMs)>,
    announced: FirstSeenTracker<String>,
    active_identities: HashMap<String, AppIdentity>,
    capabilities: NetworkCapabilities,
    settings: NetworkSettings,
    thresholds: HashMap<(usize, String), (bool, AppRef)>,
    watch: Vec<BandwidthThreshold>,
}

impl NetworkEngine {
    pub fn new(
        settings: NetworkSettings,
        known_app_ids: impl IntoIterator<Item = String>,
        capabilities: NetworkCapabilities,
    ) -> Self {
        Self {
            aggregator: FlowAggregator::default(),
            dns: DnsCache::default(),
            enrichment: HashMap::new(),
            enrichment_generation: 0,
            apps: HashMap::new(),
            announced: FirstSeenTracker::new(known_app_ids),
            active_identities: HashMap::new(),
            capabilities,
            settings,
            thresholds: HashMap::new(),
            watch: Vec::new(),
        }
    }

    pub fn settings(&self) -> &NetworkSettings {
        &self.settings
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
            self.thresholds
                .retain(|(index, _), _| !is_watch_slot(*index));
            self.watch = watch;
        }
    }

    pub fn set_settings(&mut self, settings: NetworkSettings) {
        if settings.bandwidth_thresholds != self.settings.bandwidth_thresholds {
            self.thresholds
                .retain(|(index, _), _| is_watch_slot(*index));
        }
        self.settings = settings;
    }

    pub fn capabilities(&self) -> &NetworkCapabilities {
        &self.capabilities
    }

    /// `true` when anything changed.
    pub fn set_capabilities(&mut self, capabilities: NetworkCapabilities) -> bool {
        let changed = capabilities != self.capabilities;
        self.capabilities = capabilities;
        changed
    }

    pub fn dropped_events(&self) -> u64 {
        self.aggregator.dropped_events()
    }

    /// Byte fields are `None` (never `0`) when the source cannot count them.
    fn bytes_visible(&self, transport: Transport) -> bool {
        bytes_visible(&self.capabilities, transport)
    }

    pub fn record_flow(&mut self, event: FlowEvent, app: &ResolvedApp) -> Option<ActivityEvent> {
        match self.apps.entry(event.key.process) {
            Entry::Occupied(mut e) => e.get_mut().1 = event.ts_unix_ms,
            Entry::Vacant(v) => {
                v.insert((app.clone(), event.ts_unix_ms));
            }
        }
        let app_id = app.identity.id.clone();
        if !self.active_identities.contains_key(&app_id) {
            self.active_identities
                .insert(app_id.clone(), app.identity.clone());
        }
        self.aggregator.record(event);
        let first = self.announced.observe(app_id);
        (first && self.settings.first_connection_events).then(|| ActivityEvent::NewAppConnection {
            app: app.app.clone(),
            remote: self.remote(event.key.remote_ip, event.key.remote_port, event.ts_unix_ms),
            transport: event.key.transport,
            ts_unix_ms: event.ts_unix_ms,
        })
    }

    pub fn record_dns(&mut self, observation: &DnsObservation) {
        self.dns.observe(observation);
    }

    /// The endpoint for `ip`, named from the observed DNS answer when there
    /// is one and from reverse DNS otherwise, carrying whatever
    /// geolocation/ASN enrichment supplied (all `None` for private/bogon
    /// addresses, which are never looked up).
    pub fn remote(&self, ip: IpAddr, port: u16, now: UnixMs) -> RemoteEndpoint {
        let enrichment = self.enrichment.get(&ip);
        let (host, host_source) = match self.dns.lookup(&ip, now) {
            Some(name) => (Some(name.to_string()), HostSource::DnsObserved),
            None => match enrichment.and_then(|entry| entry.rdns.clone()) {
                Some(name) => (Some(name), HostSource::ReverseDns),
                None => (None, HostSource::None),
            },
        };
        RemoteEndpoint::new(ip, port, host, host_source).with_enrichment(enrichment)
    }

    /// Every open flow (idle ones included, with their idle time) and the
    /// traffic of the window just ended; flows idle past
    /// `live_idle_prune_secs` are pruned first.
    pub fn tick_live(&mut self, now: UnixMs, window_ms: u32) -> LiveTick {
        self.tick(now, window_ms, true)
    }

    /// [`Self::tick_live`], building the flow rows only `with_rows`. The
    /// per-app totals, activities and enrichment requests do not depend on it.
    pub fn tick(&mut self, now: UnixMs, window_ms: u32, with_rows: bool) -> LiveTick {
        let window = u64::from(window_ms);
        let mut flows = Vec::new();
        let mut apps: HashMap<String, AppTraffic> = HashMap::new();
        let mut enrich = Vec::new();
        let prune_ms = self.settings.live_idle_prune_ms();
        let capabilities = self.capabilities.clone();
        let live = self.aggregator.live_snapshot(now, prune_ms, |key| {
            bytes_visible(&capabilities, key.transport)
        });
        for live_flow in live {
            let (key, counters) = (live_flow.key, live_flow.counters);
            let Some((resolved, _)) = self.apps.get(&key.process) else {
                continue;
            };
            let visible = self.bytes_visible(key.transport);
            // A DNS name says nothing about geolocation or ASN, so every
            // not-yet-enriched remote is queued, named or not.
            if enrich.len() < ENRICH_BATCH
                && !self.enrichment.contains_key(&key.remote_ip)
                && !key.remote_ip.is_loopback()
                && !enrich.contains(&key.remote_ip)
            {
                enrich.push(key.remote_ip);
            }
            let tx_bps = visible.then(|| counters.tx_bps(window));
            let rx_bps = visible.then(|| counters.rx_bps(window));
            let bytes_sent = visible.then_some(counters.bytes_sent);
            let bytes_recv = visible.then_some(counters.bytes_recv);
            let entry = apps
                .entry(resolved.identity.id.clone())
                .or_insert_with(|| AppTraffic {
                    app: resolved.app.clone(),
                    tx_bps: None,
                    rx_bps: None,
                    bytes_sent: None,
                    bytes_recv: None,
                    active_flows: 0,
                });
            entry.active_flows += 1;
            add_opt(&mut entry.tx_bps, tx_bps);
            add_opt(&mut entry.rx_bps, rx_bps);
            add_opt(&mut entry.bytes_sent, bytes_sent);
            add_opt(&mut entry.bytes_recv, bytes_recv);
            if !with_rows {
                continue;
            }
            flows.push(FlowStat {
                app: resolved.app.clone(),
                transport: key.transport,
                direction: key.direction,
                remote: self.remote(key.remote_ip, key.remote_port, now),
                bytes_sent,
                bytes_recv,
                tx_bps,
                rx_bps,
                connection_count: counters.connections,
                first_seen_unix_ms: counters.first_seen_unix_ms,
                last_seen_unix_ms: counters.last_seen_unix_ms,
                idle_secs: if visible { live_flow.idle_secs() } else { None },
            });
        }
        for ip in &enrich {
            if self.enrichment.len() >= ENRICH_CAPACITY {
                self.enrichment.clear();
            }
            self.enrichment.insert(*ip, HopEnrichment::default());
        }
        let activities = self.evaluate_thresholds(&apps, now);
        let mut apps: Vec<AppTraffic> = apps.into_values().collect();
        apps.sort_by(|a, b| a.app.app_identity_id.cmp(&b.app.app_identity_id));
        LiveTick {
            view: LiveView {
                ts_unix_ms: now,
                window_ms,
                apps,
                flows,
                capabilities: self.capabilities.clone(),
            },
            activities,
            enrich,
        }
    }

    fn evaluate_thresholds(
        &mut self,
        apps: &HashMap<String, AppTraffic>,
        now: UnixMs,
    ) -> Vec<ActivityEvent> {
        let mut events = Vec::new();
        if !self.capabilities.byte_counts_available {
            return events;
        }
        let thresholds = self.settings.bandwidth_thresholds.iter().enumerate().chain(
            self.watch
                .iter()
                .enumerate()
                .map(|(n, watch)| (watch_slot(n), watch)),
        );
        for (index, threshold) in thresholds {
            for (app_id, traffic) in apps {
                if threshold
                    .app_identity_id
                    .as_ref()
                    .is_some_and(|id| id != app_id)
                {
                    continue;
                }
                let tx = traffic.tx_bps.unwrap_or(0.0);
                let rx = traffic.rx_bps.unwrap_or(0.0);
                let observed = match threshold.direction {
                    Direction::Outbound => tx,
                    Direction::Inbound => rx,
                    Direction::Unknown => tx + rx,
                };
                let previous = self
                    .thresholds
                    .get(&(index, app_id.clone()))
                    .is_some_and(|(was, _)| *was);
                let above = is_above(threshold, observed, previous);
                self.thresholds
                    .insert((index, app_id.clone()), (above, traffic.app.clone()));
                if above != previous {
                    events.push(ActivityEvent::BandwidthThresholdCrossed {
                        app: traffic.app.clone(),
                        direction: threshold.direction,
                        observed_bps: observed,
                        threshold_bps: threshold.bps,
                        above,
                        ts_unix_ms: now,
                        source: threshold.source,
                    });
                }
            }
            for ((i, app_id), (above, app)) in self.thresholds.iter_mut() {
                if *i == index && *above && !apps.contains_key(app_id) {
                    *above = false;
                    events.push(ActivityEvent::BandwidthThresholdCrossed {
                        app: app.clone(),
                        direction: threshold.direction,
                        observed_bps: 0.0,
                        threshold_bps: threshold.bps,
                        above: false,
                        ts_unix_ms: now,
                        source: threshold.source,
                    });
                }
            }
        }
        events
    }

    /// Drops cached enrichment when the enricher's generation moved, so
    /// those IPs are queued again by the next tick.
    pub fn sync_enrichment_generation(&mut self, generation: u64) {
        if self.enrichment_generation != generation {
            self.enrichment_generation = generation;
            self.enrichment.clear();
        }
    }

    /// Forgets the placeholder entries of IPs that could not be handed to the
    /// enricher, so the next tick queues them again.
    pub fn release_enrichment(&mut self, ips: &[IpAddr]) {
        for ip in ips {
            self.enrichment.remove(ip);
        }
    }

    pub fn apply_enrichment(&mut self, ips: &[IpAddr], results: Vec<HopEnrichment>) {
        for (ip, mut result) in ips.iter().zip(results) {
            result.rdns = result.rdns.filter(|name| !name.is_empty());
            self.enrichment.insert(*ip, result);
        }
    }

    /// Completed (or, with `flush_all`, every) bucket merged per
    /// `(bucket, app, transport, remote)`.
    pub fn drain_rollups(&mut self, now: UnixMs, flush_all: bool) -> Vec<FlowRollup> {
        let buckets = if flush_all {
            self.aggregator.drain_all()
        } else {
            self.aggregator.drain_completed(now)
        };
        let mut merged: HashMap<RollupKey, FlowCounters> = HashMap::new();
        for bucket in buckets {
            let Some((resolved, _)) = self.apps.get(&bucket.key.process) else {
                continue;
            };
            let key = (
                bucket.bucket_start_unix_ms,
                resolved.identity.id.clone(),
                bucket.key.transport,
                bucket.key.remote_ip,
                bucket.key.remote_port,
            );
            match merged.entry(key) {
                Entry::Occupied(mut e) => e.get_mut().merge(&bucket.counters),
                Entry::Vacant(v) => {
                    v.insert(bucket.counters);
                }
            }
        }
        let mut rows: Vec<FlowRollup> = merged
            .into_iter()
            .map(|((start, app_identity_id, transport, ip, port), c)| {
                let visible = self.bytes_visible(transport);
                FlowRollup {
                    bucket_start_unix_ms: start,
                    app_identity_id,
                    transport,
                    remote: self.remote(ip, port, now),
                    bytes_sent: visible.then_some(c.bytes_sent),
                    bytes_recv: visible.then_some(c.bytes_recv),
                    connection_count: c.connections,
                }
            })
            .collect();
        rows.sort_by(|a, b| {
            (a.bucket_start_unix_ms, &a.app_identity_id)
                .cmp(&(b.bucket_start_unix_ms, &b.app_identity_id))
        });
        if !flush_all {
            self.apps
                .retain(|_, (_, last)| now.saturating_sub(*last) < APP_IDLE_MS);
        }
        rows
    }

    /// Identities active since the last call, with `last_seen = now`.
    pub fn take_identities(&mut self, now: Timestamp) -> Vec<AppIdentity> {
        self.active_identities
            .drain()
            .map(|(_, mut identity)| {
                identity.last_seen = now;
                identity
            })
            .collect()
    }
}

fn bytes_visible(capabilities: &NetworkCapabilities, transport: Transport) -> bool {
    capabilities.byte_counts_available
        && !(capabilities.mode == CollectionMode::OwnUserSockets && transport == Transport::Udp)
}

fn add_opt<T: std::ops::Add<Output = T> + Copy>(total: &mut Option<T>, value: Option<T>) {
    if let Some(value) = value {
        *total = Some(match *total {
            Some(t) => t + value,
            None => value,
        });
    }
}
