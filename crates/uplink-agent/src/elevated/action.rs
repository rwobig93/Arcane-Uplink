//! `uplink-agent elevated-action`: validates one approved request inside the
//! elevated process, submits it to the agent as one `Act` with the helper's
//! own elevated token and exits. It performs nothing itself, opens no
//! listener and never writes or deletes the request file.

use std::time::Duration;

use async_trait::async_trait;
use uplink_proto::actions::{
    self, ActCommand, ActOrigin, ActRequest, ActionFailure, KillMode, Response,
};
use uplink_proto::client::ClientError;
use uplink_proto::elevated::{HelperExit, ACTION_SUBCOMMAND};

use super::audit::{AuditEntry, AuditSink};
use super::request::{load_action, HelperArgs, RequestError, RequestReader};
use crate::actions::ActionPolicy;
use uplink_osops::env::HostPathEnv;

/// Longest time the agent gets to accept the request; the process watchdog
/// ([`WATCHDOG`]) ends the helper shortly after.
pub const SUBMIT_LIMIT: Duration = Duration::from_secs(25);
/// Hard lifetime of the helper process.
pub const WATCHDOG: Duration = Duration::from_secs(30);
/// Longest SID string Windows produces, with headroom.
const MAX_SID_CHARS: usize = 184;

/// Sends one request to the agent.
#[async_trait]
pub trait AgentClient: Send + Sync {
    async fn submit(&self, request: ActRequest) -> Result<Response, ClientError>;
}

/// Why a decoded request was refused before submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Request(RequestError),
    /// The command is not one an elevated helper may submit.
    NotAllowed,
    /// The watch token or the declared SID is malformed.
    BadEnvelope,
    /// The limits or the safety policy refuse the request.
    Policy(ActionFailure),
}

impl Refusal {
    pub fn exit(&self) -> HelperExit {
        match self {
            Refusal::Request(err) => err.exit(),
            _ => HelperExit::Refused,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Refusal::Request(err) => err.label().into(),
            Refusal::NotAllowed => "not_allowed".into(),
            Refusal::BadEnvelope => "bad_envelope".into(),
            Refusal::Policy(failure) => format!("policy {:?}", failure.code),
        }
    }
}

impl From<RequestError> for Refusal {
    fn from(err: RequestError) -> Self {
        Refusal::Request(err)
    }
}

/// The commands an elevated helper may submit: the Windows `Act` surface.
/// Exhaustive, so a new command does not compile here until someone decides.
pub fn allowed(command: &ActCommand) -> bool {
    match command {
        ActCommand::KillProcess(kill) => match kill.mode {
            KillMode::Force => true,
            KillMode::Graceful => false,
        },
        ActCommand::ControlService(_)
        | ActCommand::DeletePaths(_)
        | ActCommand::FindLockHolders(_)
        | ActCommand::ForceDelete(_)
        | ActCommand::MeasureTree(_) => true,
        ActCommand::ListDeletedOpenFiles => false,
    }
}

/// `S-1-` followed by decimal parts, as `ConvertSidToStringSidW` writes it.
pub fn is_sid(value: &str) -> bool {
    value.len() <= MAX_SID_CHARS
        && value.strip_prefix("S-1-").is_some_and(|rest| {
            rest.split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// One run of the helper with every outside dependency injected.
pub struct ActionHelper<'a> {
    pub elevated: bool,
    /// SID of the account the helper runs as, for the audit line.
    pub account: Option<String>,
    pub now_ms: i64,
    pub reader: &'a dyn RequestReader,
    pub policy: &'a ActionPolicy,
    pub client: &'a dyn AgentClient,
    pub audit: &'a dyn AuditSink,
    pub submit_limit: Duration,
}

impl ActionHelper<'_> {
    /// Runs every check, submits at most one request and writes one audit
    /// line whatever the outcome.
    pub async fn run(&self, args: &[String]) -> HelperExit {
        let mut entry = AuditEntry {
            subcommand: ACTION_SUBCOMMAND.into(),
            elevated_account: self.account.clone(),
            ..AuditEntry::default()
        };
        let exit = match self.validate(args, &mut entry) {
            Ok(request) => {
                let exit = self.submit(request, &mut entry).await;
                entry.outcome = exit.label().into();
                exit
            }
            Err(HelperOutcome::NotElevated) => {
                entry.outcome = HelperExit::NotElevated.label().into();
                HelperExit::NotElevated
            }
            Err(HelperOutcome::Refused(refusal)) => {
                let exit = refusal.exit();
                entry.outcome = format!("{} {}", exit.label(), refusal.label());
                exit
            }
        };
        entry.exit_code = exit.code();
        self.audit.append(&entry);
        exit
    }

    fn validate(
        &self,
        args: &[String],
        entry: &mut AuditEntry,
    ) -> Result<ActRequest, HelperOutcome> {
        if !self.elevated {
            return Err(HelperOutcome::NotElevated);
        }
        let args = HelperArgs::parse(args).map_err(Refusal::from)?;
        let envelope = load_action(&args, self.reader, self.now_ms).map_err(Refusal::from)?;
        let command = envelope.body.command;
        entry.command_kind = Some(format!("{:?}", command.kind()));
        entry.targets = Some(command.target_count());
        let sid = envelope.requested_by.sid;
        if !is_sid(&sid) || !envelope.body.watch.is_well_formed() {
            return Err(Refusal::BadEnvelope.into());
        }
        entry.requested_by = Some(sid.clone());
        if !allowed(&command) {
            return Err(Refusal::NotAllowed.into());
        }
        self.policy
            .with_current_profile(HostPathEnv::profile_of_sid(&sid))
            .check_request(&command)
            .map_err(Refusal::Policy)?;
        Ok(ActRequest {
            command,
            watch: Some(envelope.body.watch),
            origin: ActOrigin::UacHelper {
                requested_by: Some(sid),
            },
        })
    }

    async fn submit(&self, request: ActRequest, entry: &mut AuditEntry) -> HelperExit {
        let answer = tokio::time::timeout(self.submit_limit, self.client.submit(request)).await;
        match answer {
            Ok(Ok(Response::Job(job))) => {
                entry.job_id = Some(job.id.to_string());
                HelperExit::Submitted
            }
            Ok(Ok(_)) => HelperExit::Failed,
            Ok(Err(ClientError::Remote(_))) => HelperExit::ServiceRefused,
            Ok(Err(
                ClientError::Io(_)
                | ClientError::Handshake(_)
                | ClientError::Disconnected
                | ClientError::OutcomeUnknown
                | ClientError::NotConnected,
            )) => HelperExit::ServiceUnreachable,
            Ok(Err(_)) | Err(_) => HelperExit::Failed,
        }
    }
}

enum HelperOutcome {
    NotElevated,
    Refused(Refusal),
}

impl From<Refusal> for HelperOutcome {
    fn from(refusal: Refusal) -> Self {
        HelperOutcome::Refused(refusal)
    }
}

/// The default endpoint of this build, so a development helper reaches only a
/// development agent. The server is trusted only when it runs as SYSTEM or an
/// administrator, and the endpoint override a development app honours is never
/// used.
pub struct PipeAgentClient;

#[async_trait]
impl AgentClient for PipeAgentClient {
    async fn submit(&self, request: ActRequest) -> Result<Response, ClientError> {
        use uplink_proto::client::{Connection, ConnectionConfig};
        use uplink_proto::transport::{
            Endpoint, PlatformTransport, ServerTrust, Transport, TransportOptions,
        };

        let transport = PlatformTransport::new(TransportOptions {
            server_trust: ServerTrust::Privileged,
            unix_socket_group: None,
        });
        let stream = transport.connect(&Endpoint::platform_default()).await?;
        let config = ConnectionConfig {
            client_name: "uplink-elevated-action".into(),
            ..ConnectionConfig::default()
        };
        let connection = Connection::establish(stream, &config).await?;
        connection.request(&actions::Command::Act(request)).await
    }
}

#[cfg(test)]
mod tests;
