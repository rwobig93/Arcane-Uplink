//! snap backend: talks to snapd's REST API over the `/run/snapd.socket` Unix
//! domain socket - `GET /v2/snaps` for inventory, `GET /v2/changes` for
//! install/refresh/remove events. The HTTP-over-Unix-socket transport is
//! hand-rolled with `tokio::net::UnixStream` (snapd's API surface used here
//! is small enough that pulling in a full HTTP client + Unix-socket
//! connector crate isn't worth the dependency weight); [`SnapClient`]
//! factors it out so parsing is unit-testable against fixture JSON without a
//! live snapd.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use uplink_proto::installs::{
    InstallEvent, InstallEventKind, PackageKey, PackageRecord, PackageSourceKind,
    SourceAvailability, SourceStatus, TimestampPrecision,
};
use uplink_proto::query::UnixMs;

use crate::error::SourceError;
use crate::installs::common::source::{ChangeStrategy, JournalBatch, PackageSource};
use crate::installs::common::PackageIdentity;

const DEFAULT_SOCKET_PATH: &str = "/run/snapd.socket";

/// A GET request against snapd's REST API, returning the decoded JSON body.
#[async_trait]
pub trait SnapClient: Send + Sync {
    async fn get(&self, path: &str) -> Result<Value, SourceError>;
}

pub struct UnixSocketSnapClient {
    socket_path: PathBuf,
}

impl UnixSocketSnapClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }
}

#[async_trait]
impl SnapClient for UnixSocketSnapClient {
    async fn get(&self, path: &str) -> Result<Value, SourceError> {
        let mut stream = UnixStream::connect(&self.socket_path)
            .await
            .map_err(SourceError::from)?;
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAccept: application/json\r\n\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(SourceError::from)?;
        let mut buf = Vec::new();
        stream
            .read_to_end(&mut buf)
            .await
            .map_err(SourceError::from)?;
        parse_http_response(&buf)
    }
}

fn parse_http_response(buf: &[u8]) -> Result<Value, SourceError> {
    let text = String::from_utf8_lossy(buf);
    let (headers, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| SourceError::Parse("malformed snapd HTTP response".into()))?;
    let body = if headers
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)
    } else {
        body.to_string()
    };
    serde_json::from_str(&body).map_err(|err| SourceError::Parse(err.to_string()))
}

/// Minimal HTTP chunked-transfer decoder (snapd is a local daemon, not a
/// hostile server, so this only needs to handle well-formed chunks).
fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size_line, tail)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size_line.trim(), 16) else {
            break;
        };
        if size == 0 || tail.len() < size {
            break;
        }
        out.push_str(&tail[..size]);
        rest = tail[size..].trim_start_matches("\r\n");
    }
    out
}

pub struct SnapSource {
    client: Arc<dyn SnapClient>,
    socket_path: PathBuf,
}

impl SnapSource {
    pub fn new() -> Self {
        let socket_path = PathBuf::from(DEFAULT_SOCKET_PATH);
        Self::with_client(
            Arc::new(UnixSocketSnapClient::new(socket_path.clone())),
            socket_path,
        )
    }

    pub fn with_client(client: Arc<dyn SnapClient>, socket_path: PathBuf) -> Self {
        Self {
            client,
            socket_path,
        }
    }
}

impl Default for SnapSource {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PackageSource for SnapSource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::Snap
    }

    fn detect(&self) -> SourceStatus {
        let available = self.socket_path.exists();
        SourceStatus {
            source: self.kind(),
            availability: if available {
                SourceAvailability::Available
            } else {
                SourceAvailability::Unavailable {
                    reason: format!(
                        "{} not present (snapd not installed/running)",
                        self.socket_path.display()
                    ),
                }
            },
            // snapd has no push notification channel we use here; the
            // engine must poll `read_journal` on a timer.
            live_changes: false,
        }
    }

    fn strategy(&self) -> ChangeStrategy {
        ChangeStrategy::Journal
    }

    async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
        let value = self.client.get("/v2/snaps").await?;
        Ok(parse_snap_list(&value))
    }

    async fn read_journal(&self, cursor: Option<&str>) -> Result<JournalBatch, SourceError> {
        let since: u64 = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
        let value = self.client.get("/v2/changes?select=all").await?;
        let (events, max_id) = parse_changes(&value, since);
        Ok(JournalBatch {
            events,
            cursor: Some(max_id.to_string()),
        })
    }
}

fn parse_snap_list(value: &Value) -> Vec<PackageRecord> {
    value
        .get("result")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|snap| {
            let name = snap.get("name")?.as_str()?;
            let kind = PackageSourceKind::Snap;
            let mut record = PackageRecord::new(PackageKey::source_name(&kind, name), name, kind);
            record.version = snap
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Some(revision) = snap.get("revision").and_then(Value::as_str) {
                record.extra.insert("revision".into(), revision.to_string());
            }
            if let Some(channel) = snap.get("channel").and_then(Value::as_str) {
                record.extra.insert("channel".into(), channel.to_string());
            }
            record.size_bytes = snap.get("installed-size").and_then(Value::as_u64);
            PackageIdentity::attach(&mut record);
            Some(record)
        })
        .collect()
}

fn parse_rfc3339_ms(raw: &str) -> Option<UnixMs> {
    let dt =
        time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339).ok()?;
    Some(dt.unix_timestamp() * 1000)
}

fn parse_changes(value: &Value, since: u64) -> (Vec<InstallEvent>, u64) {
    let mut max_id = since;
    let mut events = Vec::new();
    let changes = value
        .get("result")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for change in changes {
        let id: u64 = change
            .get("id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if id <= since {
            continue;
        }
        max_id = max_id.max(id);
        if change.get("status").and_then(Value::as_str) != Some("Done") {
            continue;
        }
        let event_kind = match change.get("kind").and_then(Value::as_str) {
            Some("install-snap") => InstallEventKind::Installed,
            Some("remove-snap") => InstallEventKind::Uninstalled,
            Some("refresh-snap") => InstallEventKind::Updated { from_version: None },
            _ => continue,
        };
        let ts_unix_ms = change
            .get("ready-time")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_ms)
            .unwrap_or(0);
        let names: Vec<String> = change
            .get("data")
            .and_then(|d| d.get("snap-names"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str().map(str::to_string))
            .collect();
        for name in names {
            let source_kind = PackageSourceKind::Snap;
            let mut record = PackageRecord::new(
                PackageKey::source_name(&source_kind, &name),
                &name,
                source_kind.clone(),
            );
            PackageIdentity::attach(&mut record);
            events.push(InstallEvent {
                package: record,
                kind: event_kind.clone(),
                ts_unix_ms,
                precision: TimestampPrecision::Exact,
                detected_by: source_kind,
            });
        }
    }
    (events, max_id)
}

#[cfg(test)]
struct FixedSnapClient {
    responses: std::collections::HashMap<String, Value>,
}

#[cfg(test)]
impl FixedSnapClient {
    fn new() -> Self {
        Self {
            responses: std::collections::HashMap::new(),
        }
    }

    fn with(mut self, path: &str, value: Value) -> Self {
        self.responses.insert(path.to_string(), value);
        self
    }
}

#[cfg(test)]
#[async_trait]
impl SnapClient for FixedSnapClient {
    async fn get(&self, path: &str) -> Result<Value, SourceError> {
        self.responses
            .get(path)
            .cloned()
            .ok_or_else(|| SourceError::Unavailable(format!("no fixture for {path}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(name: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/installs/linux/snap")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn parses_snap_list_inventory() {
        let records = parse_snap_list(&fixture("snaps.json"));
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].name, "vlc");
        assert_eq!(records[0].version.as_deref(), Some("3.0.18"));
        assert_eq!(records[0].extra["revision"], "3078");
        assert_eq!(records[0].size_bytes, Some(339_791_872));
        assert_eq!(records[1].size_bytes, None);
    }

    #[test]
    fn parses_done_changes_and_skips_in_progress() {
        let (events, max_id) = parse_changes(&fixture("changes.json"), 0);
        assert_eq!(max_id, 73);
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].package.name, "vlc");
        assert_eq!(events[0].kind, InstallEventKind::Installed);
        assert_eq!(events[1].package.name, "core22");
        assert_eq!(
            events[1].kind,
            InstallEventKind::Updated { from_version: None }
        );
        assert_eq!(events[2].package.name, "htop");
        assert_eq!(events[2].kind, InstallEventKind::Uninstalled);
    }

    #[tokio::test]
    async fn cursor_survives_a_simulated_restart_without_replay() {
        let client = Arc::new(
            FixedSnapClient::new().with("/v2/changes?select=all", fixture("changes.json")),
        );
        let source = SnapSource::with_client(client, PathBuf::from("/dev/null"));
        let first = source.read_journal(None).await.unwrap();
        assert_eq!(first.events.len(), 3);
        let cursor = first.cursor.unwrap();
        assert_eq!(cursor, "73");
        let second = source.read_journal(Some(&cursor)).await.unwrap();
        assert!(second.events.is_empty());
    }

    #[test]
    fn dechunks_chunked_http_bodies() {
        let chunked = "5\r\nhello\r\n0\r\n\r\n";
        assert_eq!(dechunk(chunked), "hello");
    }
}
