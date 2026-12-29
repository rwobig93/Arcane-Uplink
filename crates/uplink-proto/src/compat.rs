//! What the agent sends a peer that negotiated the previous protocol version.
//!
//! The wire only grows additively: new struct fields carry `#[serde(default)]`
//! and are ignored by an older decoder, new commands are refused by an older
//! agent with an error the app already handles. What an older peer cannot
//! survive is a new enum variant inside a reply it did not ask for, because the
//! whole reply then fails to decode. Those values are filtered here, selected
//! by the negotiated version. Each one names the version that introduced it;
//! once the version before it leaves
//! [`SUPPORTED_PROTOCOL_VERSIONS`](crate::handshake::SUPPORTED_PROTOCOL_VERSIONS),
//! its filter goes too.
//!
//! In a request, a field added since the peer's release is defaulted when
//! absent. That is right for a question, but a command that replaces stored
//! settings would reset what the peer does not know. The agent completes those
//! from the stored value first, see [`PeerCompat::missing_settings`].

mod tree;
mod unsent;

pub(crate) use self::unsent::defaulted_fields;
pub use self::unsent::MissingSettings;

use crate::codec::FrameCodec;
use crate::envelope::Response;
use crate::handshake::PROTOCOL_VERSION;
use crate::resources::{self, ResourceMetric};

/// Adapts replies for one connection's negotiated protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCompat {
    version: u16,
}

impl PeerCompat {
    pub fn new(version: u16) -> Self {
        Self { version }
    }

    pub fn version(self) -> u16 {
        self.version
    }

    /// Whether the peer speaks [`PROTOCOL_VERSION`], so nothing is adapted.
    pub fn is_current(self) -> bool {
        self.version >= PROTOCOL_VERSION
    }

    /// The reply to a request for `pillar`, without values the peer cannot
    /// decode.
    pub fn adapt_reply(self, pillar: &str, reply: Response) -> Response {
        if self.is_current() {
            return reply;
        }
        match reply {
            Response::Ok { body } if pillar == resources::PILLAR => Response::Ok {
                body: self.resources_reply(body),
            },
            other => other,
        }
    }

    /// Whether a peer on this version can decode `metric`.
    pub fn knows_metric(self, metric: ResourceMetric) -> bool {
        self.version >= metric_since(metric)
    }

    /// A series list drops the metrics the peer does not know; other replies
    /// only carry metrics the peer asked for.
    fn resources_reply(self, body: Vec<u8>) -> Vec<u8> {
        let Ok(resources::Response::Series(series)) = FrameCodec::decode(&body) else {
            return body;
        };
        if series
            .iter()
            .all(|descriptor| self.knows_metric(descriptor.key.metric))
        {
            return body;
        }
        let known = series
            .into_iter()
            .filter(|descriptor| self.knows_metric(descriptor.key.metric))
            .collect();
        FrameCodec::encode(&resources::Response::Series(known)).unwrap_or(body)
    }
}

/// The protocol version that introduced `metric`. Exhaustive on purpose: a new
/// variant has to state which version a peer needs to decode it.
fn metric_since(metric: ResourceMetric) -> u16 {
    match metric {
        ResourceMetric::CpuTotalPct
        | ResourceMetric::CpuCorePct
        | ResourceMetric::CpuFrequencyMhz
        | ResourceMetric::MemoryUsedBytes
        | ResourceMetric::SwapUsedBytes
        | ResourceMetric::DiskUsedBytes
        | ResourceMetric::DiskReadBps
        | ResourceMetric::DiskWriteBps
        | ResourceMetric::NetRxBps
        | ResourceMetric::NetTxBps
        | ResourceMetric::GpuUtilPct
        | ResourceMetric::GpuMemoryUsedBytes
        | ResourceMetric::LoadAverage1m
        | ResourceMetric::PressureCpuSomeAvg10
        | ResourceMetric::PressureMemorySomeAvg10
        | ResourceMetric::PressureIoSomeAvg10
        | ResourceMetric::TemperatureCelsius
        | ResourceMetric::DiskBusyPct
        | ResourceMetric::NetworkUtilPct => 2,
        ResourceMetric::PressureMemoryFullAvg10 | ResourceMetric::PressureIoFullAvg10 => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handshake::PREVIOUS_PROTOCOL_VERSION;
    use crate::resources::{SeriesDescriptor, SeriesKey};

    fn series(metrics: &[ResourceMetric]) -> resources::Response {
        resources::Response::Series(
            metrics
                .iter()
                .map(|metric| SeriesDescriptor {
                    key: SeriesKey::new(*metric, None),
                    unit: "%".into(),
                })
                .collect(),
        )
    }

    fn ok(reply: &resources::Response) -> Response {
        Response::Ok {
            body: FrameCodec::encode(reply).unwrap(),
        }
    }

    fn decoded(reply: Response) -> resources::Response {
        match reply {
            Response::Ok { body } => FrameCodec::decode(&body).unwrap(),
            other => panic!("expected an Ok reply, got {other:?}"),
        }
    }

    #[test]
    fn a_previous_version_peer_gets_only_metrics_it_knows() {
        let full = series(&[
            ResourceMetric::CpuTotalPct,
            ResourceMetric::PressureMemoryFullAvg10,
            ResourceMetric::NetworkUtilPct,
            ResourceMetric::PressureIoFullAvg10,
        ]);
        let previous = PeerCompat::new(PREVIOUS_PROTOCOL_VERSION);

        let adapted = decoded(previous.adapt_reply(resources::PILLAR, ok(&full)));

        assert_eq!(
            adapted,
            series(&[ResourceMetric::CpuTotalPct, ResourceMetric::NetworkUtilPct])
        );
    }

    #[test]
    fn a_current_peer_and_other_replies_pass_unchanged() {
        let full = series(&[ResourceMetric::PressureIoFullAvg10]);
        let current = PeerCompat::new(PROTOCOL_VERSION);
        assert!(current.is_current());
        assert_eq!(current.adapt_reply(resources::PILLAR, ok(&full)), ok(&full));

        let previous = PeerCompat::new(PREVIOUS_PROTOCOL_VERSION);
        assert_eq!(previous.adapt_reply("events", ok(&full)), ok(&full));
        let known = series(&[ResourceMetric::DiskBusyPct]);
        assert_eq!(
            previous.adapt_reply(resources::PILLAR, ok(&known)),
            ok(&known)
        );
        let ack = ok(&resources::Response::Ack);
        assert_eq!(previous.adapt_reply(resources::PILLAR, ack.clone()), ack);
        let error = Response::Error(crate::error::RemoteError::new(
            crate::error::ErrorCode::BadRequest,
            "x",
        ));
        assert_eq!(
            previous.adapt_reply(resources::PILLAR, error.clone()),
            error
        );
    }
}
