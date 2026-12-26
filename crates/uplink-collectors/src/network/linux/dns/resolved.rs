//! systemd-resolved `io.systemd.Resolve.Monitor.SubscribeQueryResults`
//! varlink client. Root/agent only (resolved enforces this). The monitor
//! does not report the querying PID, so observations carry `pid: None`.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uplink_proto::query::UnixMs;

use super::wire::{address_rdata, base64_decode, clean_name, parse_resource_record};
use crate::error::SourceError;
use crate::network::common::{DnsObservation, DnsObserver};
use crate::network::linux::probe::RESOLVED_MONITOR_SOCKET;

/// NUL-terminated varlink call.
pub const SUBSCRIBE_REQUEST: &[u8] =
    b"{\"method\":\"io.systemd.Resolve.Monitor.SubscribeQueryResults\",\"parameters\":{},\"more\":true}\0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorMessage {
    /// First streamed reply (`{"parameters":{"ready":true}}`).
    Ready,
    Observation(DnsObservation),
    /// Failed lookups, non-address answers, unknown shapes.
    Ignored,
    /// Varlink error reply or malformed JSON.
    Error(String),
}

pub fn parse_monitor_message(text: &str, ts_unix_ms: UnixMs) -> MonitorMessage {
    let value: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(err) => return MonitorMessage::Error(format!("invalid varlink JSON: {err}")),
    };
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return MonitorMessage::Error(error.to_string());
    }
    let Some(params) = value.get("parameters") else {
        return MonitorMessage::Ignored;
    };
    if params.get("ready").and_then(Value::as_bool) == Some(true) {
        return MonitorMessage::Ready;
    }
    if params.get("state").and_then(Value::as_str) != Some("success") {
        return MonitorMessage::Ignored;
    }
    let mut query = params
        .get("question")
        .and_then(Value::as_array)
        .and_then(|q| q.first())
        .and_then(|q| q.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut answers = Vec::new();
    let mut ttl: Option<u32> = None;
    for answer in params
        .get("answer")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(rr) = answer.get("rr") else {
            continue;
        };
        let rtype = rr.pointer("/key/type").and_then(Value::as_u64).unwrap_or(0) as u16;
        let bytes: Vec<u8> = rr
            .get("address")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
            .collect();
        let Some(ip) = address_rdata(rtype, &bytes) else {
            continue;
        };
        answers.push(ip);
        if query.is_none() {
            query = rr
                .pointer("/key/name")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        let record_ttl = answer
            .get("raw")
            .and_then(Value::as_str)
            .and_then(base64_decode)
            .and_then(|wire| parse_resource_record(&wire))
            .map(|(_, _, ttl, _)| ttl);
        if let Some(record_ttl) = record_ttl {
            ttl = Some(ttl.map_or(record_ttl, |t| t.min(record_ttl)));
        }
    }
    match query.map(|query| clean_name(&query)) {
        Some(query) if !answers.is_empty() => MonitorMessage::Observation(DnsObservation {
            pid: None,
            query,
            answers,
            ttl_secs: ttl.unwrap_or(0),
            ts_unix_ms,
        }),
        _ => MonitorMessage::Ignored,
    }
}

async fn read_message<R: AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    if reader.read_until(0, &mut buf).await? == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&0) {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

pub struct ResolvedMonitorObserver {
    socket: PathBuf,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Default for ResolvedMonitorObserver {
    fn default() -> Self {
        Self::new(RESOLVED_MONITOR_SOCKET)
    }
}

impl ResolvedMonitorObserver {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            task: Mutex::new(None),
        }
    }
}

#[async_trait]
impl DnsObserver for ResolvedMonitorObserver {
    fn name(&self) -> &str {
        "network.dns.resolved"
    }

    async fn start(&self, observations: mpsc::Sender<DnsObservation>) -> Result<(), SourceError> {
        let mut stream = UnixStream::connect(&self.socket).await?;
        stream.write_all(SUBSCRIBE_REQUEST).await?;
        let mut reader = BufReader::new(stream);
        let first = tokio::time::timeout(Duration::from_secs(2), read_message(&mut reader))
            .await
            .map_err(|_| SourceError::Unavailable("resolved monitor did not answer".into()))??
            .ok_or_else(|| SourceError::Unavailable("resolved monitor closed".into()))?;
        match parse_monitor_message(&first, super::super::now_unix_ms()) {
            MonitorMessage::Error(err) => return Err(SourceError::Unavailable(err)),
            MonitorMessage::Observation(obs) => {
                let _ = observations.send(obs).await;
            }
            MonitorMessage::Ready | MonitorMessage::Ignored => {}
        }
        let task = tokio::spawn(async move {
            while let Ok(Some(text)) = read_message(&mut reader).await {
                match parse_monitor_message(&text, super::super::now_unix_ms()) {
                    MonitorMessage::Observation(obs) => {
                        if observations.send(obs).await.is_err() {
                            break;
                        }
                    }
                    MonitorMessage::Error(_) => break,
                    MonitorMessage::Ready | MonitorMessage::Ignored => {}
                }
            }
        });
        if let Ok(mut slot) = self.task.lock() {
            *slot = Some(task);
        }
        Ok(())
    }

    async fn stop(&self) -> Result<(), SourceError> {
        if let Some(task) = self.task.lock().ok().and_then(|mut t| t.take()) {
            task.abort();
        }
        Ok(())
    }
}
