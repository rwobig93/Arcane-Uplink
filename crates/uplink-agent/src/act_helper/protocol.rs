//! The wire protocol between the agent and the root action helper:
//! newline-delimited JSON over one accepted connection of
//! `/run/arcane-uplink-act.sock`.
//!
//! - agent -> helper: exactly one [`HelperRequest`] line, then any number of
//!   [`AgentControl::Cancel`] lines. EOF from the agent also cancels.
//! - helper -> agent: zero or more [`HelperReply::Progress`] lines (at most
//!   one per [`PROGRESS_INTERVAL`]) and then exactly one
//!   [`HelperReply::Done`].
//!
//! Every line is read through [`LineReader`] with a hard byte cap, so
//! neither side buffers more than it expects.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use uplink_proto::actions::{ActCommand, ActionFailure, JobId, JobProgress, JobResult};

/// The only protocol version this build speaks.
pub const PROTOCOL_VERSION: u32 = 1;
/// Where systemd listens for the agent (`arcane-uplink-act.socket`).
pub const SOCKET_PATH: &str = "/run/arcane-uplink-act.sock";
/// Largest request line the helper reads.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Largest control line the helper reads after the request.
pub const MAX_CONTROL_BYTES: usize = 64;
/// Largest reply line the agent reads (a measured tree or a holder list).
pub const MAX_REPLY_BYTES: usize = 16 * 1024 * 1024;
/// Progress lines are sent at most this often.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// The process an action is authorised for: the app that asked the agent,
/// as the agent saw it on its own socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subject {
    pub pid: u32,
    /// `/proc/<pid>/stat` field 22, clock ticks after boot.
    pub start_time: u64,
    pub uid: u32,
}

/// The one request of a connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelperRequest {
    pub version: u32,
    /// Correlates the agent's log with the helper's journal line.
    pub job_id: JobId,
    pub subject: Subject,
    pub command: ActCommand,
}

/// Lines the agent may send after the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentControl {
    Cancel,
}

/// Lines the helper sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum HelperReply {
    Progress(JobProgress),
    Done(Result<JobResult, ActionFailure>),
}

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("the line is longer than {0} bytes")]
    TooLong(usize),
    #[error("the connection closed")]
    Closed,
    #[error("the line is not valid: {0}")]
    Malformed(String),
    #[error("protocol version {0} is not supported")]
    Version(u32),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// Reads newline-terminated lines without ever buffering more than the cap.
/// Cancel safe: a read dropped mid-line resumes that line on the next call.
pub struct LineReader<R> {
    inner: R,
    line: Vec<u8>,
    /// `line` holds a whole line that was already returned.
    complete: bool,
}

impl<R: AsyncBufRead + Unpin> LineReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            line: Vec::new(),
            complete: false,
        }
    }

    /// The next line without its newline; `Closed` at EOF, even after a
    /// partial line, because a line only counts once it is terminated.
    pub async fn read_line(&mut self, max: usize) -> Result<&[u8], ProtocolError> {
        if self.complete {
            self.line.clear();
            self.complete = false;
        }
        loop {
            let available = self.inner.fill_buf().await?;
            if available.is_empty() {
                return Err(ProtocolError::Closed);
            }
            let (chunk, done) = match available.iter().position(|b| *b == b'\n') {
                Some(end) => (&available[..end], Some(end + 1)),
                None => (available, None),
            };
            if self.line.len() + chunk.len() > max {
                return Err(ProtocolError::TooLong(max));
            }
            self.line.extend_from_slice(chunk);
            let used = done.unwrap_or(available.len());
            self.inner.consume(used);
            if done.is_some() {
                self.complete = true;
                return Ok(&self.line);
            }
        }
    }

    /// The next line decoded as `T`.
    pub async fn read_json<T: serde::de::DeserializeOwned>(
        &mut self,
        max: usize,
    ) -> Result<T, ProtocolError> {
        let line = self.read_line(max).await?;
        serde_json::from_slice(line).map_err(|err| ProtocolError::Malformed(err.to_string()))
    }

    /// The request line, refused when it is too long, has unknown fields or
    /// names another protocol version.
    pub async fn read_request(&mut self) -> Result<HelperRequest, ProtocolError> {
        let request: HelperRequest = self.read_json(MAX_REQUEST_BYTES).await?;
        if request.version != PROTOCOL_VERSION {
            return Err(ProtocolError::Version(request.version));
        }
        Ok(request)
    }
}

/// Writes one JSON value as one line and flushes it.
pub async fn write_line<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;
    use uplink_proto::actions::{
        ActionErrorCode, DeletePaths, LockHolderReport, MeasureTree, ProcessStart, ProcessTarget,
    };

    fn request() -> HelperRequest {
        HelperRequest {
            version: PROTOCOL_VERSION,
            job_id: JobId::generate(),
            subject: Subject {
                pid: 4242,
                start_time: 987_654,
                uid: 1000,
            },
            command: ActCommand::DeletePaths(DeletePaths {
                paths: vec!["/home/alice/big.iso".into()],
                acknowledge_warning: false,
            }),
        }
    }

    fn reader(bytes: Vec<u8>) -> LineReader<BufReader<std::io::Cursor<Vec<u8>>>> {
        LineReader::new(BufReader::new(std::io::Cursor::new(bytes)))
    }

    fn line_of<T: Serialize>(value: &T) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(value).unwrap();
        bytes.push(b'\n');
        bytes
    }

    #[tokio::test]
    async fn a_request_round_trips() {
        let sent = request();
        let mut lines = reader(line_of(&sent));
        assert_eq!(lines.read_request().await.unwrap(), sent);
        assert!(matches!(
            lines.read_request().await,
            Err(ProtocolError::Closed)
        ));
    }

    #[tokio::test]
    async fn replies_and_control_round_trip() {
        let replies = vec![
            HelperReply::Progress(JobProgress {
                items_done: 3,
                items_total: Some(9),
                bytes_done: 4096,
                current: Some("/home/alice/a".into()),
            }),
            HelperReply::Done(Ok(JobResult::LockHolders(LockHolderReport {
                holders: Vec::new(),
                limits: vec!["One limit.".into()],
                truncated: true,
            }))),
            HelperReply::Done(Err(ActionFailure::new(ActionErrorCode::Protected, "No."))),
        ];
        let mut bytes = Vec::new();
        for reply in &replies {
            bytes.extend(line_of(reply));
        }
        bytes.extend(line_of(&AgentControl::Cancel));
        let mut lines = reader(bytes);
        for reply in &replies {
            let read: HelperReply = lines.read_json(MAX_REPLY_BYTES).await.unwrap();
            assert_eq!(&read, reply);
        }
        let control: AgentControl = lines.read_json(MAX_CONTROL_BYTES).await.unwrap();
        assert_eq!(control, AgentControl::Cancel);
    }

    #[tokio::test]
    async fn an_oversize_request_is_refused_without_buffering_it() {
        let mut huge = request();
        huge.command = ActCommand::DeletePaths(DeletePaths {
            paths: vec!["/tmp/x".repeat(MAX_REQUEST_BYTES)],
            acknowledge_warning: false,
        });
        let mut lines = reader(line_of(&huge));
        assert!(matches!(
            lines.read_request().await,
            Err(ProtocolError::TooLong(MAX_REQUEST_BYTES))
        ));
    }

    #[tokio::test]
    async fn unknown_fields_are_refused() {
        let mut value = serde_json::to_value(request()).unwrap();
        value["extra"] = serde_json::json!(true);
        let mut lines = reader(line_of(&value));
        assert!(matches!(
            lines.read_request().await,
            Err(ProtocolError::Malformed(_))
        ));

        let mut value = serde_json::to_value(request()).unwrap();
        value["subject"]["gid"] = serde_json::json!(0);
        let mut lines = reader(line_of(&value));
        assert!(matches!(
            lines.read_request().await,
            Err(ProtocolError::Malformed(_))
        ));
    }

    #[tokio::test]
    async fn another_version_is_refused() {
        let mut other = request();
        other.version = 2;
        let mut lines = reader(line_of(&other));
        assert!(matches!(
            lines.read_request().await,
            Err(ProtocolError::Version(2))
        ));
    }

    #[tokio::test]
    async fn a_second_request_is_not_a_control_line() {
        let mut bytes = line_of(&request());
        bytes.extend(line_of(&request()));
        let mut lines = reader(bytes);
        lines.read_request().await.unwrap();
        // The helper reads every later line as control; a request there is
        // either too long for a control line or not a control value.
        let second = lines.read_json::<AgentControl>(MAX_CONTROL_BYTES).await;
        assert!(matches!(
            second,
            Err(ProtocolError::TooLong(_) | ProtocolError::Malformed(_))
        ));
    }

    #[tokio::test]
    async fn an_unterminated_line_counts_as_closed() {
        let mut lines = reader(b"\"Cancel\"".to_vec());
        assert!(matches!(
            lines.read_json::<AgentControl>(MAX_CONTROL_BYTES).await,
            Err(ProtocolError::Closed)
        ));
    }

    #[test]
    fn every_command_shape_serialises_as_one_line() {
        let measure = ActCommand::MeasureTree(MeasureTree {
            path: "/var/lib".into(),
            depth: 2,
            top_files: 20,
        });
        let target = ProcessTarget {
            pid: 7,
            start: ProcessStart::NativeTicks(5),
            name: "a\nb".into(),
            exe_path: None,
        };
        let kill = ActCommand::KillProcess(uplink_proto::actions::KillProcess {
            target,
            mode: uplink_proto::actions::KillMode::Graceful,
            acknowledge_warning: false,
        });
        for command in [measure, kill, ActCommand::ListDeletedOpenFiles] {
            let line = serde_json::to_vec(&HelperRequest {
                command,
                ..request()
            })
            .unwrap();
            assert!(!line.contains(&b'\n'));
        }
    }
}
