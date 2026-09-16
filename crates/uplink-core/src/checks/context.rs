//! [`CheckContext`]: what one executed service check observed, and [`Value`],
//! the single scalar type the condition DSL compares.
//!
//! Every observation is optional. A field the check could not observe stays
//! `None` and evaluates to [`Value::Unknown`] - never `0`, never `false` - so
//! a condition over missing data fails loudly with the placeholder named
//! instead of silently passing against a zero.

use std::net::IpAddr;
use std::time::Duration;

/// One observation, already coerced out of its transport representation.
///
/// [`Value::Unknown`] is the absence of data. It never compares equal to
/// anything, including another `Unknown`.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Unknown,
    Int(i64),
    Float(f64),
    Duration(Duration),
    Bool(bool),
    Text(String),
    /// A `[BODY]` selector result that is still a JSON array or object.
    Json(serde_json::Value),
}

impl Value {
    pub fn is_unknown(&self) -> bool {
        matches!(self, Value::Unknown)
    }

    /// Length in the Gatus sense: array/object entries, or characters.
    /// `None` when the value has no meaningful length.
    pub fn length(&self) -> Option<usize> {
        match self {
            Value::Text(text) => Some(text.chars().count()),
            Value::Json(serde_json::Value::Array(items)) => Some(items.len()),
            Value::Json(serde_json::Value::Object(fields)) => Some(fields.len()),
            Value::Json(serde_json::Value::String(text)) => Some(text.chars().count()),
            _ => None,
        }
    }

    /// Rendered form used in failure reasons.
    pub fn display(&self) -> String {
        match self {
            Value::Unknown => "unknown".to_string(),
            Value::Int(value) => value.to_string(),
            Value::Float(value) => value.to_string(),
            Value::Duration(value) => format!("{}ms", value.as_millis()),
            Value::Bool(value) => value.to_string(),
            Value::Text(value) => value.clone(),
            Value::Json(value) => value.to_string(),
        }
    }

    /// Numeric view used for ordering comparisons. Durations compare in
    /// milliseconds, so `[RESPONSE_TIME] < 500` means 500 ms (Gatus rule).
    pub(crate) fn as_number(&self) -> Option<f64> {
        match self {
            Value::Int(value) => Some(*value as f64),
            Value::Float(value) => Some(*value),
            Value::Duration(value) => Some(value.as_millis() as f64),
            Value::Text(text) => text.parse::<f64>().ok(),
            Value::Json(serde_json::Value::Number(number)) => number.as_f64(),
            Value::Json(serde_json::Value::String(text)) => text.parse::<f64>().ok(),
            _ => None,
        }
    }

    /// Text view used for equality against a word literal or `pat(...)`.
    pub(crate) fn as_text(&self) -> Option<String> {
        match self {
            Value::Unknown => None,
            Value::Json(serde_json::Value::String(text)) => Some(text.clone()),
            Value::Json(value) => Some(value.to_string()),
            other => Some(other.display()),
        }
    }

    /// Converts a JSON scalar into its natural [`Value`]; arrays and objects
    /// stay [`Value::Json`] so `len()` and `has()` still work on them.
    pub(crate) fn from_json(value: serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Value::Unknown,
            serde_json::Value::Bool(flag) => Value::Bool(flag),
            serde_json::Value::String(text) => Value::Text(text),
            serde_json::Value::Number(ref number) => number
                .as_i64()
                .map(Value::Int)
                .or_else(|| number.as_f64().map(Value::Float))
                .unwrap_or(Value::Unknown),
            other => Value::Json(other),
        }
    }
}

/// What a single executed check observed. Executors fill in only the fields
/// their check type produces; everything else stays `None`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CheckContext {
    /// HTTP response status.
    pub status: Option<u16>,
    /// Wall time the check took.
    pub response_time: Option<Duration>,
    /// Response body, verbatim and length-capped by the executor.
    pub body: Option<String>,
    /// `body` parsed as JSON, when it parsed. Kept separate so a non-JSON
    /// body still supports `[BODY] == ...` and `pat(...)`.
    pub body_json: Option<serde_json::Value>,
    /// Address the target resolved to.
    pub ip: Option<IpAddr>,
    /// Whether the transport connected at all (TCP checks).
    pub connected: Option<bool>,
    /// Time remaining until the served certificate expires.
    pub certificate_expiration: Option<Duration>,
    /// DNS response code, e.g. `NOERROR`, `NXDOMAIN`.
    pub dns_rcode: Option<String>,
}

impl CheckContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores `body` and, when it parses as JSON, its parsed form.
    pub fn with_body(mut self, body: impl Into<String>) -> Self {
        let body = body.into();
        self.body_json = serde_json::from_str(&body).ok();
        self.body = Some(body);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(text: &str) -> serde_json::Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn unknown_never_yields_a_number_or_text() {
        assert!(Value::Unknown.is_unknown());
        assert_eq!(Value::Unknown.as_number(), None);
        assert_eq!(Value::Unknown.as_text(), None);
        assert_eq!(Value::Unknown.display(), "unknown");
    }

    #[test]
    fn durations_compare_in_milliseconds() {
        let second = Value::Duration(Duration::from_secs(1));
        assert_eq!(second.as_number(), Some(1000.0));
        assert_eq!(
            Value::Duration(Duration::from_millis(250)).display(),
            "250ms"
        );
    }

    #[test]
    fn json_scalars_collapse_to_their_natural_value() {
        assert_eq!(Value::from_json(json("7")), Value::Int(7));
        assert_eq!(Value::from_json(json("1.5")), Value::Float(1.5));
        assert_eq!(Value::from_json(json("true")), Value::Bool(true));
        assert_eq!(Value::from_json(json(r#""hi""#)), Value::Text("hi".into()));
        // `null` is absent data, not a value - the None-not-0 rule.
        assert_eq!(Value::from_json(json("null")), Value::Unknown);
        assert!(matches!(Value::from_json(json("[1,2]")), Value::Json(_)));
    }

    #[test]
    fn length_counts_entries_for_containers_and_characters_for_text() {
        assert_eq!(Value::Json(json("[1,2,3]")).length(), Some(3));
        assert_eq!(Value::Json(json(r#"{"a":1}"#)).length(), Some(1));
        assert_eq!(Value::Text("abcd".into()).length(), Some(4));
        assert_eq!(Value::Int(10).length(), None);
        assert_eq!(Value::Unknown.length(), None);
    }

    #[test]
    fn with_body_parses_json_only_when_the_body_is_json() {
        let context = CheckContext::new().with_body(r#"{"status":"ok"}"#);
        assert_eq!(context.body_json, Some(json(r#"{"status":"ok"}"#)));
        let plain = CheckContext::new().with_body("pong");
        assert_eq!(plain.body.as_deref(), Some("pong"));
        assert_eq!(plain.body_json, None);
    }
}
