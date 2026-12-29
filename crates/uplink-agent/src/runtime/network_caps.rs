//! [`GeoIpCapabilityBackend`]: stamps the GeoIP database state onto the
//! network pillar's capabilities.
//!
//! A decorator like `IncidentReportBackend`: the collectors know nothing of
//! the geoip directory, so the agent fills `NetworkCapabilities::geoip` on
//! every capabilities payload (command responses, live views and pushed
//! events) and passes everything else through. The state is live: an
//! `Activity` subscription is also sent a `CapabilitiesChanged` whenever it
//! changes, while `Live` views carry it on their next push.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::{mpsc, watch};
use uplink_collectors::service::{BackendContext, PillarBackend, SharedBackend};
use uplink_proto::error::RemoteError;
use uplink_proto::network::{
    Command, Event, GeoIpStatus, LiveView, NetworkCapabilities, ReadCommand, Response, Topic,
};
use uplink_proto::pillar::PillarCommand;

type NetworkBackend = SharedBackend<Command, Topic>;

/// The last stamped view and the view it was made from, so that all
/// subscribers share one copy per push.
#[derive(Default)]
struct StampedLive(Mutex<Option<(Weak<LiveView>, Arc<LiveView>)>>);

impl StampedLive {
    fn stamp(&self, live: &mut Arc<LiveView>, geoip: &GeoIpStatus) {
        if live.capabilities.geoip == *geoip {
            return;
        }
        let source = Arc::downgrade(live);
        let mut last = self.0.lock();
        if let Some((from, stamped)) = &*last {
            if from.ptr_eq(&source) && stamped.capabilities.geoip == *geoip {
                *live = Arc::clone(stamped);
                return;
            }
        }
        let mut view = LiveView::clone(live);
        GeoIpCapabilityBackend::stamp(&mut view.capabilities, geoip);
        *live = Arc::new(view);
        *last = Some((source, Arc::clone(live)));
    }
}

pub struct GeoIpCapabilityBackend {
    inner: NetworkBackend,
    geoip: watch::Receiver<GeoIpStatus>,
    live: Arc<StampedLive>,
}

impl GeoIpCapabilityBackend {
    /// Wraps `inner`, returning a backend usable anywhere the original was.
    pub fn wrap(inner: NetworkBackend, geoip: watch::Receiver<GeoIpStatus>) -> NetworkBackend {
        Arc::new(Self {
            inner,
            geoip,
            live: Arc::default(),
        })
    }

    fn stamp(caps: &mut NetworkCapabilities, geoip: &GeoIpStatus) {
        caps.geoip = geoip.clone();
    }

    fn stamp_response(response: &mut Response, geoip: &GeoIpStatus) {
        match response {
            Response::Capabilities(caps) => Self::stamp(caps, geoip),
            Response::Live(live) => Self::stamp(&mut live.capabilities, geoip),
            _ => {}
        }
    }

    fn stamp_event(event: &mut Event, geoip: &GeoIpStatus, shared: &StampedLive) {
        match event {
            Event::CapabilitiesChanged(caps) => Self::stamp(caps, geoip),
            Event::Live(live) => shared.stamp(live, geoip),
            Event::Activity(_) => {}
        }
    }

    /// The inner backend's current capabilities with `geoip` stamped on, as
    /// a change event. `None` when the inner backend cannot answer.
    async fn capabilities_event(
        inner: &NetworkBackend,
        ctx: &BackendContext,
        geoip: GeoIpStatus,
    ) -> Option<Event> {
        let command = Command::Read(ReadCommand::Capabilities);
        match inner.handle(command, ctx).await {
            Ok(Response::Capabilities(mut caps)) => {
                Self::stamp(&mut caps, &geoip);
                Some(Event::CapabilitiesChanged(caps))
            }
            _ => None,
        }
    }
}

#[async_trait]
impl PillarBackend for GeoIpCapabilityBackend {
    type Command = Command;
    type Topic = Topic;

    async fn handle(
        &self,
        command: Command,
        ctx: &BackendContext,
    ) -> Result<<Command as PillarCommand>::Response, RemoteError> {
        let carries_capabilities = matches!(
            command,
            Command::Read(ReadCommand::Capabilities | ReadCommand::Live)
        );
        let mut response = self.inner.handle(command, ctx).await?;
        if carries_capabilities {
            let geoip = self.geoip.borrow().clone();
            Self::stamp_response(&mut response, &geoip);
        }
        Ok(response)
    }

    async fn subscribe(
        &self,
        topic: Topic,
        ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let mut watching = matches!(topic, Topic::Activity);
        let mut upstream = self.inner.subscribe(topic, ctx).await?;
        let (tx, rx) = mpsc::channel(32);
        let mut geoip = self.geoip.clone();
        geoip.mark_unchanged();
        let inner = Arc::clone(&self.inner);
        let live = Arc::clone(&self.live);
        let ctx = ctx.clone();
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    () = tx.closed() => break,
                    event = upstream.recv() => {
                        let Some(mut event) = event else { break };
                        let current = geoip.borrow().clone();
                        Self::stamp_event(&mut event, &current, &live);
                        event
                    }
                    changed = geoip.changed(), if watching => {
                        if changed.is_err() {
                            watching = false;
                            continue;
                        }
                        let current = geoip.borrow_and_update().clone();
                        match Self::capabilities_event(&inner, &ctx, current).await {
                            Some(event) => event,
                            None => continue,
                        }
                    }
                };
                if tx.send(event).await.is_err() {
                    break;
                }
            }
        });
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::error::ErrorCode;

    /// Answers capabilities and sends one `CapabilitiesChanged` per
    /// subscription, keeping the subscription open.
    #[derive(Default)]
    struct Fixed {
        open: Mutex<Vec<mpsc::Sender<Event>>>,
    }

    #[async_trait]
    impl PillarBackend for Fixed {
        type Command = Command;
        type Topic = Topic;

        async fn handle(
            &self,
            _command: Command,
            _ctx: &BackendContext,
        ) -> Result<Response, RemoteError> {
            Ok(Response::Capabilities(NetworkCapabilities::unavailable(
                "test",
            )))
        }

        async fn subscribe(
            &self,
            _topic: Topic,
            _ctx: &BackendContext,
        ) -> Result<mpsc::Receiver<Event>, RemoteError> {
            let (tx, rx) = mpsc::channel(4);
            tx.send(Event::CapabilitiesChanged(
                NetworkCapabilities::unavailable("test"),
            ))
            .await
            .map_err(|_| RemoteError::new(ErrorCode::Internal, "closed"))?;
            self.open.lock().push(tx);
            Ok(rx)
        }
    }

    async fn next_geoip(events: &mut mpsc::Receiver<Event>) -> GeoIpStatus {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv())
            .await
            .expect("an event arrives");
        let Some(Event::CapabilitiesChanged(caps)) = event else {
            panic!("expected a capabilities event");
        };
        caps.geoip
    }

    #[test]
    fn subscribers_share_one_stamped_view() {
        let source = Arc::new(LiveView {
            ts_unix_ms: 1,
            window_ms: 1_000,
            apps: Vec::new(),
            flows: Vec::new(),
            capabilities: NetworkCapabilities::unavailable("test"),
        });
        let shared = StampedLive::default();
        let stamp = |view: &Arc<LiveView>, geoip: GeoIpStatus| {
            let mut view = Arc::clone(view);
            shared.stamp(&mut view, &geoip);
            assert_eq!(view.capabilities.geoip, geoip);
            view
        };
        let first = stamp(&source, GeoIpStatus::Unreadable);
        assert!(Arc::ptr_eq(
            &first,
            &stamp(&source, GeoIpStatus::Unreadable)
        ));

        let next = Arc::new(LiveView {
            ts_unix_ms: 2,
            ..LiveView::clone(&source)
        });
        assert_eq!(stamp(&next, GeoIpStatus::Unreadable).ts_unix_ms, 2);
        // A state the view already has needs no copy.
        let own = source.capabilities.geoip.clone();
        assert!(Arc::ptr_eq(&source, &stamp(&source, own)));
    }

    #[tokio::test]
    async fn capabilities_responses_and_events_carry_the_geoip_state() {
        let (_status, geoip) = watch::channel(GeoIpStatus::Unreadable);
        let backend = GeoIpCapabilityBackend::wrap(Arc::new(Fixed::default()), geoip);
        let ctx = BackendContext::in_process();

        let response = backend
            .handle(Command::Read(ReadCommand::Capabilities), &ctx)
            .await
            .unwrap();
        let Response::Capabilities(caps) = response else {
            panic!("expected capabilities");
        };
        assert_eq!(caps.geoip, GeoIpStatus::Unreadable);

        let mut events = backend.subscribe(Topic::Activity, &ctx).await.unwrap();
        assert_eq!(next_geoip(&mut events).await, GeoIpStatus::Unreadable);
    }

    #[tokio::test]
    async fn unsubscribing_from_a_quiet_topic_leaves_no_tasks() {
        let (_status, geoip) = watch::channel(GeoIpStatus::Missing);
        let backend = GeoIpCapabilityBackend::wrap(Arc::new(Fixed::default()), geoip);
        let ctx = BackendContext::in_process();
        for _ in 0..1000 {
            drop(backend.subscribe(Topic::Activity, &ctx).await.unwrap());
        }

        let metrics = tokio::runtime::Handle::current().metrics();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while metrics.num_alive_tasks() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("every forwarder ends");
    }

    #[tokio::test]
    async fn a_state_change_is_announced_to_activity_subscribers() {
        let (status, geoip) = watch::channel(GeoIpStatus::Missing);
        let backend = GeoIpCapabilityBackend::wrap(Arc::new(Fixed::default()), geoip);
        let ctx = BackendContext::in_process();
        let mut events = backend.subscribe(Topic::Activity, &ctx).await.unwrap();
        assert_eq!(next_geoip(&mut events).await, GeoIpStatus::Missing);

        status.send_replace(GeoIpStatus::Updating);

        assert_eq!(next_geoip(&mut events).await, GeoIpStatus::Updating);
        let response = backend
            .handle(Command::Read(ReadCommand::Capabilities), &ctx)
            .await
            .unwrap();
        let Response::Capabilities(caps) = response else {
            panic!("expected capabilities");
        };
        assert_eq!(caps.geoip, GeoIpStatus::Updating);
    }
}
