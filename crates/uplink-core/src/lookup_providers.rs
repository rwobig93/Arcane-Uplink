//! Web lookup providers: which site an IP lookup, a host lookup and a web search open, and
//! the URL templates that build those links.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};

/// Longest custom template accepted.
pub const MAX_TEMPLATE_LEN: usize = 512;
const PLACEHOLDER: &str = "{query}";

/// A URL that is safe to hand to the system opener: `https` (or `http` when the caller opts
/// in), a host, and no whitespace or control characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeUrl(String);

impl SafeUrl {
    pub fn parse(url: &str, allow_http: bool) -> Result<Self, TemplateError> {
        let rest = if let Some(rest) = url.strip_prefix("https://") {
            rest
        } else if let (true, Some(rest)) = (allow_http, url.strip_prefix("http://")) {
            rest
        } else {
            return Err(TemplateError::NotHttps);
        };
        if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(TemplateError::InvalidCharacter);
        }
        if rest.starts_with(['/', '?', '#']) || rest.is_empty() {
            return Err(TemplateError::MissingHost);
        }
        Ok(Self(url.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SafeUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why a custom URL template was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    #[error("use an https address")]
    NotHttps,
    #[error("add {{query}} where the address or search text goes")]
    MissingPlaceholder,
    #[error("use {{query}} only once")]
    MultiplePlaceholders,
    #[error("{{query}} must come after the site name")]
    PlaceholderInHost,
    #[error("the address must not contain a user name or password")]
    UserInfo,
    #[error("the address must not contain spaces, control characters or backslashes")]
    InvalidCharacter,
    #[error("the address needs a site name")]
    MissingHost,
    #[error("the address is longer than {MAX_TEMPLATE_LEN} characters")]
    TooLong,
}

/// A validated `https` URL with exactly one `{query}` placeholder after the host, so the
/// query can never choose the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlTemplate {
    text: String,
    host_end: usize,
}

impl UrlTemplate {
    pub fn parse(text: &str) -> Result<Self, TemplateError> {
        let text = text.trim();
        if text.chars().count() > MAX_TEMPLATE_LEN {
            return Err(TemplateError::TooLong);
        }
        if text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
        {
            return Err(TemplateError::InvalidCharacter);
        }
        let Some(rest) = text.strip_prefix("https://") else {
            return Err(TemplateError::NotHttps);
        };
        let placeholders = text.matches(PLACEHOLDER).count();
        if placeholders == 0 {
            return Err(TemplateError::MissingPlaceholder);
        }
        if placeholders > 1 {
            return Err(TemplateError::MultiplePlaceholders);
        }
        let authority_len = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..authority_len];
        if authority.contains(PLACEHOLDER) {
            return Err(TemplateError::PlaceholderInHost);
        }
        if authority.contains('@') {
            return Err(TemplateError::UserInfo);
        }
        let host = host_of(authority);
        if host.is_empty() {
            return Err(TemplateError::MissingHost);
        }
        Ok(Self {
            text: text.to_owned(),
            host_end: "https://".len() + authority_len,
        })
    }

    /// The site the template points at, used as the menu label.
    pub fn label(&self) -> String {
        host_of(&self.text["https://".len()..self.host_end]).to_ascii_lowercase()
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Substitutes the query with every byte outside the RFC 3986 unreserved set
    /// percent-encoded.
    pub fn render(&self, query: &str) -> SafeUrl {
        self.render_encoded(&UrlEncoder::encode(query, false))
    }

    /// Like [`Self::render`] for an IP address: IPv6 colons stay literal.
    pub fn render_ip(&self, ip: IpAddr) -> SafeUrl {
        self.render_encoded(&UrlEncoder::encode(&ip.to_string(), true))
    }

    fn render_encoded(&self, encoded: &str) -> SafeUrl {
        SafeUrl(self.text.replacen(PLACEHOLDER, encoded, 1))
    }
}

fn host_of(authority: &str) -> &str {
    if authority.starts_with('[') {
        return authority;
    }
    authority.split(':').next().unwrap_or("")
}

/// Percent-encoder for URL query text.
pub struct UrlEncoder;

impl UrlEncoder {
    pub fn encode(text: &str, keep_colon: bool) -> String {
        use std::fmt::Write;

        let mut out = String::with_capacity(text.len());
        for &byte in text.as_bytes() {
            if byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'.' | b'_' | b'~')
                || (keep_colon && byte == b':')
            {
                out.push(char::from(byte));
            } else {
                let _ = write!(out, "%{byte:02X}");
            }
        }
        out
    }
}

/// Which kind of lookup a provider serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupKind {
    Ip,
    Host,
    Search,
}

impl LookupKind {
    pub fn default_template(self) -> &'static str {
        match self {
            Self::Ip => "https://ipinfo.io/{query}",
            Self::Host => "https://www.whois.com/whois/{query}",
            Self::Search => "https://duckduckgo.com/?q={query}",
        }
    }

    pub fn default_label(self) -> &'static str {
        match self {
            Self::Ip => "ipinfo.io",
            Self::Host => "whois.com",
            Self::Search => "DuckDuckGo",
        }
    }
}

/// The site behind one kind of lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderChoice {
    #[default]
    Default,
    Custom {
        template: String,
    },
}

impl ProviderChoice {
    /// The template for `kind`; a stored custom template that no longer validates is an
    /// error, never a silent fallback to the default.
    pub fn template(&self, kind: LookupKind) -> Result<UrlTemplate, TemplateError> {
        match self {
            Self::Default => UrlTemplate::parse(kind.default_template()),
            Self::Custom { template } => UrlTemplate::parse(template),
        }
    }

    /// The label naming the site, for menu text.
    pub fn label(&self, kind: LookupKind) -> Result<String, TemplateError> {
        match self {
            Self::Default => Ok(kind.default_label().to_owned()),
            Self::Custom { template } => UrlTemplate::parse(template).map(|t| t.label()),
        }
    }
}

/// The user's provider choices for IP lookups, host lookups and web searches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LookupProviders {
    pub ip: ProviderChoice,
    pub host: ProviderChoice,
    pub search: ProviderChoice,
}

impl LookupProviders {
    pub fn choice(&self, kind: LookupKind) -> &ProviderChoice {
        match kind {
            LookupKind::Ip => &self.ip,
            LookupKind::Host => &self.host,
            LookupKind::Search => &self.search,
        }
    }

    pub fn choice_mut(&mut self, kind: LookupKind) -> &mut ProviderChoice {
        match kind {
            LookupKind::Ip => &mut self.ip,
            LookupKind::Host => &mut self.host,
            LookupKind::Search => &mut self.search,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_templates_are_valid() {
        for kind in [LookupKind::Ip, LookupKind::Host, LookupKind::Search] {
            let template = UrlTemplate::parse(kind.default_template()).unwrap();
            assert!(!template.label().is_empty());
        }
    }

    #[test]
    fn defaults_and_serde_round_trip() {
        let providers = LookupProviders::default();
        assert_eq!(providers.ip, ProviderChoice::Default);
        assert_eq!(providers.ip.label(LookupKind::Ip).unwrap(), "ipinfo.io");
        assert_eq!(providers.host.label(LookupKind::Host).unwrap(), "whois.com");
        assert_eq!(
            providers.search.label(LookupKind::Search).unwrap(),
            "DuckDuckGo"
        );

        let custom = LookupProviders {
            search: ProviderChoice::Custom {
                template: "https://Example.org/s?q={query}".into(),
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&custom).unwrap();
        assert_eq!(
            serde_json::from_str::<LookupProviders>(&json).unwrap(),
            custom
        );
        assert_eq!(
            custom.search.label(LookupKind::Search).unwrap(),
            "example.org"
        );
    }

    #[test]
    fn a_missing_field_loads_as_default() {
        let providers: LookupProviders =
            serde_json::from_str(r#"{"ip":{"kind":"default"}}"#).unwrap();
        assert_eq!(providers, LookupProviders::default());
        let empty: LookupProviders = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, LookupProviders::default());
    }

    #[test]
    fn templates_are_validated() {
        let bad = [
            ("http://a.org/{query}", TemplateError::NotHttps),
            ("javascript:{query}", TemplateError::NotHttps),
            ("https://a.org/", TemplateError::MissingPlaceholder),
            (
                "https://a.org/{query}/{query}",
                TemplateError::MultiplePlaceholders,
            ),
            ("https://{query}.a.org/", TemplateError::PlaceholderInHost),
            ("https://{query}", TemplateError::PlaceholderInHost),
            ("https://u:p@a.org/{query}", TemplateError::UserInfo),
            ("https://a.org/{query} x", TemplateError::InvalidCharacter),
            ("https://a.org/{query}\nx", TemplateError::InvalidCharacter),
            (
                r"https://a.org\@b.org/{query}",
                TemplateError::InvalidCharacter,
            ),
            ("https:///{query}", TemplateError::MissingHost),
        ];
        for (text, error) in bad {
            assert_eq!(UrlTemplate::parse(text), Err(error), "{text}");
        }
        let long = format!("https://a.org/{}{{query}}", "x".repeat(600));
        assert_eq!(UrlTemplate::parse(&long), Err(TemplateError::TooLong));
    }

    #[test]
    fn rendering_encodes_the_query() {
        let template = UrlTemplate::parse("https://a.org/s?q={query}&x=1").unwrap();
        assert_eq!(
            template.render("a b&c#d%e\u{e9}/").as_str(),
            "https://a.org/s?q=a%20b%26c%23d%25e%C3%A9%2F&x=1"
        );
        let ip: IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(
            template.render_ip(ip).as_str(),
            "https://a.org/s?q=2001:db8::1&x=1"
        );
        assert_eq!(
            template.render("::1").as_str(),
            "https://a.org/s?q=%3A%3A1&x=1"
        );
    }

    #[test]
    fn safe_url_accepts_https_only_by_default() {
        assert!(SafeUrl::parse("https://a.org/x", false).is_ok());
        assert!(SafeUrl::parse("http://a.org/x", false).is_err());
        assert!(SafeUrl::parse("http://a.org/x", true).is_ok());
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://a.org/a b",
            "https://",
            "https:///x",
            "https://a.org/\n",
        ] {
            assert!(SafeUrl::parse(bad, true).is_err(), "{bad}");
        }
    }
}
