//! Form-shaped mirror of `ServiceCheck`, the Gatus-style check attached to a target.
//!
//! Validation is deliberately shallow - enough to catch obvious mistakes before a round trip,
//! never a second implementation of the condition language. The agent parses every condition
//! and is the authority; it rejects a bad check with `BadRequest` rather than adjusting it.

use std::fmt;

use uplink_core::net_guard::MAX_CONDITIONS;
use uplink_proto::reachability::{CheckKind, DnsRecordType, HttpMethod, ServiceCheck};

use super::field_errors::FieldErrors;

/// `None` keeps the target on the plain ICMP/TCP/UDP probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CheckKindId {
    #[default]
    None,
    Http,
    Tls,
    Dns,
    TcpPort,
}

impl CheckKindId {
    pub const ALL: [Self; 5] = [Self::None, Self::Http, Self::Tls, Self::Dns, Self::TcpPort];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "Ping and route check only",
            Self::Http => "Website responds (HTTP or HTTPS)",
            Self::Tls => "Certificate expiry",
            Self::Dns => "Name lookup (DNS)",
            Self::TcpPort => "Port is open",
        }
    }

    /// Placeholders the kind can populate, shown as input hints.
    pub fn placeholders(self) -> &'static [&'static str] {
        match self {
            Self::None => &[],
            Self::Http => &["[STATUS]", "[RESPONSE_TIME]", "[BODY]", "[IP]"],
            Self::Tls => &["[CERTIFICATE_EXPIRATION]", "[CONNECTED]", "[RESPONSE_TIME]"],
            Self::Dns => &["[DNS_RCODE]", "[BODY]", "[IP]", "[RESPONSE_TIME]"],
            Self::TcpPort => &["[CONNECTED]", "[RESPONSE_TIME]", "[IP]"],
        }
    }

    /// The suggested starting condition when the kind is first selected.
    pub fn default_conditions(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Http => "[STATUS] == 200",
            Self::Tls => "[CERTIFICATE_EXPIRATION] > 168h",
            Self::Dns => "[DNS_RCODE] == NOERROR",
            Self::TcpPort => "[CONNECTED] == true",
        }
    }

    /// Whether the target form shows the settings only the plain ping and route probe uses
    /// (protocol, port, IP versions, route interval, pings per check, maximum hops). A service
    /// check runs on the check interval and reply wait alone.
    pub fn uses_probe_fields(self) -> bool {
        self == Self::None
    }

    pub fn needs_port(self) -> bool {
        matches!(self, Self::Tls | Self::TcpPort)
    }
}

impl fmt::Display for CheckKindId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

pub const DNS_RECORD_TYPES: [DnsRecordType; 6] = [
    DnsRecordType::A,
    DnsRecordType::Aaaa,
    DnsRecordType::Cname,
    DnsRecordType::Mx,
    DnsRecordType::Ns,
    DnsRecordType::Txt,
];

pub fn dns_record_label(record: DnsRecordType) -> &'static str {
    match record {
        DnsRecordType::A => "A",
        DnsRecordType::Aaaa => "AAAA",
        DnsRecordType::Cname => "CNAME",
        DnsRecordType::Mx => "MX",
        DnsRecordType::Ns => "NS",
        DnsRecordType::Txt => "TXT",
    }
}

pub const HTTP_METHODS: [HttpMethod; 2] = [HttpMethod::Get, HttpMethod::Head];

pub fn http_method_label(method: HttpMethod) -> &'static str {
    match method {
        HttpMethod::Get => "GET",
        HttpMethod::Head => "HEAD",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckField {
    Conditions,
    Url,
    Port,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckFormValues {
    pub kind: CheckKindId,
    /// A new HTTP URL to save. Ignored while `url_set` keeps the stored one.
    pub url: String,
    /// Keep the URL the agent already holds. The agent never returns a check URL in full, so
    /// this is the default for an existing HTTP check; replacing it is deliberate.
    pub url_set: bool,
    /// The stored URL's redacted display form (scheme, host, port, path - never credentials or
    /// the query string), or `None` when nothing is stored. Empty when the agent could not
    /// redact it safely.
    pub stored_url: Option<String>,
    pub method: HttpMethod,
    pub port: String,
    pub record: DnsRecordType,
    /// One condition per line.
    pub conditions: String,
    pub allow_private_networks: bool,
    pub allow_plaintext_http: bool,
}

impl Default for CheckFormValues {
    fn default() -> Self {
        Self::empty()
    }
}

impl CheckFormValues {
    pub fn empty() -> Self {
        Self {
            kind: CheckKindId::None,
            url: String::new(),
            url_set: false,
            stored_url: None,
            method: HttpMethod::Get,
            port: String::new(),
            record: DnsRecordType::A,
            conditions: String::new(),
            allow_private_networks: false,
            allow_plaintext_http: false,
        }
    }

    pub fn from_check(check: Option<&ServiceCheck>) -> Self {
        let Some(check) = check else {
            return Self::empty();
        };
        let base = Self {
            conditions: check.conditions.join("\n"),
            allow_private_networks: check.allow_private_networks,
            allow_plaintext_http: check.allow_plaintext_http,
            ..Self::empty()
        };
        match &check.kind {
            CheckKind::Http { url, method } if check.url_set => Self {
                kind: CheckKindId::Http,
                method: *method,
                url_set: true,
                stored_url: Some(url.clone()),
                ..base
            },
            CheckKind::Http { url, method } => Self {
                kind: CheckKindId::Http,
                method: *method,
                url: url.clone(),
                ..base
            },
            CheckKind::Tls { port } => Self {
                kind: CheckKindId::Tls,
                port: port.to_string(),
                ..base
            },
            CheckKind::Dns { record } => Self {
                kind: CheckKindId::Dns,
                record: *record,
                ..base
            },
            CheckKind::TcpPort { port } => Self {
                kind: CheckKindId::TcpPort,
                port: port.to_string(),
                ..base
            },
        }
    }

    /// Switches the kind, seeding the suggested condition but never overwriting typed text.
    pub fn select_kind(&mut self, kind: CheckKindId) {
        self.kind = kind;
        if self.conditions.trim().is_empty() {
            self.conditions = kind.default_conditions().to_owned();
        }
    }

    /// Edits the URL field with write-only semantics: typing replaces the stored URL, and
    /// clearing the field again keeps it.
    pub fn edit_url(&mut self, text: String) {
        self.url_set = self.stored_url.is_some() && text.trim().is_empty();
        self.url = text;
    }

    /// `None` when the target has no service check.
    pub fn to_service_check(&self) -> Option<ServiceCheck> {
        let port = self.port.trim().parse::<u16>().unwrap_or(0);
        let kind = match self.kind {
            CheckKindId::None => return None,
            // A kept URL is never echoed back, not even in its redacted form.
            CheckKindId::Http => CheckKind::Http {
                url: if self.url_set {
                    String::new()
                } else {
                    self.url.trim().to_owned()
                },
                method: self.method,
            },
            CheckKindId::Tls => CheckKind::Tls { port },
            CheckKindId::Dns => CheckKind::Dns {
                record: self.record,
            },
            CheckKindId::TcpPort => CheckKind::TcpPort { port },
        };
        Some(ServiceCheck {
            kind,
            conditions: parse_conditions(&self.conditions),
            allow_private_networks: self.allow_private_networks,
            allow_plaintext_http: self.allow_plaintext_http,
            url_set: self.kind == CheckKindId::Http && self.url_set,
        })
    }

    /// A condition must at least name a placeholder and a comparator. Everything subtler
    /// (operands, `pat()`/`any()`/`len()`, durations, JSON paths) is left to the agent's parser,
    /// which reports the offending token.
    pub fn validate(&self) -> FieldErrors<CheckField> {
        let mut errors = FieldErrors::default();
        if self.kind == CheckKindId::None {
            return errors;
        }

        let conditions = parse_conditions(&self.conditions);
        if conditions.is_empty() {
            errors.set(
                CheckField::Conditions,
                "Add at least one condition, for example [STATUS] == 200.",
            );
        } else if conditions.len() > MAX_CONDITIONS {
            errors.set(
                CheckField::Conditions,
                format!("Use at most {MAX_CONDITIONS} conditions."),
            );
        } else if let Some(malformed) = conditions.iter().find(|c| !looks_like_condition(c)) {
            errors.set(
                CheckField::Conditions,
                format!("'{malformed}' is not a valid condition."),
            );
        }

        if self.kind == CheckKindId::Http && !self.url_set {
            if let Some(message) = url_error(self.url.trim(), self.allow_plaintext_http) {
                errors.set(CheckField::Url, message);
            }
        }

        if self.kind.needs_port() && !is_port(&self.port) {
            errors.set(CheckField::Port, "Port must be a number from 1 to 65535.");
        }
        errors
    }
}

/// Non-empty, trimmed conditions, one per line.
pub fn parse_conditions(text: &str) -> Vec<String> {
    text.split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn looks_like_condition(condition: &str) -> bool {
    let has_comparator =
        condition.contains(['<', '>']) || condition.contains("==") || condition.contains("!=");
    condition.contains('[') && has_comparator
}

fn url_error(url: &str, allow_plaintext_http: bool) -> Option<&'static str> {
    let lower = url.to_ascii_lowercase();
    if url.is_empty() {
        Some("Address is required.")
    } else if !lower.starts_with("https://") && !lower.starts_with("http://") {
        Some("The address must start with https:// (or turn on Allow unencrypted http:// addresses below).")
    } else if lower.starts_with("http://") && !allow_plaintext_http {
        Some("Turn on Allow unencrypted http:// addresses below to use this address.")
    } else if has_credentials(url) {
        Some("Remove the user name and password from the address.")
    } else {
        None
    }
}

/// Whether the authority (between `//` and the next `/`) carries `user@`.
fn has_credentials(url: &str) -> bool {
    let Some(start) = url.find("//") else {
        return false;
    };
    if url[..start].contains('/') {
        return false;
    }
    let rest = &url[start + 2..];
    let authority = rest.split('/').next().unwrap_or("");
    authority.contains('@')
}

fn is_port(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|b| b.is_ascii_digit())
        && value
            .parse::<u32>()
            .is_ok_and(|p| (1..=65_535).contains(&p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(kind: CheckKindId) -> CheckFormValues {
        CheckFormValues {
            kind,
            ..CheckFormValues::empty()
        }
    }

    #[test]
    fn leaves_a_target_probe_only_when_no_check_kind_is_selected() {
        let values = CheckFormValues::empty();
        assert_eq!(values.kind, CheckKindId::None);
        assert_eq!(values.to_service_check(), None);
        assert!(values.validate().is_empty());
        assert_eq!(CheckKindId::None.default_conditions(), "");
    }

    #[test]
    fn round_trips_every_check_kind_through_the_wire_shape() {
        let cases = [
            CheckFormValues {
                url: "https://example.com/health".into(),
                conditions: "[STATUS] == 200".into(),
                ..form(CheckKindId::Http)
            },
            CheckFormValues {
                port: "443".into(),
                conditions: "[CERTIFICATE_EXPIRATION] > 168h".into(),
                ..form(CheckKindId::Tls)
            },
            CheckFormValues {
                record: DnsRecordType::Mx,
                conditions: "[DNS_RCODE] == NOERROR".into(),
                ..form(CheckKindId::Dns)
            },
            CheckFormValues {
                port: "5432".into(),
                conditions: "[CONNECTED] == true".into(),
                ..form(CheckKindId::TcpPort)
            },
        ];
        for values in cases {
            let check = values.to_service_check().expect("a check");
            let restored = CheckFormValues::from_check(Some(&check));
            assert_eq!(restored.kind, values.kind);
            assert_eq!(restored.conditions, values.conditions);
            match values.kind {
                CheckKindId::Http => assert_eq!(restored.url, values.url),
                CheckKindId::Dns => assert_eq!(restored.record, values.record),
                CheckKindId::Tls | CheckKindId::TcpPort => assert_eq!(restored.port, values.port),
                CheckKindId::None => {}
            }
        }
        assert_eq!(CheckFormValues::from_check(None), CheckFormValues::empty());
    }

    /// An HTTP check as a Read-tier response carries it: redacted, `url_set`.
    fn read_check() -> ServiceCheck {
        ServiceCheck {
            kind: CheckKind::Http {
                url: "https://api.example.com:8443/v1/health".into(),
                method: HttpMethod::Get,
            },
            conditions: vec!["[STATUS] == 200".into()],
            allow_private_networks: false,
            allow_plaintext_http: false,
            url_set: true,
        }
    }

    #[test]
    fn keeps_the_stored_url_on_an_unchanged_re_save_and_never_echoes_the_display_form() {
        let values = CheckFormValues::from_check(Some(&read_check()));
        assert_eq!(values.kind, CheckKindId::Http);
        assert_eq!(values.url, "");
        assert!(values.url_set);
        assert_eq!(
            values.stored_url.as_deref(),
            Some("https://api.example.com:8443/v1/health")
        );
        assert!(values.validate().is_empty());

        let saved = values.to_service_check().unwrap();
        assert!(saved.url_set);
        assert_eq!(
            saved.kind,
            CheckKind::Http {
                url: String::new(),
                method: HttpMethod::Get
            }
        );
    }

    #[test]
    fn sends_a_replacement_url_only_when_the_user_deliberately_enters_one() {
        let replacing = CheckFormValues {
            url_set: false,
            url: " https://status.example.org/ping?key=new ".into(),
            ..CheckFormValues::from_check(Some(&read_check()))
        };
        let saved = replacing.to_service_check().unwrap();
        assert!(!saved.url_set);
        assert_eq!(
            saved.kind,
            CheckKind::Http {
                url: "https://status.example.org/ping?key=new".into(),
                method: HttpMethod::Get
            }
        );
        // A replacement is validated like any new URL.
        let empty = CheckFormValues {
            url: String::new(),
            ..replacing
        };
        assert_eq!(
            empty.validate().get(CheckField::Url),
            Some("Address is required.")
        );
    }

    #[test]
    fn never_claims_a_stored_url_for_a_non_http_check() {
        let switched = CheckFormValues {
            kind: CheckKindId::TcpPort,
            port: "443".into(),
            ..CheckFormValues::from_check(Some(&read_check()))
        };
        assert!(!switched.to_service_check().unwrap().url_set);
        let empty = CheckFormValues::empty();
        assert!(!empty.url_set);
        assert_eq!(empty.stored_url, None);
    }

    #[test]
    fn an_empty_url_field_keeps_the_stored_url_and_typing_replaces_it() {
        let mut values = CheckFormValues::from_check(Some(&read_check()));
        values.edit_url("https://new.example.com".into());
        assert!(!values.url_set);
        values.edit_url("   ".into());
        assert!(values.url_set);
        assert!(values.to_service_check().unwrap().url_set);

        let mut fresh = form(CheckKindId::Http);
        fresh.edit_url(String::new());
        assert!(!fresh.url_set, "nothing stored to keep");
    }

    #[test]
    fn splits_conditions_per_line_dropping_blanks_and_whitespace() {
        assert_eq!(
            parse_conditions("  [STATUS] == 200 \n\n [BODY].ok == true  \n"),
            vec!["[STATUS] == 200", "[BODY].ok == true"]
        );
        assert!(parse_conditions("   ").is_empty());
    }

    #[test]
    fn requires_at_least_one_condition_and_caps_the_count_like_the_agent() {
        let base = CheckFormValues {
            port: "22".into(),
            ..form(CheckKindId::TcpPort)
        };
        assert_eq!(
            base.validate().get(CheckField::Conditions),
            Some("Add at least one condition, for example [STATUS] == 200.")
        );
        let too_many = (0..=MAX_CONDITIONS)
            .map(|i| format!("[STATUS] == {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let values = CheckFormValues {
            conditions: too_many,
            ..base
        };
        assert_eq!(
            values.validate().get(CheckField::Conditions),
            Some(format!("Use at most {MAX_CONDITIONS} conditions.").as_str())
        );
    }

    #[test]
    fn rejects_text_that_is_obviously_not_a_condition() {
        let base = CheckFormValues {
            port: "22".into(),
            ..form(CheckKindId::TcpPort)
        };
        let bad = CheckFormValues {
            conditions: "totally not a condition".into(),
            ..base.clone()
        };
        assert!(bad
            .validate()
            .get(CheckField::Conditions)
            .unwrap()
            .contains("is not a valid condition"));
        // Anything with a placeholder and a comparator passes to the agent.
        let good = CheckFormValues {
            conditions: "[CONNECTED] == true".into(),
            ..base
        };
        assert_eq!(good.validate().get(CheckField::Conditions), None);
    }

    #[test]
    fn enforces_the_http_scheme_allow_list_and_refuses_embedded_credentials() {
        let http = |url: &str, plaintext: bool| {
            CheckFormValues {
                url: url.into(),
                conditions: "[STATUS] == 200".into(),
                allow_plaintext_http: plaintext,
                ..form(CheckKindId::Http)
            }
            .validate()
            .get(CheckField::Url)
            .map(str::to_owned)
        };
        assert_eq!(http("https://example.com", false), None);
        assert_eq!(http("", false).as_deref(), Some("Address is required."));
        assert!(http("ftp://example.com", false)
            .unwrap()
            .contains("https://"));
        assert!(http("http://example.com", false)
            .unwrap()
            .contains("Allow unencrypted"));
        assert_eq!(http("http://example.com", true), None);
        assert_eq!(
            http("https://user:pw@example.com", false).as_deref(),
            Some("Remove the user name and password from the address.")
        );
    }

    #[test]
    fn validates_ports_for_the_kinds_that_need_one() {
        for kind in [CheckKindId::Tls, CheckKindId::TcpPort] {
            let with_port = |port: &str| CheckFormValues {
                port: port.into(),
                conditions: "[CONNECTED] == true".into(),
                ..form(kind)
            };
            assert_eq!(with_port("443").validate().get(CheckField::Port), None);
            for port in ["", "0", "65536", "http"] {
                assert_eq!(
                    with_port(port).validate().get(CheckField::Port),
                    Some("Port must be a number from 1 to 65535.")
                );
            }
        }
        // DNS and HTTP take no port field.
        let dns = CheckFormValues {
            conditions: "[DNS_RCODE] == NOERROR".into(),
            ..form(CheckKindId::Dns)
        };
        assert_eq!(dns.validate().get(CheckField::Port), None);
    }

    #[test]
    fn only_a_target_without_a_service_check_uses_the_probe_fields() {
        for kind in CheckKindId::ALL {
            assert_eq!(
                kind.uses_probe_fields(),
                kind == CheckKindId::None,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn suggests_a_starting_condition_for_each_kind() {
        assert_eq!(CheckKindId::Http.default_conditions(), "[STATUS] == 200");
        assert!(CheckKindId::Tls
            .default_conditions()
            .contains("[CERTIFICATE_EXPIRATION]"));
        assert!(CheckKindId::Dns
            .default_conditions()
            .contains("[DNS_RCODE]"));
        assert!(CheckKindId::TcpPort
            .default_conditions()
            .contains("[CONNECTED]"));
    }

    #[test]
    fn selecting_a_kind_seeds_conditions_without_overwriting_typed_text() {
        let mut values = CheckFormValues::empty();
        values.select_kind(CheckKindId::Http);
        assert_eq!(values.conditions, "[STATUS] == 200");
        values.select_kind(CheckKindId::Dns);
        assert_eq!(values.conditions, "[STATUS] == 200");
    }

    #[test]
    fn carries_the_network_opt_ins_onto_the_wire_defaulting_to_off() {
        let base = CheckFormValues {
            port: "22".into(),
            conditions: "[CONNECTED] == true".into(),
            ..form(CheckKindId::TcpPort)
        };
        let off = base.to_service_check().unwrap();
        assert!(!off.allow_private_networks);
        assert!(!off.allow_plaintext_http);

        let on = CheckFormValues {
            allow_private_networks: true,
            ..base
        }
        .to_service_check()
        .unwrap();
        assert!(on.allow_private_networks);
    }
}
