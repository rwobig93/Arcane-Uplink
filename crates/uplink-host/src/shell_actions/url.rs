//! Builds lookup and search links from the user's provider settings.

use std::net::IpAddr;

use uplink_core::{LookupKind, LookupProviders, SafeUrl};

use super::ShellActionError;

/// Longest web search text sent to a provider.
const MAX_SEARCH_CHARS: usize = 256;

/// A link plus the provider name for the menu text ("Look up on ipinfo.io").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupLink {
    pub url: SafeUrl,
    pub label: String,
}

pub struct UrlBuilder {
    providers: LookupProviders,
}

impl UrlBuilder {
    pub fn new(providers: &LookupProviders) -> Self {
        Self {
            providers: providers.clone(),
        }
    }

    /// The provider name for `kind`, or an error when the stored template is invalid.
    pub fn label(&self, kind: LookupKind) -> Result<String, ShellActionError> {
        self.providers
            .choice(kind)
            .label(kind)
            .map_err(|_| ShellActionError::InvalidUrl)
    }

    pub fn ip_lookup(&self, ip: IpAddr) -> Result<LookupLink, ShellActionError> {
        let template = self.template(LookupKind::Ip)?;
        Ok(LookupLink {
            url: template.render_ip(ip),
            label: self.label(LookupKind::Ip)?,
        })
    }

    pub fn whois(&self, host: &str) -> Result<LookupLink, ShellActionError> {
        self.text_lookup(LookupKind::Host, host)
    }

    pub fn web_search(&self, text: &str) -> Result<LookupLink, ShellActionError> {
        self.text_lookup(LookupKind::Search, text)
    }

    fn text_lookup(&self, kind: LookupKind, text: &str) -> Result<LookupLink, ShellActionError> {
        let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
        let cleaned: String = cleaned.trim().chars().take(MAX_SEARCH_CHARS).collect();
        if cleaned.is_empty() {
            return Err(ShellActionError::EmptyQuery);
        }
        Ok(LookupLink {
            url: self.template(kind)?.render(&cleaned),
            label: self.label(kind)?,
        })
    }

    fn template(&self, kind: LookupKind) -> Result<uplink_core::UrlTemplate, ShellActionError> {
        self.providers
            .choice(kind)
            .template(kind)
            .map_err(|_| ShellActionError::InvalidUrl)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_core::ProviderChoice;

    #[test]
    fn defaults_build_the_documented_links() {
        let builder = UrlBuilder::new(&LookupProviders::default());
        let ip = builder.ip_lookup("203.0.113.7".parse().unwrap()).unwrap();
        assert_eq!(ip.url.as_str(), "https://ipinfo.io/203.0.113.7");
        assert_eq!(ip.label, "ipinfo.io");
        let whois = builder.whois("example.com").unwrap();
        assert_eq!(
            whois.url.as_str(),
            "https://www.whois.com/whois/example.com"
        );
        let search = builder.web_search("a b&c").unwrap();
        assert_eq!(search.url.as_str(), "https://duckduckgo.com/?q=a%20b%26c");
        assert_eq!(search.label, "DuckDuckGo");
    }

    #[test]
    fn a_custom_template_cannot_be_escaped_by_the_query() {
        let providers = LookupProviders {
            search: ProviderChoice::Custom {
                template: "https://s.example/find?q={query}".into(),
            },
            ..Default::default()
        };
        let link = UrlBuilder::new(&providers)
            .web_search("x&y=1#frag \u{e9}\u{7}")
            .unwrap();
        assert_eq!(
            link.url.as_str(),
            "https://s.example/find?q=x%26y%3D1%23frag%20%C3%A9"
        );
        assert_eq!(link.label, "s.example");
    }

    #[test]
    fn an_invalid_stored_template_is_refused_without_fallback() {
        let providers = LookupProviders {
            host: ProviderChoice::Custom {
                template: "http://nope/{query}".into(),
            },
            ..Default::default()
        };
        assert_eq!(
            UrlBuilder::new(&providers).whois("example.com"),
            Err(ShellActionError::InvalidUrl)
        );
    }

    #[test]
    fn empty_text_and_long_text() {
        let builder = UrlBuilder::new(&LookupProviders::default());
        assert_eq!(
            builder.web_search(" \n "),
            Err(ShellActionError::EmptyQuery)
        );
        let link = builder.web_search(&"a".repeat(1000)).unwrap();
        assert_eq!(
            link.url.as_str().len(),
            "https://duckduckgo.com/?q=".len() + 256
        );
    }

    #[test]
    fn ipv6_colons_stay_literal() {
        let link = UrlBuilder::new(&LookupProviders::default())
            .ip_lookup("2001:db8::1".parse().unwrap())
            .unwrap();
        assert_eq!(link.url.as_str(), "https://ipinfo.io/2001:db8::1");
    }
}
