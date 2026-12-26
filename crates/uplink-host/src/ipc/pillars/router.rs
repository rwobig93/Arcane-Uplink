//! [`PillarRouter`]: routes pillar requests and subscriptions to the agent
//! while connected and to the in-process fallback otherwise, applies the
//! client-side tier guard and owns the subscription registry.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;
use uplink_core::tier::PermissionTier;

use super::catalog::PillarCatalog;
use super::{PillarError, PillarMessage, PillarReply};
use crate::hostlog::host_log;

/// Delay before re-subscribing a stream that ended while still connected;
/// doubles up to the maximum and resets on the first event.
const RESUBSCRIBE_MIN_BACKOFF: Duration = Duration::from_millis(250);
const RESUBSCRIBE_MAX_BACKOFF: Duration = Duration::from_secs(10);

/// Where a call is served; serialised as `"agent"` / `"fallback"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RouteMode {
    Agent,
    Fallback,
}

impl RouteMode {
    pub fn from_connected(connected: bool) -> Self {
        if connected {
            Self::Agent
        } else {
            Self::Fallback
        }
    }
}

pub enum RouteOutcome {
    Data(Value),
    Degraded { reason: String },
}

pub enum RouteSubscription {
    /// Dropping the receiver ends the upstream subscription.
    Stream(mpsc::Receiver<Value>),
    Degraded {
        reason: String,
    },
}

#[async_trait]
pub trait PillarRoute: Send + Sync + 'static {
    async fn request(&self, pillar: &str, command: Value) -> Result<RouteOutcome, PillarError>;
    async fn subscribe(&self, pillar: &str, topic: Value)
        -> Result<RouteSubscription, PillarError>;
    /// Frees resources once this route stops being the active one.
    async fn release(&self) {}
}

pub trait SubscriptionSink: Send + Sync + 'static {
    /// `false` once the receiver is gone.
    fn send(&self, message: PillarMessage) -> bool;
}

/// Client-side UX guard (the agent stays the authority and authorises every
/// request): the fallback only serves reads; `Configure` needs the agent, and
/// so would `Act` - which no pillar has, so the agent refuses it anyway.
pub fn tier_allowed(tier: PermissionTier, mode: RouteMode) -> bool {
    matches!(
        (tier, mode),
        (PermissionTier::Read, _)
            | (
                PermissionTier::Configure | PermissionTier::Act,
                RouteMode::Agent
            )
    )
}

#[derive(Clone)]
struct Routes {
    agent: Arc<dyn PillarRoute>,
    fallback: Arc<dyn PillarRoute>,
}

impl Routes {
    fn get(&self, mode: RouteMode) -> &Arc<dyn PillarRoute> {
        match mode {
            RouteMode::Agent => &self.agent,
            RouteMode::Fallback => &self.fallback,
        }
    }
}

struct Entry {
    owner: String,
    task: AbortHandle,
}

#[derive(Default)]
struct Registry {
    next_id: AtomicU64,
    entries: Mutex<HashMap<u64, Entry>>,
}

impl Registry {
    fn entries(&self) -> MutexGuard<'_, HashMap<u64, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct PillarRouter {
    catalog: PillarCatalog,
    routes: Routes,
    connected: watch::Receiver<bool>,
    registry: Arc<Registry>,
}

impl PillarRouter {
    pub fn new(
        catalog: PillarCatalog,
        agent: Arc<dyn PillarRoute>,
        fallback: Arc<dyn PillarRoute>,
        connected: watch::Receiver<bool>,
    ) -> Self {
        Self {
            catalog,
            routes: Routes { agent, fallback },
            connected,
            registry: Arc::default(),
        }
    }

    pub fn mode(&self) -> RouteMode {
        RouteMode::from_connected(*self.connected.borrow())
    }

    /// Tier of `command` for `pillar` (validates its shape).
    pub fn command_tier(
        &self,
        pillar: &str,
        command: &Value,
    ) -> Result<PermissionTier, PillarError> {
        self.catalog.get(pillar)?.command_tier(command)
    }

    /// Tier of `topic` for `pillar` (validates its shape).
    pub fn topic_tier(&self, pillar: &str, topic: &Value) -> Result<PermissionTier, PillarError> {
        self.catalog.get(pillar)?.topic_tier(topic)
    }

    /// Validates `command` against the pillar, then serves it on the active
    /// route. A read the agent drops mid-flight is retried on the fallback.
    pub async fn request(&self, pillar: &str, command: Value) -> Result<PillarReply, PillarError> {
        let tier = self.catalog.get(pillar)?.command_tier(&command)?;
        let mode = self.mode();
        // Only a read on the agent route can be retried on the fallback; every other
        // command is moved into its single attempt.
        if mode != RouteMode::Agent || !tier_allowed(tier, RouteMode::Fallback) {
            let result = self.request_via(mode, tier, pillar, command).await;
            if mode == RouteMode::Agent && matches!(result, Err(PillarError::NotConnected)) {
                return Err(PillarError::TierNotAllowed {
                    tier,
                    mode: RouteMode::Fallback,
                });
            }
            return result;
        }
        let result = self.request_via(mode, tier, pillar, command.clone()).await;
        if matches!(result, Err(PillarError::NotConnected)) {
            return self
                .request_via(RouteMode::Fallback, tier, pillar, command)
                .await;
        }
        result
    }

    async fn request_via(
        &self,
        mode: RouteMode,
        tier: PermissionTier,
        pillar: &str,
        command: Value,
    ) -> Result<PillarReply, PillarError> {
        if !tier_allowed(tier, mode) {
            return Err(PillarError::TierNotAllowed { tier, mode });
        }
        Ok(
            match self.routes.get(mode).request(pillar, command).await? {
                RouteOutcome::Data(data) => PillarReply::Ok { source: mode, data },
                RouteOutcome::Degraded { reason } => PillarReply::Degraded { reason },
            },
        )
    }

    /// Validates `topic`, then streams it into `sink` (re-routing on every
    /// mode change) until unsubscribed, the owner closes or the sink is gone.
    pub fn subscribe(
        &self,
        owner: &str,
        pillar: &str,
        topic: Value,
        sink: impl SubscriptionSink,
    ) -> Result<u64, PillarError> {
        self.subscribe_with(owner, pillar, topic, |_| sink)
    }

    /// Like [`Self::subscribe`], but hands the new subscription id to
    /// `make_sink` before any event can flow, so the sink can tag its output.
    pub fn subscribe_with<S: SubscriptionSink>(
        &self,
        owner: &str,
        pillar: &str,
        topic: Value,
        make_sink: impl FnOnce(u64) -> S,
    ) -> Result<u64, PillarError> {
        let tier = self.catalog.get(pillar)?.topic_tier(&topic)?;
        if !tier_allowed(tier, RouteMode::Agent) {
            return Err(PillarError::TierNotAllowed {
                tier,
                mode: RouteMode::Agent,
            });
        }
        let id = self.registry.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let sink = make_sink(id);
        let stream = SubscriptionStream {
            pillar: pillar.to_string(),
            topic,
            routes: self.routes.clone(),
            connected: self.connected.clone(),
            sink: Box::new(sink),
            backoff: RESUBSCRIBE_MIN_BACKOFF,
        };
        let registry = Arc::clone(&self.registry);
        // Held across the spawn so the task's own removal cannot run before the insert.
        let mut entries = self.registry.entries();
        let task = tokio::spawn(async move {
            stream.run().await;
            registry.entries().remove(&id);
        })
        .abort_handle();
        entries.insert(
            id,
            Entry {
                owner: owner.to_string(),
                task,
            },
        );
        Ok(id)
    }

    /// `false` when `id` was not active.
    pub fn unsubscribe(&self, id: u64) -> bool {
        let entry = self.registry.entries().remove(&id);
        entry.map(|entry| entry.task.abort()).is_some()
    }

    /// The owner that opened subscription `id`, `None` once it ended.
    pub fn subscription_owner(&self, id: u64) -> Option<String> {
        self.registry
            .entries()
            .get(&id)
            .map(|entry| entry.owner.clone())
    }

    /// Ends every subscription opened by `owner` (a window label).
    pub fn close_owner(&self, owner: &str) -> usize {
        let mut entries = self.registry.entries();
        let before = entries.len();
        entries.retain(|_, entry| {
            let keep = entry.owner != owner;
            if !keep {
                entry.task.abort();
            }
            keep
        });
        before - entries.len()
    }

    #[cfg(test)]
    fn subscription_count(&self) -> usize {
        self.registry.entries().len()
    }

    /// Reports every mode change and releases the fallback once the agent is
    /// back. Runs for the lifetime of the connection watch.
    pub async fn watch_mode(self: Arc<Self>, on_change: impl Fn(RouteMode) + Send + 'static) {
        let mut connected = self.connected.clone();
        while connected.changed().await.is_ok() {
            let mode = RouteMode::from_connected(*connected.borrow_and_update());
            // A flip is a connection-lifecycle event (the watch only fires on
            // a real change), so it may go in the host log; lets a live-view
            // blank be correlated with the source switch.
            host_log!(
                "pillars: route mode -> {mode:?} ({} subscription(s) re-routing)",
                self.registry.entries().len()
            );
            if mode == RouteMode::Agent {
                self.routes.fallback.release().await;
            }
            on_change(mode);
        }
    }
}

struct SubscriptionStream {
    pillar: String,
    topic: Value,
    routes: Routes,
    connected: watch::Receiver<bool>,
    sink: Box<dyn SubscriptionSink>,
    backoff: Duration,
}

/// How a forwarded upstream stream finished.
enum Forwarded {
    /// The subscription is over.
    Closed,
    /// The connection mode changed; subscribe on the other route.
    Reroute,
    /// The upstream ended while the mode stayed the same.
    Ended,
}

impl SubscriptionStream {
    async fn run(mut self) {
        loop {
            let mode = RouteMode::from_connected(*self.connected.borrow_and_update());
            let route = Arc::clone(self.routes.get(mode));
            let open = match route.subscribe(&self.pillar, self.topic.clone()).await {
                Ok(RouteSubscription::Stream(events)) => match self.forward(events, mode).await {
                    Forwarded::Closed => false,
                    Forwarded::Reroute => true,
                    Forwarded::Ended => self.resubscribe_after_end().await,
                },
                Ok(RouteSubscription::Degraded { reason }) => {
                    self.sink.send(PillarMessage::Degraded { reason })
                        && self.wait_for_switch(mode).await
                }
                Err(PillarError::NotConnected) => self.wait_for_switch(mode).await,
                Err(error) => {
                    self.sink.send(PillarMessage::Error { error })
                        && self.wait_for_switch(mode).await
                }
            };
            if !open {
                return;
            }
        }
    }

    async fn forward(&mut self, mut events: mpsc::Receiver<Value>, mode: RouteMode) -> Forwarded {
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(data) => {
                        self.backoff = RESUBSCRIBE_MIN_BACKOFF;
                        if !self.sink.send(PillarMessage::Event { source: mode, data }) {
                            return Forwarded::Closed;
                        }
                    }
                    None => return Forwarded::Ended,
                },
                changed = self.connected.changed() => {
                    if changed.is_err() {
                        return Forwarded::Closed;
                    }
                    if RouteMode::from_connected(*self.connected.borrow_and_update()) != mode {
                        return Forwarded::Reroute;
                    }
                }
            }
        }
    }

    /// Tells the sink the stream died, then waits out the backoff (or a mode
    /// switch) before the caller subscribes again. `false` ends the subscription.
    async fn resubscribe_after_end(&mut self) -> bool {
        if !self.sink.send(PillarMessage::Degraded {
            reason: "subscription stream ended".into(),
        }) {
            return false;
        }
        let delay = self.backoff;
        self.backoff = (delay * 2).min(RESUBSCRIBE_MAX_BACKOFF);
        tokio::select! {
            () = tokio::time::sleep(delay) => true,
            changed = self.connected.changed() => changed.is_ok(),
        }
    }

    async fn wait_for_switch(&mut self, mode: RouteMode) -> bool {
        self.connected
            .wait_for(|connected| RouteMode::from_connected(*connected) != mode)
            .await
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use serde_json::json;
    use tokio::time::timeout;

    use super::super::fallback::FallbackRoute;
    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    #[derive(Default)]
    struct FakeRoute {
        name: &'static str,
        request_error: Option<PillarError>,
        degraded: bool,
        calls: Mutex<Vec<String>>,
        streams: Mutex<Vec<mpsc::Sender<Value>>>,
        releases: AtomicUsize,
    }

    impl FakeRoute {
        fn new(name: &'static str) -> Self {
            Self {
                name,
                ..Self::default()
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        async fn stream(&self, nth: usize) -> mpsc::Sender<Value> {
            timeout(WAIT, async {
                loop {
                    let sender = self.streams.lock().unwrap().get(nth).cloned();
                    if let Some(sender) = sender {
                        return sender;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("route was never subscribed")
        }
    }

    #[async_trait]
    impl PillarRoute for FakeRoute {
        async fn request(
            &self,
            pillar: &str,
            _command: Value,
        ) -> Result<RouteOutcome, PillarError> {
            self.calls.lock().unwrap().push(format!("request:{pillar}"));
            match &self.request_error {
                Some(error) => Err(error.clone()),
                None => Ok(RouteOutcome::Data(json!({ "route": self.name }))),
            }
        }

        async fn subscribe(
            &self,
            pillar: &str,
            _topic: Value,
        ) -> Result<RouteSubscription, PillarError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("subscribe:{pillar}"));
            if self.degraded {
                return Ok(RouteSubscription::Degraded {
                    reason: "unavailable".into(),
                });
            }
            let (tx, rx) = mpsc::channel(8);
            self.streams.lock().unwrap().push(tx);
            Ok(RouteSubscription::Stream(rx))
        }

        async fn release(&self) {
            self.releases.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct TestSink(mpsc::UnboundedSender<PillarMessage>);

    impl SubscriptionSink for TestSink {
        fn send(&self, message: PillarMessage) -> bool {
            self.0.send(message).is_ok()
        }
    }

    fn router_with(
        agent: FakeRoute,
        fallback: FakeRoute,
        connected: bool,
    ) -> (
        Arc<PillarRouter>,
        Arc<FakeRoute>,
        Arc<FakeRoute>,
        watch::Sender<bool>,
    ) {
        let (connected_tx, connected_rx) = watch::channel(connected);
        let agent = Arc::new(agent);
        let fallback = Arc::new(fallback);
        let router = PillarRouter::new(
            PillarCatalog::default(),
            agent.clone(),
            fallback.clone(),
            connected_rx,
        );
        (Arc::new(router), agent, fallback, connected_tx)
    }

    fn router(
        connected: bool,
    ) -> (
        Arc<PillarRouter>,
        Arc<FakeRoute>,
        Arc<FakeRoute>,
        watch::Sender<bool>,
    ) {
        router_with(
            FakeRoute::new("agent"),
            FakeRoute::new("fallback"),
            connected,
        )
    }

    fn read_settings() -> Value {
        json!({ "Read": "Settings" })
    }

    fn configure_settings() -> Value {
        json!({ "Configure": { "SetSettings": {} } })
    }

    fn snapshot_topic(interval_ms: u32) -> Value {
        json!({ "Snapshot": { "interval_ms": interval_ms } })
    }

    fn sink() -> (TestSink, mpsc::UnboundedReceiver<PillarMessage>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (TestSink(tx), rx)
    }

    async fn recv(rx: &mut mpsc::UnboundedReceiver<PillarMessage>) -> PillarMessage {
        timeout(WAIT, rx.recv())
            .await
            .expect("no message")
            .expect("sink closed")
    }

    async fn wait_until(condition: impl Fn() -> bool) {
        timeout(WAIT, async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("condition never held");
    }

    #[tokio::test]
    async fn requests_follow_the_connection_mode() {
        let (router, agent, fallback, connected) = router(false);
        assert_eq!(router.mode(), RouteMode::Fallback);
        assert_eq!(
            router.request("resources", read_settings()).await,
            Ok(PillarReply::Ok {
                source: RouteMode::Fallback,
                data: json!({ "route": "fallback" }),
            })
        );
        connected.send_replace(true);
        assert_eq!(
            router.request("resources", read_settings()).await,
            Ok(PillarReply::Ok {
                source: RouteMode::Agent,
                data: json!({ "route": "agent" }),
            })
        );
        assert_eq!(agent.calls(), ["request:resources"]);
        assert_eq!(fallback.calls(), ["request:resources"]);
    }

    #[tokio::test]
    async fn tier_guard_blocks_configure_and_act_without_the_agent() {
        let (router, agent, fallback, connected) = router(false);
        assert_eq!(
            router.request("resources", configure_settings()).await,
            Err(PillarError::TierNotAllowed {
                tier: PermissionTier::Configure,
                mode: RouteMode::Fallback,
            })
        );
        assert!(fallback.calls().is_empty());
        connected.send_replace(true);
        assert!(matches!(
            router.request("resources", configure_settings()).await,
            Ok(PillarReply::Ok {
                source: RouteMode::Agent,
                ..
            })
        ));
        assert_eq!(agent.calls(), ["request:resources"]);
        assert!(tier_allowed(PermissionTier::Read, RouteMode::Fallback));
        // Act is sent to the agent only, which re-authorises it.
        assert!(tier_allowed(PermissionTier::Act, RouteMode::Agent));
        assert!(!tier_allowed(PermissionTier::Act, RouteMode::Fallback));
    }

    #[tokio::test]
    async fn updates_install_goes_to_the_agent_only() {
        // Install is Configure-tier; there is no Act-tier install shape.
        let install = json!({ "Configure": { "Install": { "version": "1.2.3" } } });
        let (router, agent, fallback, connected) = router(false);
        assert_eq!(
            router.command_tier("updates", &install),
            Ok(PermissionTier::Configure)
        );
        assert!(router
            .command_tier(
                "updates",
                &json!({ "Act": { "Install": { "version": "1.2.3" } } })
            )
            .is_err());
        assert_eq!(
            router.request("updates", install.clone()).await,
            Err(PillarError::TierNotAllowed {
                tier: PermissionTier::Configure,
                mode: RouteMode::Fallback,
            })
        );
        assert!(fallback.calls().is_empty());
        connected.send_replace(true);
        assert!(matches!(
            router.request("updates", install).await,
            Ok(PillarReply::Ok {
                source: RouteMode::Agent,
                ..
            })
        ));
        assert_eq!(agent.calls(), ["request:updates"]);
        assert_eq!(
            router.command_tier("updates", &json!({ "Read": "Status" })),
            Ok(PermissionTier::Read)
        );
        assert_eq!(
            router.command_tier("updates", &json!({ "Configure": "CheckNow" })),
            Ok(PermissionTier::Configure)
        );
    }

    #[tokio::test]
    async fn invalid_calls_are_rejected_before_routing() {
        let (router, agent, fallback, _connected) = router(true);
        assert_eq!(
            router.request("nope", read_settings()).await,
            Err(PillarError::UnknownPillar {
                pillar: "nope".into()
            })
        );
        assert!(matches!(
            router
                .request("resources", json!({ "Read": "Bogus" }))
                .await,
            Err(PillarError::BadRequest { .. })
        ));
        assert!(matches!(
            router.subscribe("main", "resources", json!({ "Bogus": 1 }), sink().0),
            Err(PillarError::BadRequest { .. })
        ));
        assert!(agent.calls().is_empty() && fallback.calls().is_empty());
        assert_eq!(router.subscription_count(), 0);
    }

    #[tokio::test]
    async fn reads_dropped_by_the_agent_are_retried_on_the_fallback() {
        let agent = FakeRoute {
            request_error: Some(PillarError::NotConnected),
            ..FakeRoute::new("agent")
        };
        let (router, _agent, _fallback, _connected) =
            router_with(agent, FakeRoute::new("fallback"), true);
        assert_eq!(
            router.request("resources", read_settings()).await,
            Ok(PillarReply::Ok {
                source: RouteMode::Fallback,
                data: json!({ "route": "fallback" }),
            })
        );
    }

    #[tokio::test]
    async fn configure_dropped_by_the_agent_is_not_retried() {
        let agent = FakeRoute {
            request_error: Some(PillarError::NotConnected),
            ..FakeRoute::new("agent")
        };
        let (router, agent, fallback, _connected) =
            router_with(agent, FakeRoute::new("fallback"), true);
        assert_eq!(
            router.request("resources", configure_settings()).await,
            Err(PillarError::TierNotAllowed {
                tier: PermissionTier::Configure,
                mode: RouteMode::Fallback,
            })
        );
        assert_eq!(agent.calls(), ["request:resources"]);
        assert!(fallback.calls().is_empty());
    }

    #[tokio::test]
    async fn subscriptions_reroute_on_disconnect_and_close_with_their_window() {
        let (router, agent, fallback, connected) = router(true);
        let (sink, mut rx) = sink();
        let id = router
            .subscribe("main", "resources", snapshot_topic(1_000), sink)
            .unwrap();

        let agent_events = agent.stream(0).await;
        agent_events.send(json!(1)).await.unwrap();
        assert_eq!(
            recv(&mut rx).await,
            PillarMessage::Event {
                source: RouteMode::Agent,
                data: json!(1),
            }
        );

        connected.send_replace(false);
        let fallback_events = fallback.stream(0).await;
        timeout(WAIT, agent_events.closed()).await.unwrap();
        fallback_events.send(json!(2)).await.unwrap();
        assert_eq!(
            recv(&mut rx).await,
            PillarMessage::Event {
                source: RouteMode::Fallback,
                data: json!(2),
            }
        );

        assert_eq!(router.close_owner("other"), 0);
        assert_eq!(router.close_owner("main"), 1);
        timeout(WAIT, fallback_events.closed()).await.unwrap();
        assert_eq!(router.subscription_count(), 0);
        assert!(!router.unsubscribe(id));
    }

    #[tokio::test]
    async fn ended_agent_streams_wait_for_the_switch_then_report_degraded() {
        let fallback = FakeRoute {
            degraded: true,
            ..FakeRoute::new("fallback")
        };
        let (router, agent, fallback, connected) =
            router_with(FakeRoute::new("agent"), fallback, true);
        let (sink, mut rx) = sink();
        router
            .subscribe("main", "installs", json!("Events"), sink)
            .unwrap();

        // Connection closed: the agent stream ends before the status flips.
        agent.stream(0).await;
        agent.streams.lock().unwrap().clear();
        assert_eq!(
            recv(&mut rx).await,
            PillarMessage::Degraded {
                reason: "subscription stream ended".into()
            }
        );
        assert!(fallback.calls().is_empty());

        connected.send_replace(false);
        assert_eq!(
            recv(&mut rx).await,
            PillarMessage::Degraded {
                reason: "unavailable".into()
            }
        );

        connected.send_replace(true);
        agent.stream(0).await;
        assert_eq!(agent.calls(), ["subscribe:installs", "subscribe:installs"]);
        assert_eq!(fallback.calls(), ["subscribe:installs"]);
    }

    #[tokio::test]
    async fn streams_ending_while_connected_are_reported_and_resubscribed() {
        let (router, agent, _fallback, _connected) = router(true);
        let (sink, mut rx) = sink();
        router
            .subscribe("main", "resources", snapshot_topic(1_000), sink)
            .unwrap();

        agent.stream(0).await;
        agent.streams.lock().unwrap().clear();
        assert_eq!(
            recv(&mut rx).await,
            PillarMessage::Degraded {
                reason: "subscription stream ended".into()
            }
        );

        agent.stream(0).await.send(json!(7)).await.unwrap();
        assert_eq!(
            recv(&mut rx).await,
            PillarMessage::Event {
                source: RouteMode::Agent,
                data: json!(7),
            }
        );
        assert_eq!(agent.calls().len(), 2);
    }

    // A paused clock keeps the backoff from running out before the unsubscribe.
    #[tokio::test(start_paused = true)]
    async fn unsubscribing_during_resubscribe_backoff_stops_the_subscription() {
        let (router, agent, _fallback, _connected) = router(true);
        let (sink, mut rx) = sink();
        let id = router
            .subscribe("main", "resources", snapshot_topic(1_000), sink)
            .unwrap();

        agent.stream(0).await;
        agent.streams.lock().unwrap().clear();
        recv(&mut rx).await;
        assert!(router.unsubscribe(id));

        tokio::time::sleep(RESUBSCRIBE_MIN_BACKOFF * 2).await;
        assert_eq!(agent.calls().len(), 1);
        assert_eq!(router.subscription_count(), 0);
    }

    #[tokio::test]
    async fn unsubscribe_and_dead_sinks_remove_subscriptions() {
        let (router, _agent, fallback, _connected) = router(false);
        let id = router
            .subscribe("main", "resources", snapshot_topic(1_000), sink().0)
            .unwrap();
        let events = fallback.stream(0).await;
        assert!(router.unsubscribe(id));
        timeout(WAIT, events.closed()).await.unwrap();
        assert_eq!(router.subscription_count(), 0);

        let (dead, rx) = sink();
        drop(rx);
        router
            .subscribe("main", "resources", snapshot_topic(1_000), dead)
            .unwrap();
        fallback.stream(1).await.send(json!(1)).await.unwrap();
        wait_until(|| router.subscription_count() == 0).await;
    }

    #[tokio::test]
    async fn mode_watch_reports_changes_and_releases_the_fallback() {
        let (router, _agent, fallback, connected) = router(false);
        let (tx, mut rx) = mpsc::unbounded_channel();
        tokio::spawn(router.watch_mode(move |mode| {
            let _ = tx.send(mode);
        }));
        connected.send_replace(true);
        assert_eq!(
            timeout(WAIT, rx.recv()).await.unwrap(),
            Some(RouteMode::Agent)
        );
        connected.send_replace(false);
        assert_eq!(
            timeout(WAIT, rx.recv()).await.unwrap(),
            Some(RouteMode::Fallback)
        );
        assert_eq!(fallback.releases.load(Ordering::Relaxed), 1);
    }

    /// Headless proxy for "agent stopped, UI shows live resources": real
    /// in-process collectors, no agent.
    #[tokio::test(flavor = "multi_thread")]
    async fn fallback_streams_live_resources_without_an_agent() {
        let (_connected, connected_rx) = watch::channel(false);
        let router = PillarRouter::new(
            PillarCatalog::default(),
            Arc::new(FakeRoute::new("agent")),
            Arc::new(FallbackRoute::default()),
            connected_rx,
        );
        assert!(matches!(
            router
                .request("resources", json!({ "Read": "ListSeries" }))
                .await,
            Ok(PillarReply::Degraded { .. })
        ));
        assert!(matches!(
            router
                .request("installs", json!({ "Read": "Capabilities" }))
                .await,
            Ok(PillarReply::Degraded { .. }) | Err(PillarError::BadRequest { .. })
        ));

        let (sink, mut rx) = sink();
        router
            .subscribe("main", "resources", snapshot_topic(250), sink)
            .unwrap();
        let mut samples = BTreeSet::new();
        timeout(Duration::from_secs(30), async {
            while samples.len() < 2 {
                match rx.recv().await.expect("sink closed") {
                    PillarMessage::Event {
                        source: RouteMode::Fallback,
                        data,
                    } => {
                        let snapshot = &data["Snapshot"];
                        assert!(snapshot["cpu"]["total_pct"].is_number());
                        samples.insert(snapshot["ts_unix_ms"].as_i64().expect("timestamp"));
                    }
                    other => panic!("unexpected message {other:?}"),
                }
            }
        })
        .await
        .expect("fewer than two resource samples");
    }
}
