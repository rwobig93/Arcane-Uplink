//! [`SafeUrl`]: a URL that passed the guard's first gate and cannot be
//! rendered in full by accident.
//!
//! For a webhook, Discord or Slack channel the URL *is* the channel secret,
//! and a service-check URL may carry a token in its query string, so both
//! `Debug` and `Display` emit scheme, host, port and path only (review
//! finding F1). The unredacted value is reachable only through the explicitly
//! named [`SafeUrl::as_request_url`].

use std::fmt;

use url::Url;

#[derive(Clone, PartialEq, Eq)]
pub struct SafeUrl {
    url: Url,
}

impl SafeUrl {
    /// Only the guard may mint one: construction means "this passed gate
    /// one".
    pub(super) fn new(url: Url) -> Self {
        Self { url }
    }

    pub fn scheme(&self) -> &str {
        self.url.scheme()
    }

    /// Host with any IPv6 brackets removed, so it can be compared against a
    /// resolved address or handed to a DNS override.
    pub fn host(&self) -> &str {
        self.url
            .host_str()
            .unwrap_or_default()
            .trim_start_matches('[')
            .trim_end_matches(']')
    }

    pub fn port(&self) -> Option<u16> {
        self.url.port_or_known_default()
    }

    /// The URL to actually request. Never log this.
    pub fn as_request_url(&self) -> &Url {
        &self.url
    }

    pub fn into_url(self) -> Url {
        self.url
    }

    /// Scheme, host, port and path - no userinfo, no query string.
    pub fn redacted(&self) -> String {
        let mut rendered = format!("{}://{}", self.url.scheme(), self.host());
        if let Some(port) = self.url.port() {
            rendered.push_str(&format!(":{port}"));
        }
        rendered.push_str(self.url.path());
        rendered
    }
}

impl fmt::Display for SafeUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}

impl fmt::Debug for SafeUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SafeUrl({})", self.redacted())
    }
}
