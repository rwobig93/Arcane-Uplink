//! [`ProxyRouter`]: decides for each request whether it goes straight to its
//! destination or through a proxy.
//!
//! A proxy takes the last word away from the guard: it resolves the name
//! itself, so the connection cannot be pinned to a checked address. The
//! decision therefore hands over as little as possible:
//!
//! - gate one (scheme, credentials, literal address) applies unchanged;
//! - a name that resolves here to a refused address is refused, and one that
//!   resolves to an allowed address of the local network goes direct;
//! - names that only exist locally, bypassed destinations and destinations of
//!   a caller that opted into private networks go direct and are pinned;
//! - only a public name, or one this computer cannot resolve, is passed on.
//!   Which address that name leads to is then up to the proxy.
//!
//! The proxy's own address is resolved, checked and pinned as well. No message
//! and no `Debug` output here carries a user name or password.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use ::url::{Host, Url};
use base64::Engine;
use parking_lot::RwLock;
use thiserror::Error;

use super::{classify, AddressClass, CheckedDestination, GuardError, NetGuard, SafeUrl};

/// How long a name may take to resolve before it counts as unknown here.
/// Networks that leave names to the proxy often drop DNS requests unanswered.
const LOOKUP_LIMIT: Duration = Duration::from_secs(3);

/// Names below these never exist outside the local network.
const LOCAL_SUFFIXES: [&str; 4] = [".local", ".internal", ".localhost", ".home.arpa"];

/// Why a proxy setting was refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProxyConfigError {
    #[error("the proxy address could not be read; enter it like http://proxy.example.com:3128")]
    Malformed,
    #[error("only http:// and https:// proxies are supported")]
    Scheme,
    #[error("enter the proxy user name and password in their own fields, not in the address")]
    Credentials,
    #[error("the proxy address must end after the host and port")]
    ExtraParts,
    #[error("the proxy is a {class} address, which cannot be used")]
    Blocked { class: AddressClass },
    #[error("the proxy user name must not be empty or contain ':', and neither it nor the password may contain control characters")]
    Login,
    #[error("'{entry}' is not a host name, domain, IP address or address range")]
    Bypass { entry: String },
}

/// Why a request could not be sent through the proxy.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProxyError {
    #[error("the proxy in the environment variables cannot be used; it needs an http:// or https:// address")]
    Unusable,
    #[error("the saved proxy setting could not be read; save it again")]
    Unreadable,
    #[error("the proxy is a {class} address, which the agent refuses to use")]
    Blocked { class: AddressClass },
    #[error("the name of the proxy could not be resolved")]
    NotFound,
    #[error("the proxy could not be reached")]
    Unreachable,
    #[error("the proxy refused the user name or password, or needs them (HTTP 407)")]
    SignIn,
    #[error("the proxy did not open a connection to the destination")]
    Refused,
}

/// Why no route to a destination was found.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RouteError {
    #[error(transparent)]
    Destination(#[from] GuardError),
    #[error(transparent)]
    Proxy(#[from] ProxyError),
}

/// User name and password for Basic sign-in at the proxy.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyLogin {
    username: String,
    password: String,
}

impl ProxyLogin {
    pub fn new(
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<Self, ProxyConfigError> {
        let (username, password) = (username.into(), password.into());
        let unusable = username.is_empty()
            || username.contains(':')
            || username
                .chars()
                .chain(password.chars())
                .any(char::is_control);
        if unusable {
            return Err(ProxyConfigError::Login);
        }
        Ok(Self { username, password })
    }

    /// The `Proxy-Authorization` value. Never log this.
    pub fn basic_header(&self) -> String {
        let pair = format!("{}:{}", self.username, self.password);
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(pair)
        )
    }
}

impl fmt::Debug for ProxyLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProxyLogin(..)")
    }
}

/// An `http://` or `https://` proxy. `Display` is its address without the
/// sign-in data.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyServer {
    url: Url,
    login: Option<ProxyLogin>,
}

impl ProxyServer {
    /// Reads an address entered by a user; `http://` may be left out.
    pub fn parse(address: &str) -> Result<Self, ProxyConfigError> {
        let url = Self::parse_url(address)?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(ProxyConfigError::Credentials);
        }
        if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
            return Err(ProxyConfigError::ExtraParts);
        }
        Ok(Self { url, login: None })
    }

    /// Reads the value of a proxy environment variable, which may carry
    /// percent-encoded sign-in data and a path.
    fn from_environment(value: &str) -> Result<Self, ProxyConfigError> {
        let mut url = Self::parse_url(value)?;
        let login = match url.username() {
            "" => None,
            username => Some(ProxyLogin::new(
                percent_decode(username),
                percent_decode(url.password().unwrap_or_default()),
            )?),
        };
        let cleared = url.set_username("").and_then(|()| url.set_password(None));
        cleared.map_err(|()| ProxyConfigError::Malformed)?;
        url.set_path("/");
        url.set_query(None);
        url.set_fragment(None);
        Ok(Self { url, login })
    }

    fn parse_url(address: &str) -> Result<Url, ProxyConfigError> {
        let address = address.trim();
        let url = match address.contains("://") {
            true => Url::parse(address),
            false => Url::parse(&format!("http://{address}")),
        }
        .map_err(|_| ProxyConfigError::Malformed)?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(ProxyConfigError::Scheme);
        }
        if url.port() == Some(0) {
            return Err(ProxyConfigError::Malformed);
        }
        let literal = match url.host() {
            None => return Err(ProxyConfigError::Malformed),
            Some(Host::Domain(_)) => None,
            Some(Host::Ipv4(address)) => Some(IpAddr::V4(address)),
            Some(Host::Ipv6(address)) => Some(IpAddr::V6(address)),
        };
        if let Some(class) = literal.and_then(Self::refused_class) {
            return Err(ProxyConfigError::Blocked { class });
        }
        Ok(url)
    }

    pub fn with_login(mut self, login: ProxyLogin) -> Self {
        self.login = Some(login);
        self
    }

    pub fn login(&self) -> Option<&ProxyLogin> {
        self.login.as_ref()
    }

    /// Whether the connection to the proxy itself is encrypted; without it
    /// the sign-in data can be read on the network.
    pub fn is_encrypted(&self) -> bool {
        self.url.scheme() == "https"
    }

    /// The address without sign-in data.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Host with any IPv6 brackets removed.
    pub fn host(&self) -> &str {
        self.url
            .host_str()
            .unwrap_or_default()
            .trim_matches(['[', ']'])
    }

    pub fn port(&self) -> u16 {
        self.url.port_or_known_default().unwrap_or(80)
    }

    /// The class of `address` when no proxy may be there. A proxy on this
    /// computer or the local network is ordinary; link-local addresses include
    /// the cloud metadata service.
    fn refused_class(address: IpAddr) -> Option<AddressClass> {
        let class = classify(address);
        (class.is_never_allowed() || class == AddressClass::LinkLocal).then_some(class)
    }

    /// Resolves the proxy and checks every answer, so the connection can be
    /// pinned to them.
    async fn locate(&self, guard: &NetGuard) -> Result<Vec<SocketAddr>, ProxyError> {
        let addresses = guard
            .lookup_within(self.host(), self.port(), guard.policy().timeout())
            .await
            .unwrap_or_default();
        if addresses.is_empty() {
            return Err(ProxyError::NotFound);
        }
        if let Some(class) = addresses.iter().copied().find_map(Self::refused_class) {
            return Err(ProxyError::Blocked { class });
        }
        Ok(addresses
            .into_iter()
            .map(|address| SocketAddr::new(address, self.port()))
            .collect())
    }
}

impl fmt::Display for ProxyServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.url.as_str().trim_end_matches('/'))
    }
}

impl fmt::Debug for ProxyServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyServer")
            .field("address", &self.to_string())
            .field("signs_in", &self.login.is_some())
            .finish()
    }
}

/// Destinations that never use the proxy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BypassList {
    everything: bool,
    /// Each covers the name itself and everything below it.
    names: Vec<String>,
    networks: Vec<Network>,
}

impl BypassList {
    /// Reads entries entered by a user: a host or domain (`example.com`,
    /// `.example.com` and `*.example.com` all cover the name and its
    /// subdomains), an IP address, an address range such as `10.0.0.0/8`, or
    /// `*` for everything.
    pub fn parse<S: AsRef<str>>(
        entries: impl IntoIterator<Item = S>,
    ) -> Result<Self, ProxyConfigError> {
        let mut list = Self::default();
        for entry in entries {
            let entry = entry.as_ref().trim();
            list.add(entry).ok_or_else(|| ProxyConfigError::Bypass {
                entry: entry.to_string(),
            })?;
        }
        Ok(list)
    }

    /// Reads `NO_PROXY`. Entries that make no sense are skipped, as other
    /// programs reading the variable do.
    fn from_environment(value: &str) -> Self {
        let mut list = Self::default();
        let entries = value.split(|c: char| c == ',' || c.is_whitespace());
        for entry in entries.filter(|entry| !entry.is_empty()) {
            let _ = list.add(entry);
        }
        list
    }

    fn add(&mut self, entry: &str) -> Option<()> {
        if entry == "*" {
            self.everything = true;
            return Some(());
        }
        if let Some(network) = Network::parse(entry) {
            self.networks.push(network);
            return Some(());
        }
        let name = entry
            .strip_prefix("*.")
            .or_else(|| entry.strip_prefix('.'))
            .unwrap_or(entry);
        match Host::parse(name).ok()? {
            Host::Domain(name) if !name.contains('*') => {
                let name = name.trim_end_matches('.');
                (!name.is_empty()).then(|| self.names.push(name.to_string()))
            }
            _ => None,
        }
    }

    fn covers_name(&self, host: &str) -> bool {
        self.everything
            || self.names.iter().any(|name| {
                host.strip_suffix(name.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
            })
    }

    /// Whether every one of `addresses` is in a listed range.
    fn covers_addresses(&self, addresses: &[IpAddr]) -> bool {
        self.everything
            || addresses
                .iter()
                .all(|address| self.networks.iter().any(|net| net.contains(*address)))
    }
}

/// An address range, or a single address when the prefix is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Network {
    address: IpAddr,
    prefix: u32,
}

impl Network {
    fn parse(text: &str) -> Option<Self> {
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix.parse::<u32>().ok()?)),
            None => (text, None),
        };
        let address: IpAddr = address.trim_matches(['[', ']']).parse().ok()?;
        let width = if address.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(width);
        (prefix <= width).then_some(Self { address, prefix })
    }

    fn contains(&self, address: IpAddr) -> bool {
        match (self.address, address.to_canonical()) {
            (IpAddr::V4(network), IpAddr::V4(address)) => {
                let differing = network.to_bits() ^ address.to_bits();
                differing.leading_zeros() >= self.prefix
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                let differing = network.to_bits() ^ address.to_bits();
                differing.leading_zeros() >= self.prefix
            }
            _ => false,
        }
    }
}

/// Which proxy the agent uses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ProxySetting {
    /// `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY`, in upper or
    /// lower case.
    #[default]
    System,
    Manual {
        server: ProxyServer,
        bypass: BypassList,
    },
    Off,
    /// A saved setting that cannot be read. Requests that could need a proxy
    /// fail, because it may have named one.
    Unreadable,
}

/// Where a proxy was set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyOrigin {
    Setting,
    /// The environment variable with this name.
    Variable(&'static str),
}

/// The proxy for one URL scheme, or why it cannot be used.
#[derive(Debug, Clone)]
pub struct EffectiveProxy {
    pub origin: ProxyOrigin,
    pub server: Result<ProxyServer, ProxyError>,
}

/// A [`ProxySetting`] resolved into what a decision needs.
#[derive(Default)]
struct Rules {
    http: Option<EffectiveProxy>,
    https: Option<EffectiveProxy>,
    bypass: BypassList,
}

impl Rules {
    fn new(setting: &ProxySetting) -> Self {
        match setting {
            ProxySetting::System => Self::from_environment(|name| std::env::var(name).ok()),
            ProxySetting::Manual { server, bypass } => {
                Self::for_both(Ok(server.clone()), bypass.clone())
            }
            ProxySetting::Off => Self::default(),
            ProxySetting::Unreadable => {
                Self::for_both(Err(ProxyError::Unreadable), BypassList::default())
            }
        }
    }

    fn for_both(server: Result<ProxyServer, ProxyError>, bypass: BypassList) -> Self {
        let proxy = Some(EffectiveProxy {
            origin: ProxyOrigin::Setting,
            server,
        });
        Self {
            http: proxy.clone(),
            https: proxy,
            bypass,
        }
    }

    /// An unusable proxy is kept as an error: going direct instead would
    /// silently ignore what the administrator configured.
    fn from_environment(read: impl Fn(&str) -> Option<String>) -> Self {
        let first = |names: [&'static str; 2]| {
            names
                .into_iter()
                .find_map(|name| Some((name, read(name)?)))
                .filter(|(_, value)| !value.trim().is_empty())
        };
        let server = |names| {
            first(names)
                .or_else(|| first(["ALL_PROXY", "all_proxy"]))
                .map(|(name, value)| EffectiveProxy {
                    origin: ProxyOrigin::Variable(name),
                    server: ProxyServer::from_environment(&value).map_err(|_| ProxyError::Unusable),
                })
        };
        Self {
            http: server(["HTTP_PROXY", "http_proxy"]),
            https: server(["HTTPS_PROXY", "https_proxy"]),
            bypass: first(["NO_PROXY", "no_proxy"])
                .map(|(_, value)| BypassList::from_environment(&value))
                .unwrap_or_default(),
        }
    }

    fn proxy_for(&self, scheme: &str) -> Option<&EffectiveProxy> {
        match scheme {
            "http" => self.http.as_ref(),
            "https" => self.https.as_ref(),
            _ => None,
        }
    }

    fn server_for(&self, scheme: &str) -> Option<&Result<ProxyServer, ProxyError>> {
        self.proxy_for(scheme).map(|proxy| &proxy.server)
    }
}

/// The agent's one proxy setting. Clones share it, and a decision always uses
/// the setting of that moment, so [`Self::set`] applies to the next request of
/// every holder.
#[derive(Clone)]
pub struct ProxyRouter {
    rules: Arc<RwLock<Arc<Rules>>>,
}

impl Default for ProxyRouter {
    fn default() -> Self {
        Self::new(&ProxySetting::default())
    }
}

impl fmt::Debug for ProxyRouter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyRouter").finish_non_exhaustive()
    }
}

impl ProxyRouter {
    pub fn new(setting: &ProxySetting) -> Self {
        Self {
            rules: Arc::new(RwLock::new(Arc::new(Rules::new(setting)))),
        }
    }

    /// Replaces the setting. Requests already under way keep their route.
    pub fn set(&self, setting: &ProxySetting) {
        *self.rules.write() = Arc::new(Rules::new(setting));
    }

    /// The proxy for `scheme` addresses, `None` when all of them go direct.
    /// Single destinations may still go direct, see [`Self::route`].
    pub fn effective(&self, scheme: &str) -> Option<EffectiveProxy> {
        let rules = self.rules.read();
        rules
            .proxy_for(scheme)
            .filter(|_| !rules.bypass.everything)
            .cloned()
    }

    /// Both gates for a raw URL and the way to it; the counterpart of
    /// [`NetGuard::check_url`] for a caller that sends HTTP.
    pub async fn route_url(&self, guard: &NetGuard, raw: &str) -> Result<Route, RouteError> {
        let url = guard.validate_url(raw)?;
        self.route(guard, &url).await
    }

    /// Decides how to reach `url`. Run this for every request and every
    /// redirect hop, immediately before connecting.
    pub async fn route(&self, guard: &NetGuard, url: &SafeUrl) -> Result<Route, RouteError> {
        // `url` may have been accepted under another policy.
        let url = &guard.validate_url(url.as_request_url().as_str())?;
        let rules = Arc::clone(&self.rules.read());
        let Some(server) = rules.server_for(url.scheme()) else {
            let destination = guard.check_safe_url(url).await?;
            return Ok(Route::direct(url, destination));
        };
        let port = url.port().ok_or(GuardError::MissingHost)?;
        let host = url.host();
        let literal = host.parse::<IpAddr>().ok();
        let name = host.trim_end_matches('.');
        let stays_local = guard.policy().allows_private_networks()
            || (literal.is_none() && (is_local_name(name) || rules.bypass.covers_name(name)));
        let limit = match stays_local {
            true => guard.policy().timeout(),
            false => LOOKUP_LIMIT,
        };
        let resolved = match guard.lookup_within(host, port, limit).await {
            Ok(addresses) if !addresses.is_empty() => {
                guard.validate_resolved(&addresses)?;
                Some(addresses)
            }
            Ok(_) if stays_local => return Err(GuardError::Unresolvable.into()),
            Err(err) if stays_local => return Err(err.into()),
            Ok(_) | Err(_) => None,
        };
        if let Some(addresses) = resolved {
            let public = addresses.iter().all(|ip| classify(*ip).is_global());
            if stays_local || !public || rules.bypass.covers_addresses(&addresses) {
                let destination = CheckedDestination {
                    url: Some(url.clone()),
                    host: host.to_string(),
                    port,
                    addresses,
                };
                return Ok(Route::direct(url, destination));
            }
        }
        let server = server.clone()?;
        let addresses = server.locate(guard).await?;
        Ok(Route {
            url: url.clone(),
            via: Via::Proxy { server, addresses },
        })
    }
}

/// A name that cannot belong to a public host, whatever a failed lookup says.
fn is_local_name(name: &str) -> bool {
    !name.contains('.') || LOCAL_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

/// How one request reaches its destination.
#[derive(Debug, Clone)]
pub enum Via {
    /// Straight to the checked address the connection must be pinned to.
    Direct(CheckedDestination),
    /// Through `server`, pinned to its checked `addresses`. The proxy gets the
    /// destination by name and picks the address itself.
    Proxy {
        server: ProxyServer,
        addresses: Vec<SocketAddr>,
    },
}

/// The decision for one request.
#[derive(Debug, Clone)]
pub struct Route {
    url: SafeUrl,
    via: Via,
}

impl Route {
    fn direct(url: &SafeUrl, destination: CheckedDestination) -> Self {
        Self {
            url: url.clone(),
            via: Via::Direct(destination),
        }
    }

    pub fn url(&self) -> &SafeUrl {
        &self.url
    }

    pub fn via(&self) -> &Via {
        &self.via
    }

    pub fn is_proxied(&self) -> bool {
        matches!(self.via, Via::Proxy { .. })
    }
}

fn percent_decode(text: &str) -> String {
    let mut decoded = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let escaped = (*first == b'%')
            .then(|| tail.get(..2))
            .flatten()
            .filter(|digits| digits.iter().all(u8::is_ascii_hexdigit))
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        decoded.push(escaped.unwrap_or(*first));
        rest = match escaped {
            Some(_) => &tail[2..],
            None => tail,
        };
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(variables: &[(&str, &str)]) -> Rules {
        Rules::from_environment(|name| {
            variables
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| value.to_string())
        })
    }

    fn address(rules: &Rules, scheme: &str) -> Option<String> {
        rules
            .server_for(scheme)
            .map(|server| server.as_ref().expect("usable").to_string())
    }

    #[test]
    fn each_scheme_uses_its_own_variable_and_falls_back_to_all_proxy() {
        let rules = rules(&[
            ("HTTPS_PROXY", "http://secure.example:3128/ignored"),
            ("all_proxy", "fallback.example:8080"),
        ]);
        assert_eq!(
            address(&rules, "https").as_deref(),
            Some("http://secure.example:3128")
        );
        assert_eq!(
            address(&rules, "http").as_deref(),
            Some("http://fallback.example:8080")
        );
    }

    #[test]
    fn the_effective_proxy_names_its_variable_and_hides_the_sign_in_data() {
        let router = |variables: &[(&str, &str)]| ProxyRouter {
            rules: Arc::new(RwLock::new(Arc::new(rules(variables)))),
        };
        let variables = [
            ("https_proxy", "http://me:hunter2@secure.example:3128"),
            ("ALL_PROXY", "socks5://me:hunter2@old.example"),
        ];
        let found = router(&variables);
        let https = found.effective("https").expect("set");
        assert_eq!(https.origin, ProxyOrigin::Variable("https_proxy"));
        assert!(https
            .server
            .as_ref()
            .is_ok_and(|server| server.login().is_some()));
        let http = found.effective("http").expect("set");
        assert_eq!(http.origin, ProxyOrigin::Variable("ALL_PROXY"));
        assert_eq!(http.server, Err(ProxyError::Unusable));
        let rendered = format!("{http:?} {https:?}");
        assert!(!rendered.contains("hunter2"), "{rendered}");

        let everything = [variables[0], ("NO_PROXY", "*")];
        assert!(router(&everything).effective("https").is_none());
    }

    #[test]
    fn an_empty_variable_sets_no_proxy() {
        assert_eq!(address(&rules(&[("HTTP_PROXY", " ")]), "http"), None);
        assert_eq!(address(&rules(&[]), "https"), None);
    }

    #[test]
    fn an_unusable_variable_is_an_error_and_not_a_direct_connection() {
        let rules = rules(&[("ALL_PROXY", "socks5://127.0.0.1:1080")]);
        assert_eq!(rules.server_for("https"), Some(&Err(ProxyError::Unusable)));
    }

    #[test]
    fn sign_in_data_from_a_variable_is_decoded_and_never_rendered() {
        let rules = rules(&[("HTTP_PROXY", "http://me:p%40ss%25@proxy.example:3128")]);
        let server = rules
            .server_for("http")
            .expect("set")
            .clone()
            .expect("usable");
        let login = server.login().expect("sign-in data");
        // `me:p@ss%`
        assert_eq!(login.basic_header(), "Basic bWU6cEBzcyU=");
        let rendered = format!("{server} {server:?} {}", server.url());
        for secret in ["p@ss", "p%40ss", "me:", "bWU6"] {
            assert!(!rendered.contains(secret), "{rendered}");
        }
    }

    #[test]
    fn nonsense_in_no_proxy_is_skipped() {
        let rules = rules(&[("NO_PROXY", "a.example, 10.0.0.0/99,b.example c.example:80")]);
        assert!(rules.bypass.covers_name("a.example"));
        assert!(rules.bypass.covers_name("b.example"));
        assert!(!rules.bypass.covers_name("c.example"));
    }
}
