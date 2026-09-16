//! TCP port-open check executor (item 5-2 step 6).

use std::net::SocketAddr;
use std::time::Instant;

use tokio::net::TcpStream;
use uplink_core::checks::CheckContext;
use uplink_core::net_guard::NetGuard;

use super::resolve_guarded;
use crate::reachability::common::ProbeError;

/// Connects to `host:port` within the timeout, exposing `[CONNECTED]`,
/// `[RESPONSE_TIME]` and `[IP]`.
///
/// A refused or timed-out connection is an *observation*, not an error: it
/// yields `[CONNECTED] == false` so a condition decides whether that is a
/// failure. Only a destination the guard refuses, or one that will not
/// resolve, is an error.
pub struct TcpPortCheck<'a> {
    host: &'a str,
    port: u16,
}

impl<'a> TcpPortCheck<'a> {
    pub fn new(host: &'a str, port: u16) -> Self {
        Self { host, port }
    }

    pub async fn run(&self, guard: &NetGuard) -> Result<CheckContext, ProbeError> {
        let timeout = guard.policy().timeout();
        // Only guard-approved addresses are connected to, and only these.
        let destination = resolve_guarded(self.host, self.port, guard).await?;
        let mut context = CheckContext::new();
        // Known even when the connection fails; response_time stays `None`
        // rather than a misleading zero.
        context.ip = destination.addresses().first().copied();
        context.connected = Some(false);
        for address in destination.addresses() {
            let socket = SocketAddr::new(*address, self.port);
            let started = Instant::now();
            if let Ok(Ok(stream)) = tokio::time::timeout(timeout, TcpStream::connect(socket)).await
            {
                drop(stream);
                context.ip = Some(*address);
                context.connected = Some(true);
                context.response_time = Some(started.elapsed());
                break;
            }
        }
        Ok(context)
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;
    use uplink_core::net_guard::GuardPolicy;

    use super::*;

    /// Checks against a LAN/loopback fixture need the explicit opt-in.
    fn lan_guard() -> NetGuard {
        NetGuard::new(GuardPolicy::service_check().with_private_networks())
    }

    #[tokio::test]
    async fn an_open_port_connects_and_times_the_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fixture");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move { while listener.accept().await.is_ok() {} });

        let context = TcpPortCheck::new("127.0.0.1", port)
            .run(&lan_guard())
            .await
            .expect("check runs");
        assert_eq!(context.connected, Some(true));
        assert!(context.response_time.is_some());
        assert_eq!(
            context.ip.map(|ip| ip.to_string()),
            Some("127.0.0.1".to_string())
        );
    }

    #[tokio::test]
    async fn a_closed_port_is_a_false_observation_not_an_error() {
        // Bind then drop, so the port is almost certainly unused.
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fixture");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);

        let context = TcpPortCheck::new("127.0.0.1", port)
            .run(&lan_guard())
            .await
            .expect("a refused connection is still a completed check");
        assert_eq!(context.connected, Some(false));
        assert_eq!(
            context.response_time, None,
            "an unmeasured response time stays unknown, never 0"
        );
    }

    #[tokio::test]
    async fn the_guard_refuses_loopback_without_the_opt_in() {
        let err = TcpPortCheck::new("127.0.0.1", 9)
            .run(&NetGuard::new(GuardPolicy::service_check()))
            .await
            .expect_err("loopback is refused by default");
        assert!(matches!(err, ProbeError::Resolve(_)), "got {err:?}");
    }
}
