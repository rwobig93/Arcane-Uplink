//! Turns a [`Route`] into a `reqwest` client, behind the `http-client`
//! feature. Every HTTP client of the agent is configured here, so none can
//! read the proxy environment variables itself or resolve a name again.

use std::error::Error;
use std::net::IpAddr;

use reqwest::header::HeaderValue;
use reqwest::redirect::Policy;
use reqwest::{ClientBuilder, Proxy, Response, StatusCode};

use super::proxy::{ProxyError, Route, Via};

/// How `hyper-util` starts the message of a failed `CONNECT`. The type behind
/// it is not reachable through `reqwest`.
const TUNNEL_ERROR: &str = "tunnel error: ";

impl Route {
    /// Prepares `builder` for this route only. Redirects are never followed,
    /// because each hop needs a decision of its own. `Proxy::custom` cannot
    /// make it: it runs synchronously, and `reqwest` connects directly when it
    /// returns an error.
    pub fn configure(&self, builder: ClientBuilder) -> Result<ClientBuilder, ProxyError> {
        let builder = builder.no_proxy().redirect(Policy::none());
        let (server, addresses) = match self.via() {
            Via::Direct(destination) => {
                return Ok(builder.resolve(destination.host(), destination.pinned()));
            }
            Via::Proxy { server, addresses } => (server, addresses),
        };
        let mut proxy = Proxy::all(server.url().clone()).map_err(|_| ProxyError::Unusable)?;
        if let Some(login) = server.login() {
            let mut value =
                HeaderValue::from_str(&login.basic_header()).map_err(|_| ProxyError::Unusable)?;
            value.set_sensitive(true);
            proxy = proxy.custom_http_auth(value);
        }
        Ok(builder
            .resolve_to_addrs(server.host(), addresses)
            .proxy(proxy))
    }

    /// What the proxy did wrong, when `err` is its fault and not the
    /// destination's.
    pub fn proxy_failure(&self, err: &reqwest::Error) -> Option<ProxyError> {
        if !self.is_proxied() {
            return None;
        }
        let mut cause = err.source();
        while let Some(current) = cause {
            if let Some(reason) = current.to_string().strip_prefix(TUNNEL_ERROR) {
                return Some(match reason {
                    "proxy authorization required" => ProxyError::SignIn,
                    "failed to create underlying connection" => ProxyError::Unreachable,
                    _ => ProxyError::Refused,
                });
            }
            cause = current.source();
        }
        // Plain HTTP opens no tunnel: the only connection is the one to the
        // proxy.
        (self.url().scheme() == "http" && err.is_connect() && !err.is_timeout())
            .then_some(ProxyError::Unreachable)
    }

    /// Whether `response` is the proxy asking for a sign-in. Only a plain HTTP
    /// answer can be the proxy's; inside a tunnel it is the destination's.
    pub fn proxy_refusal(&self, response: &Response) -> Option<ProxyError> {
        let refused = self.is_proxied()
            && self.url().scheme() == "http"
            && response.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED;
        refused.then_some(ProxyError::SignIn)
    }

    /// The destination's address, unknown behind a proxy: `reqwest` reports
    /// the proxy's there.
    pub fn destination_address(&self, response: &Response) -> Option<IpAddr> {
        match self.is_proxied() {
            true => None,
            false => response.remote_addr().map(|remote| remote.ip()),
        }
    }
}
