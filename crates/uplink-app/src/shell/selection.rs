//! The selection a deep link can carry after its route and tab: `route/tab?key=value&key=value`.
//!
//! A selection only ever opens UI (a detail, an editor, a dialog) or highlights a row; it never
//! confirms or runs anything. The screen that owns a key resolves it once its data has loaded,
//! so the shell keeps the selection pending and offers it to the screen after every message
//! until the screen reports it done.

use std::time::{Duration, Instant};

use iced::Task;

use crate::features::Route;

/// How long a selection waits for its data before it is dropped.
const PATIENCE: Duration = Duration::from_secs(90);

/// The keys each screen understands. A key outside the list is ignored with a log line.
pub fn known_keys(route: Route) -> &'static [&'static str] {
    match route {
        Route::Overview => &["fix"],
        Route::Resources => &["select"],
        Route::Installs => &["open", "package"],
        Route::Network => &["scope"],
        Route::Reachability => &["open", "target", "hop"],
        Route::Alerts => &["edit"],
        Route::Events => &["open", "search", "expand"],
        Route::Settings => &["focus"],
        Route::Widgets | Route::About => &[],
    }
}

/// Ordered `key=value` pairs of one deep link; keys are lowercase, values percent-decoded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pairs: Vec<(String, String)>,
}

impl Selection {
    pub const fn none() -> Self {
        Self { pairs: Vec::new() }
    }

    fn from_pairs(pairs: Vec<(String, String)>) -> Self {
        Self { pairs }
    }

    fn parse_pairs(query: &str) -> Vec<(String, String)> {
        query
            .split('&')
            .filter(|pair| !pair.trim().is_empty())
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                (decode(key).trim().to_ascii_lowercase(), decode(value))
            })
            .filter(|(key, _)| !key.is_empty())
            .collect()
    }

    /// Parses `key=value&key=value`; a pair without a value keeps an empty one.
    pub fn parse(query: &str) -> Self {
        Self::from_pairs(Self::parse_pairs(query))
    }

    /// Like [`Selection::parse`], keeping only the keys `route` understands and logging the
    /// others.
    pub fn parse_for(route: Route, query: &str) -> Self {
        let known = known_keys(route);
        let mut pairs = Self::parse_pairs(query);
        pairs.retain(|(key, _)| {
            let keep = known.contains(&key.as_str());
            if !keep {
                tracing::info!(key = %key, ?route, "ignoring an unknown deep link selector");
            }
            keep
        });
        Self::from_pairs(pairs)
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    /// The value of `key`, trimmed; the first one when the key repeats.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.trim())
    }

    /// Whether `key` asks for the first row (`first`).
    pub fn wants_first(&self, key: &str) -> bool {
        self.get(key)
            .is_some_and(|value| value.eq_ignore_ascii_case("first"))
    }

    /// The text that [`Selection::parse`] reads back.
    pub fn encode(&self) -> String {
        self.pairs
            .iter()
            .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
            .collect::<Vec<_>>()
            .join("&")
    }
}

/// Whether `name` is the wanted name: an exact match ignoring case wins over a prefix.
pub fn name_matches(name: &str, wanted: &str) -> bool {
    name.trim().eq_ignore_ascii_case(wanted.trim())
}

/// The first of `names` equal to `wanted`, else the first starting with it, ignoring case.
pub fn position_of_name<'a>(
    names: impl Iterator<Item = &'a str> + Clone,
    wanted: &str,
) -> Option<usize> {
    let lower = wanted.trim().to_lowercase();
    names
        .clone()
        .position(|name| name_matches(name, wanted))
        .or_else(|| {
            names
                .into_iter()
                .position(|n| n.to_lowercase().starts_with(&lower))
        })
}

/// What one attempt to apply a selection did.
pub struct Progress<M> {
    pub task: Task<M>,
    /// The selection is finished; otherwise it is offered again after the next message.
    pub done: bool,
}

impl<M: Send + 'static> Progress<M> {
    /// The data the selection needs has not arrived.
    pub fn waiting() -> Self {
        Self {
            task: Task::none(),
            done: false,
        }
    }

    /// Applied, or not applicable.
    pub fn done(task: Task<M>) -> Self {
        Self { task, done: true }
    }

    /// Partly applied: `task` runs now and the rest waits for data.
    pub fn step(task: Task<M>) -> Self {
        Self { task, done: false }
    }

    pub fn map<N: Send + 'static>(self, f: impl Fn(M) -> N + Send + 'static) -> Progress<N> {
        Progress {
            task: self.task.map(f),
            done: self.done,
        }
    }
}

/// A selection the shell is still trying to apply.
#[derive(Debug)]
pub struct Pending {
    pub route: Route,
    pub selection: Selection,
    /// Set once the route and tab were shown, so nothing is applied to the screen left behind.
    pub armed: bool,
    started: Instant,
}

impl Pending {
    pub fn new(route: Route, selection: Selection) -> Self {
        Self {
            route,
            selection,
            armed: false,
            started: Instant::now(),
        }
    }

    pub fn expired(&self) -> bool {
        self.started.elapsed() > PATIENCE
    }
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%' && i + 2 < bytes.len())
            .then(|| {
                text.get(i + 1..i + 3)
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            })
            .flatten();
        match escaped {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_parse_with_decoded_values_and_lowercase_keys() {
        let selection = Selection::parse("Open=first&edit=CPU%20stays%20high&flag");
        assert_eq!(selection.get("open"), Some("first"));
        assert_eq!(selection.get("edit"), Some("CPU stays high"));
        assert_eq!(selection.get("flag"), Some(""));
        assert_eq!(selection.get("missing"), None);
        assert!(selection.wants_first("open"));
    }

    #[test]
    fn a_raw_space_and_a_plus_survive() {
        let selection = Selection::parse("target=Branch office VPN&scope=a+b");
        assert_eq!(selection.get("target"), Some("Branch office VPN"));
        assert_eq!(selection.get("scope"), Some("a+b"));
    }

    #[test]
    fn a_truncated_or_invalid_escape_stays_literal() {
        assert_eq!(Selection::parse("a=100%").get("a"), Some("100%"));
        assert_eq!(Selection::parse("a=%zz").get("a"), Some("%zz"));
        assert_eq!(Selection::parse("a=%4").get("a"), Some("%4"));
    }

    #[test]
    fn encoding_round_trips_without_whitespace() {
        let selection = Selection::parse("target=Branch office VPN&edit=a&b%3Dc");
        let line = selection.encode();
        assert!(!line.contains(char::is_whitespace));
        assert_eq!(Selection::parse(&line), selection);
    }

    #[test]
    fn unknown_keys_are_dropped_per_route() {
        let selection = Selection::parse_for(Route::Events, "open=first&nope=1&edit=x");
        assert_eq!(selection.get("open"), Some("first"));
        assert_eq!(selection.get("nope"), None);
        assert_eq!(selection.get("edit"), None);
        assert!(Selection::parse_for(Route::Settings, "open=first").is_empty());
        let selection = Selection::parse_for(Route::Settings, "focus=disk-health&open=first");
        assert_eq!(selection.encode(), "focus=disk-health");
    }

    #[test]
    fn names_match_exactly_before_by_prefix() {
        let names = ["woodgrove-build.exe", "woodgrove"];
        assert_eq!(position_of_name(names.into_iter(), "WOODGROVE"), Some(1));
        assert_eq!(position_of_name(names.into_iter(), "woodgrove-b"), Some(0));
        assert_eq!(position_of_name(names.into_iter(), "other"), None);
    }
}
