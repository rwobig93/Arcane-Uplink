//! [`GeoIpCapabilityBackend`]: stamps the GeoIP database state onto the
//! network pillar's capabilities.
//!
//! A decorator like `IncidentReportBackend`: the collectors know nothing of
//! the geoip directory, so the agent fills `NetworkCapabilities::geoip` on
//! every capabilities payload (command responses, live views and pushed
//! events) and passes everything else through.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_collectors::service::{BackendContext, PillarBackend, SharedBackend};
use uplink_proto::error::RemoteError;
use uplink_proto::network::{
    Command, Event, GeoIpStatus, NetworkCapabilities, ReadCommand, Response, Topic,
};
use uplink_proto::pillar::PillarCommand;

type NetworkBackend = SharedBackend<Command, Topic>;

pub struct GeoIpCapabilityBackend {
    inner: NetworkBackend,
    geoip: GeoIpStatus,
}

impl GeoIpCapabilityBackend {
    /// Wraps `inner`, returning a backend usable anywhere the original was.
    pub fn wrap(inner: NetworkBackend, geoip: GeoIpStatus) -> NetworkBackend {
        Arc::new(Self { inner, geoip })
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

    fn stamp_event(event: &mut Event, geoip: &GeoIpStatus) {
        match event {
            Event::CapabilitiesChanged(caps) => Self::stamp(caps, geoip),
            Event::Live(live) => Self::stamp(&mut live.capabilities, geoip),
            Event::Activity(_) => {}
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
            Self::stamp_response(&mut response, &self.geoip);
        }
        Ok(response)
    }

    async fn subscribe(
        &self,
        topic: Topic,
        ctx: &BackendContext,
    ) -> Result<mpsc::Receiver<Event>, RemoteError> {
        let mut upstream = self.inner.subscribe(topic, ctx).await?;
        let (tx, rx) = mpsc::channel(32);
        let geoip = self.geoip.clone();
        tokio::spawn(async move {
            while let Some(mut event) = upstream.recv().await {
                Self::stamp_event(&mut event, &geoip);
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

    struct Fixed;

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
            let (tx, rx) = mpsc::channel(1);
            tx.send(Event::CapabilitiesChanged(
                NetworkCapabilities::unavailable("test"),
            ))
            .await
            .map_err(|_| RemoteError::new(ErrorCode::Internal, "closed"))?;
            Ok(rx)
        }
    }

    #[tokio::test]
    async fn capabilities_responses_and_events_carry_the_geoip_state() {
        let backend = GeoIpCapabilityBackend::wrap(Arc::new(Fixed), GeoIpStatus::Unreadable);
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
        let Some(Event::CapabilitiesChanged(caps)) = events.recv().await else {
            panic!("expected a capabilities event");
        };
        assert_eq!(caps.geoip, GeoIpStatus::Unreadable);
    }
}
