//! `actions` pillar: privileged entity actions (end a process, control a
//! service, delete paths, find lock holders, force delete, measure folders
//! the caller cannot read, list deleted-but-open files).
//!
//! The only pillar with an `Act` namespace. The agent runs each `Act`
//! request as a job owned by the caller; long jobs are followed with
//! [`ReadCommand::Job`]. A [`WatchToken`] lets a process other than the
//! submitter (the unelevated app behind a per-action UAC helper) follow and
//! cancel the one job submitted with it, never start one.
//!
//! Append-only after its first release: new variants and fields go at the
//! end, every optional field carries `#[serde(default)]`.

use std::fmt;
use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};
use uplink_core::entity_policy::ServiceOp;
use uplink_core::tier::PermissionTier;

use crate::pillar::{NoTopic, PillarCommand};
use crate::query::UnixMs;

pub const PILLAR: &str = "actions";

/// Most paths one delete, lock-holder query or force delete names.
pub const MAX_PATHS: usize = 256;
/// Most processes one force delete may end.
pub const MAX_TERMINATE: usize = 64;
/// Most services one force delete may stop.
pub const MAX_STOP_SERVICES: usize = 64;
/// Most nodes a [`MeasuredTree`] carries; deeper or wider trees are cut and
/// flagged [`MeasuredTree::truncated`].
pub const MAX_MEASURE_NODES: usize = 5000;
/// Most per-path failures one report carries.
pub const MAX_FAILURES: usize = 100;
/// Longest path in bytes.
pub const MAX_PATH_BYTES: usize = crate::events::limits::MAX_PATH_BYTES;
/// Longest process or service name in bytes.
pub const MAX_NAME_BYTES: usize = 512;
/// Accepted [`MeasureTree::depth`].
pub const MEASURE_DEPTH: RangeInclusive<u8> = 1..=3;
/// Largest [`MeasureTree::top_files`].
pub const MAX_TOP_FILES: u16 = 200;
/// Hex characters in a [`JobId`] or [`WatchToken`].
pub const ID_HEX_LEN: usize = 32;

/// All `actions` commands, namespaced by permission tier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Read(ReadCommand),
    Configure(ConfigureCommand),
    Act(ActRequest),
}

impl Command {
    /// The class of an `Act` command; `None` for reads and configure commands.
    pub fn act_class(&self) -> Option<ActClass> {
        match self {
            Command::Act(request) => Some(request.command.class()),
            Command::Read(_) | Command::Configure(_) => None,
        }
    }
}

impl PillarCommand for Command {
    const PILLAR: &'static str = PILLAR;
    type Response = Response;

    fn tier(&self) -> PermissionTier {
        match self {
            Command::Read(_) => PermissionTier::Read,
            Command::Configure(_) => PermissionTier::Configure,
            Command::Act(_) => PermissionTier::Act,
        }
    }
}

/// The pillar pushes no events.
pub type Topic = NoTopic;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadCommand {
    /// What this agent can do ([`Response::Capabilities`]).
    Capabilities,
    /// One of the caller's own jobs ([`Response::Job`]).
    Job { id: JobId },
    /// The job submitted with `token`, by any caller
    /// ([`Response::WatchedJob`]); `None` when nothing was submitted with it
    /// yet or the job has expired.
    WatchedJob { token: WatchToken },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigureCommand {
    /// Cancels one of the caller's own running jobs ([`Response::Ack`]).
    CancelJob { id: JobId },
    /// Cancels the job submitted with `token` ([`Response::Ack`]).
    CancelWatchedJob { token: WatchToken },
}

/// One privileged action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActRequest {
    pub command: ActCommand,
    /// Lets another caller follow and cancel this job; see [`WatchToken`].
    #[serde(default)]
    pub watch: Option<WatchToken>,
    /// Who says they submitted it. Recorded in the audit only, never used to
    /// authorise.
    #[serde(default)]
    pub origin: ActOrigin,
}

impl ActRequest {
    pub fn direct(command: ActCommand) -> Self {
        Self {
            command,
            watch: None,
            origin: ActOrigin::Direct,
        }
    }
}

/// How an `Act` request reached the agent, as declared by the submitter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActOrigin {
    /// The app (or another client) sent it itself.
    #[default]
    Direct,
    /// The per-action UAC helper submitted it for the app. `requested_by` is
    /// the SID the app declared, unverified.
    UacHelper {
        #[serde(default)]
        requested_by: Option<String>,
    },
}

/// Whether an action changes the machine or only looks at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActClass {
    /// Lock holders, folder sizes, deleted-but-open files.
    Inspect,
    /// Everything that ends, stops, starts or deletes something.
    Change,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActCommand {
    KillProcess(KillProcess),
    ControlService(ServiceControl),
    /// Always permanent: nothing goes to the Recycle Bin or Trash.
    DeletePaths(DeletePaths),
    FindLockHolders(LockHolderQuery),
    ForceDelete(ForceDelete),
    MeasureTree(MeasureTree),
    /// Linux only.
    ListDeletedOpenFiles,
}

impl ActCommand {
    pub fn class(&self) -> ActClass {
        match self {
            ActCommand::FindLockHolders(_)
            | ActCommand::MeasureTree(_)
            | ActCommand::ListDeletedOpenFiles => ActClass::Inspect,
            ActCommand::KillProcess(_)
            | ActCommand::ControlService(_)
            | ActCommand::DeletePaths(_)
            | ActCommand::ForceDelete(_) => ActClass::Change,
        }
    }

    pub fn kind(&self) -> JobKind {
        match self {
            ActCommand::KillProcess(_) => JobKind::KillProcess,
            ActCommand::ControlService(_) => JobKind::ControlService,
            ActCommand::DeletePaths(_) => JobKind::DeletePaths,
            ActCommand::FindLockHolders(_) => JobKind::FindLockHolders,
            ActCommand::ForceDelete(_) => JobKind::ForceDelete,
            ActCommand::MeasureTree(_) => JobKind::MeasureTree,
            ActCommand::ListDeletedOpenFiles => JobKind::DeletedOpenFiles,
        }
    }

    /// Whether the user acknowledged a policy warning for this action.
    pub fn acknowledged_warning(&self) -> bool {
        match self {
            ActCommand::KillProcess(kill) => kill.acknowledge_warning,
            ActCommand::ControlService(control) => control.acknowledge_warning,
            ActCommand::DeletePaths(delete) => delete.acknowledge_warning,
            ActCommand::ForceDelete(force) => force.acknowledge_warning,
            ActCommand::FindLockHolders(_)
            | ActCommand::MeasureTree(_)
            | ActCommand::ListDeletedOpenFiles => false,
        }
    }

    /// Every path the command names.
    pub fn paths(&self) -> Vec<&str> {
        match self {
            ActCommand::DeletePaths(delete) => delete.paths.iter().map(String::as_str).collect(),
            ActCommand::FindLockHolders(query) => query.paths.iter().map(String::as_str).collect(),
            ActCommand::ForceDelete(force) => force.paths.iter().map(String::as_str).collect(),
            ActCommand::MeasureTree(measure) => vec![measure.path.as_str()],
            ActCommand::KillProcess(_)
            | ActCommand::ControlService(_)
            | ActCommand::ListDeletedOpenFiles => Vec::new(),
        }
    }

    /// Number of targets, for audit counts.
    pub fn target_count(&self) -> usize {
        match self {
            ActCommand::KillProcess(_) | ActCommand::ControlService(_) => 1,
            ActCommand::ForceDelete(force) => {
                force.paths.len() + force.terminate.len() + force.stop_services.len()
            }
            ActCommand::ListDeletedOpenFiles => 0,
            other => other.paths().len(),
        }
    }

    /// Shape and size limits every party checks before acting: the app before
    /// it sends, the UAC helper and the agent before they run anything.
    pub fn check_limits(&self) -> Result<(), ActionFailure> {
        let paths = |paths: &[String]| -> Result<(), ActionFailure> {
            if paths.is_empty() {
                return Err(ActionFailure::new(
                    ActionErrorCode::NotFound,
                    "No files or folders were chosen.",
                ));
            }
            if paths.len() > MAX_PATHS {
                return Err(ActionFailure::new(
                    ActionErrorCode::TooMany,
                    format!("Choose at most {MAX_PATHS} files or folders at a time."),
                ));
            }
            paths.iter().try_for_each(|path| check_path(path))
        };
        match self {
            ActCommand::KillProcess(kill) => check_process(&kill.target),
            ActCommand::ControlService(control) => check_name(&control.name),
            ActCommand::DeletePaths(delete) => paths(&delete.paths),
            ActCommand::FindLockHolders(query) => paths(&query.paths),
            ActCommand::ForceDelete(force) => {
                paths(&force.paths)?;
                if force.terminate.len() > MAX_TERMINATE {
                    return Err(ActionFailure::new(
                        ActionErrorCode::TooMany,
                        format!("Choose at most {MAX_TERMINATE} programs to end at a time."),
                    ));
                }
                if force.stop_services.len() > MAX_STOP_SERVICES {
                    return Err(ActionFailure::new(
                        ActionErrorCode::TooMany,
                        format!("Choose at most {MAX_STOP_SERVICES} services to stop at a time."),
                    ));
                }
                force.terminate.iter().try_for_each(check_process)?;
                force
                    .stop_services
                    .iter()
                    .try_for_each(|name| check_name(name))
            }
            ActCommand::MeasureTree(measure) => {
                check_path(&measure.path)?;
                if !MEASURE_DEPTH.contains(&measure.depth) || measure.top_files > MAX_TOP_FILES {
                    return Err(ActionFailure::new(
                        ActionErrorCode::TooMany,
                        "The folder size request is out of range.",
                    ));
                }
                Ok(())
            }
            ActCommand::ListDeletedOpenFiles => Ok(()),
        }
    }
}

fn check_path(path: &str) -> Result<(), ActionFailure> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES || path.contains('\0') {
        return Err(ActionFailure::new(
            ActionErrorCode::NotFound,
            "A file or folder path is empty or too long.",
        ));
    }
    Ok(())
}

fn check_name(name: &str) -> Result<(), ActionFailure> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES || name.contains('\0') {
        return Err(ActionFailure::new(
            ActionErrorCode::NotFound,
            "A program or service name is empty or too long.",
        ));
    }
    Ok(())
}

fn check_process(target: &ProcessTarget) -> Result<(), ActionFailure> {
    if target.name.len() > MAX_NAME_BYTES || target.name.contains('\0') {
        return Err(ActionFailure::new(
            ActionErrorCode::NotFound,
            "A program name is too long.",
        ));
    }
    match &target.exe_path {
        Some(path) => check_path(path),
        None => Ok(()),
    }
}

/// Generates a 32-character lowercase hex value from the OS CSPRNG.
fn random_hex() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn is_id_hex(value: &str) -> bool {
    value.len() == ID_HEX_LEN
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Identifies one job; random, so a job id cannot be guessed.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct JobId(pub String);

impl JobId {
    pub fn generate() -> Self {
        Self(random_hex())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JobId({})", self.0)
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A bearer capability to follow and cancel the one job submitted with it.
/// The app mints it from the OS CSPRNG; the agent keeps only its hash.
/// `Debug` never prints the value.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WatchToken(pub String);

impl WatchToken {
    pub fn generate() -> Self {
        Self(random_hex())
    }

    /// 32 lowercase hex characters.
    pub fn is_well_formed(&self) -> bool {
        is_id_hex(&self.0)
    }

    /// The value, named so every use reads as a deliberate disclosure.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for WatchToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WatchToken(<redacted>)")
    }
}

/// A process named by the caller. The executor opens the live process and
/// acts only when its start time still matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessTarget {
    pub pid: u32,
    pub start: ProcessStart,
    /// The name the caller saw, for messages and the audit.
    pub name: String,
    #[serde(default)]
    pub exe_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KillMode {
    /// Ask the process to exit (Linux `SIGTERM`); unsupported on Windows.
    Graceful,
    Force,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillProcess {
    pub target: ProcessTarget,
    pub mode: KillMode,
    #[serde(default)]
    pub acknowledge_warning: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceVerb {
    Stop,
    Start,
    Restart,
}

impl ServiceVerb {
    pub fn op(self) -> ServiceOp {
        match self {
            ServiceVerb::Stop => ServiceOp::Stop,
            ServiceVerb::Start => ServiceOp::Start,
            ServiceVerb::Restart => ServiceOp::Restart,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceControl {
    pub name: String,
    pub verb: ServiceVerb,
    /// Stop (or restart) services that depend on this one too.
    #[serde(default)]
    pub include_dependents: bool,
    #[serde(default)]
    pub acknowledge_warning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletePaths {
    /// UTF-8 absolute local paths, at most [`MAX_PATHS`].
    pub paths: Vec<String>,
    #[serde(default)]
    pub acknowledge_warning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockHolderQuery {
    pub paths: Vec<String>,
}

/// What a force delete does with items that are still held after the chosen
/// holders were ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForceDeleteFallback {
    /// Report them as failures.
    #[default]
    Report,
    /// Delete them at the next restart (Windows only).
    DeleteAtRestart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForceDelete {
    pub paths: Vec<String>,
    /// Holders to end first, at most [`MAX_TERMINATE`].
    #[serde(default)]
    pub terminate: Vec<ProcessTarget>,
    /// Services to stop first, at most [`MAX_STOP_SERVICES`].
    #[serde(default)]
    pub stop_services: Vec<String>,
    #[serde(default)]
    pub fallback: ForceDeleteFallback,
    #[serde(default)]
    pub acknowledge_warning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasureTree {
    pub path: String,
    /// Levels of children reported, within [`MEASURE_DEPTH`].
    pub depth: u8,
    /// Largest files reported, at most [`MAX_TOP_FILES`].
    pub top_files: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
pub enum Response {
    Capabilities(ActionCapabilities),
    Job(JobView),
    WatchedJob(Option<JobView>),
    Ack,
}

/// Whether one action can be performed here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Availability {
    Available,
    /// Never on this platform or build.
    Unsupported {
        reason: String,
    },
    /// Not right now (for example a helper is missing).
    Unavailable {
        reason: String,
    },
}

impl Availability {
    pub fn unsupported(reason: impl Into<String>) -> Self {
        Self::Unsupported {
            reason: reason.into(),
        }
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable {
            reason: reason.into(),
        }
    }

    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Available => None,
            Self::Unsupported { reason } | Self::Unavailable { reason } => Some(reason),
        }
    }
}

impl Default for Availability {
    fn default() -> Self {
        Self::unsupported("The Arcane Uplink service can't do this. Update it to use this.")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionCapabilities {
    pub kill_process: Availability,
    pub graceful_kill: Availability,
    pub control_service: Availability,
    pub delete_paths: Availability,
    pub find_lock_holders: Availability,
    pub force_delete: Availability,
    pub delete_at_restart: Availability,
    pub measure_tree: Availability,
    pub deleted_open_files: Availability,
}

impl ActionCapabilities {
    /// Every action marked `availability`.
    pub fn all(availability: Availability) -> Self {
        Self {
            kill_process: availability.clone(),
            graceful_kill: availability.clone(),
            control_service: availability.clone(),
            delete_paths: availability.clone(),
            find_lock_holders: availability.clone(),
            force_delete: availability.clone(),
            delete_at_restart: availability.clone(),
            measure_tree: availability.clone(),
            deleted_open_files: availability,
        }
    }

    /// The availability that decides whether `command` can run.
    pub fn for_command(&self, command: &ActCommand) -> &Availability {
        match command {
            ActCommand::KillProcess(kill) if kill.mode == KillMode::Graceful => {
                if self.graceful_kill.is_available() {
                    &self.kill_process
                } else {
                    &self.graceful_kill
                }
            }
            ActCommand::KillProcess(_) => &self.kill_process,
            ActCommand::ControlService(_) => &self.control_service,
            ActCommand::DeletePaths(_) => &self.delete_paths,
            ActCommand::FindLockHolders(_) => &self.find_lock_holders,
            ActCommand::ForceDelete(force)
                if force.fallback == ForceDeleteFallback::DeleteAtRestart
                    && !self.delete_at_restart.is_available() =>
            {
                &self.delete_at_restart
            }
            ActCommand::ForceDelete(_) => &self.force_delete,
            ActCommand::MeasureTree(_) => &self.measure_tree,
            ActCommand::ListDeletedOpenFiles => &self.deleted_open_files,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobView {
    pub id: JobId,
    pub kind: JobKind,
    pub state: JobState,
    #[serde(default)]
    pub progress: Option<JobProgress>,
    pub started_at_ms: UnixMs,
    #[serde(default)]
    pub finished_at_ms: Option<UnixMs>,
    /// How many items a cancelled delete had already removed. `None` for
    /// every other job and from an agent that does not count them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_items: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JobKind {
    KillProcess,
    ControlService,
    DeletePaths,
    FindLockHolders,
    ForceDelete,
    MeasureTree,
    DeletedOpenFiles,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobProgress {
    pub items_done: u64,
    pub items_total: Option<u64>,
    pub bytes_done: u64,
    /// What is being worked on, for display.
    pub current: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobState {
    Running,
    Succeeded(JobResult),
    Failed(ActionFailure),
    Cancelled,
}

impl JobState {
    pub fn is_finished(&self) -> bool {
        !matches!(self, JobState::Running)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobResult {
    Done,
    ServiceStates(Vec<ServiceState>),
    Deleted(DeleteReport),
    LockHolders(LockHolderReport),
    Measured(MeasuredTree),
    DeletedOpenFiles(Vec<DeletedOpenFile>),
    /// `items` counts what will be removed at the next restart (never
    /// deleted yet), `bytes` the space freed now by what could be deleted
    /// immediately, `failures` what could be neither.
    ScheduledAtRestart(DeleteReport),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteReport {
    pub items: u64,
    pub bytes: u64,
    /// At most [`MAX_FAILURES`].
    #[serde(default)]
    pub failures: Vec<PathFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathFailure {
    pub path: String,
    pub code: ActionErrorCode,
    pub message: String,
}

/// Why an action failed. `message` is written for the user and never
/// contains secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionFailure {
    pub code: ActionErrorCode,
    pub message: String,
    #[serde(default)]
    pub failures: Vec<PathFailure>,
    /// Running services that depend on the one being stopped.
    #[serde(default)]
    pub dependents: Vec<String>,
}

impl ActionFailure {
    pub fn new(code: ActionErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            failures: Vec::new(),
            dependents: Vec::new(),
        }
    }
}

impl fmt::Display for ActionFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActionErrorCode {
    /// The safety policy refuses this target.
    Protected,
    /// The policy warns; resend with `acknowledge_warning`.
    NeedsAcknowledgement,
    NotFound,
    /// The process or file is not the one the caller saw.
    TargetChanged,
    AccessDenied,
    InUse,
    DependentsRunning,
    CannotStop,
    Disabled,
    Timeout,
    TooMany,
    /// Too many jobs are running.
    Busy,
    Unsupported,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HolderKind {
    OpenFile,
    MappedImage,
    WorkingDirectory,
    Other,
}

/// Whether a lock holder may be ended, from the process policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HolderPolicy {
    Allowed,
    Warn { reason: String },
    Denied { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockHolder {
    pub process: ProcessTarget,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub services: Vec<String>,
    pub kind: HolderKind,
    /// Which of the queried paths it holds.
    pub paths: Vec<String>,
    pub policy: HolderPolicy,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockHolderReport {
    pub holders: Vec<LockHolder>,
    /// What the lookup could not see, one sentence each, shown verbatim.
    #[serde(default)]
    pub limits: Vec<String>,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceState {
    pub name: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuredTree {
    pub root: MeasuredNode,
    #[serde(default)]
    pub top_files: Vec<MeasuredFile>,
    /// Entries that could not be read even with the agent's rights.
    #[serde(default)]
    pub unreadable: u64,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuredNode {
    pub name: String,
    pub path: String,
    pub bytes: u64,
    #[serde(default)]
    pub files: u64,
    #[serde(default)]
    pub children: Vec<MeasuredNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuredFile {
    pub path: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletedOpenFile {
    pub path: String,
    pub bytes: u64,
    pub holder: ProcessTarget,
    pub fd: u32,
}

/// When a process started, with an explicit unit so a recycled PID can be told apart without
/// guessing how the number was measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProcessStart {
    /// Seconds since the Unix epoch, as the resource collectors report it.
    EpochSeconds(u64),
    /// Operating-system native ticks (Windows FILETIME), as the network collectors report it.
    NativeTicks(u64),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_is_part_of_the_value() {
        assert_ne!(ProcessStart::EpochSeconds(5), ProcessStart::NativeTicks(5));
        let json = serde_json::to_string(&ProcessStart::NativeTicks(7)).unwrap();
        assert_eq!(
            serde_json::from_str::<ProcessStart>(&json).unwrap(),
            ProcessStart::NativeTicks(7)
        );
    }

    use crate::codec::FrameCodec;

    fn target() -> ProcessTarget {
        ProcessTarget {
            pid: 42,
            start: ProcessStart::EpochSeconds(1_700_000_000),
            name: "notepad.exe".into(),
            exe_path: Some(r"C:\Windows\notepad.exe".into()),
        }
    }

    fn every_act_command() -> Vec<ActCommand> {
        vec![
            ActCommand::KillProcess(KillProcess {
                target: target(),
                mode: KillMode::Force,
                acknowledge_warning: false,
            }),
            ActCommand::ControlService(ServiceControl {
                name: "Spooler".into(),
                verb: ServiceVerb::Restart,
                include_dependents: true,
                acknowledge_warning: true,
            }),
            ActCommand::DeletePaths(DeletePaths {
                paths: vec![r"C:\Temp\a.txt".into()],
                acknowledge_warning: false,
            }),
            ActCommand::FindLockHolders(LockHolderQuery {
                paths: vec![r"C:\Temp\a.txt".into()],
            }),
            ActCommand::ForceDelete(ForceDelete {
                paths: vec![r"C:\Temp\a.txt".into()],
                terminate: vec![target()],
                stop_services: vec!["Spooler".into()],
                fallback: ForceDeleteFallback::DeleteAtRestart,
                acknowledge_warning: true,
            }),
            ActCommand::MeasureTree(MeasureTree {
                path: r"C:\Users".into(),
                depth: 2,
                top_files: 50,
            }),
            ActCommand::ListDeletedOpenFiles,
        ]
    }

    #[test]
    fn every_command_round_trips_through_message_pack() {
        let mut commands: Vec<Command> = every_act_command()
            .into_iter()
            .map(|command| {
                Command::Act(ActRequest {
                    command,
                    watch: Some(WatchToken::generate()),
                    origin: ActOrigin::UacHelper {
                        requested_by: Some("S-1-5-21-1-1001".into()),
                    },
                })
            })
            .collect();
        commands.extend([
            Command::Read(ReadCommand::Capabilities),
            Command::Read(ReadCommand::Job {
                id: JobId::generate(),
            }),
            Command::Read(ReadCommand::WatchedJob {
                token: WatchToken::generate(),
            }),
            Command::Configure(ConfigureCommand::CancelJob {
                id: JobId::generate(),
            }),
            Command::Configure(ConfigureCommand::CancelWatchedJob {
                token: WatchToken::generate(),
            }),
        ]);
        for command in commands {
            let bytes = FrameCodec::encode(&command).unwrap();
            assert_eq!(FrameCodec::decode::<Command>(&bytes).unwrap(), command);
        }
    }

    #[test]
    fn responses_round_trip_through_message_pack() {
        let job = JobView {
            id: JobId::generate(),
            kind: JobKind::ForceDelete,
            state: JobState::Failed(ActionFailure {
                code: ActionErrorCode::InUse,
                message: "Still in use.".into(),
                failures: vec![PathFailure {
                    path: "/tmp/a".into(),
                    code: ActionErrorCode::InUse,
                    message: "Busy.".into(),
                }],
                dependents: vec!["b".into()],
            }),
            progress: Some(JobProgress {
                items_done: 1,
                items_total: Some(2),
                bytes_done: 3,
                current: Some("a".into()),
            }),
            started_at_ms: 1,
            finished_at_ms: Some(2),
            deleted_items: None,
        };
        for response in [
            Response::Capabilities(ActionCapabilities::all(Availability::Available)),
            Response::Job(job.clone()),
            Response::WatchedJob(Some(job)),
            Response::WatchedJob(None),
            Response::Ack,
        ] {
            let bytes = FrameCodec::encode(&response).unwrap();
            assert_eq!(FrameCodec::decode::<Response>(&bytes).unwrap(), response);
        }
    }

    #[test]
    fn the_tier_follows_the_namespace() {
        for command in every_act_command() {
            assert_eq!(
                Command::Act(ActRequest::direct(command)).tier(),
                PermissionTier::Act
            );
        }
        assert_eq!(
            Command::Read(ReadCommand::Capabilities).tier(),
            PermissionTier::Read
        );
        assert_eq!(
            Command::Configure(ConfigureCommand::CancelJob {
                id: JobId::generate()
            })
            .tier(),
            PermissionTier::Configure
        );
        assert_eq!(Command::Read(ReadCommand::Capabilities).act_class(), None);
    }

    #[test]
    fn only_the_three_read_like_commands_are_inspect() {
        for command in every_act_command() {
            let expected = match command {
                ActCommand::FindLockHolders(_)
                | ActCommand::MeasureTree(_)
                | ActCommand::ListDeletedOpenFiles => ActClass::Inspect,
                ActCommand::KillProcess(_)
                | ActCommand::ControlService(_)
                | ActCommand::DeletePaths(_)
                | ActCommand::ForceDelete(_) => ActClass::Change,
            };
            assert_eq!(command.class(), expected, "{command:?}");
        }
    }

    #[test]
    fn watch_and_origin_default_when_absent() {
        #[derive(Serialize)]
        struct OldRequest {
            command: ActCommand,
        }
        let bytes = FrameCodec::encode(&OldRequest {
            command: ActCommand::ListDeletedOpenFiles,
        })
        .unwrap();
        let request: ActRequest = FrameCodec::decode(&bytes).unwrap();
        assert_eq!(request.watch, None);
        assert_eq!(request.origin, ActOrigin::Direct);
    }

    #[test]
    fn generated_ids_are_32_lowercase_hex_and_distinct() {
        let a = WatchToken::generate();
        let b = WatchToken::generate();
        assert!(a.is_well_formed() && b.is_well_formed());
        assert_ne!(a, b);
        assert!(is_id_hex(JobId::generate().as_str()));
        assert!(!WatchToken("ABCDEF0123456789abcdef0123456789".into()).is_well_formed());
        assert!(!WatchToken("abc".into()).is_well_formed());
    }

    #[test]
    fn watch_tokens_never_print() {
        let token = WatchToken::generate();
        let request = ActRequest {
            command: ActCommand::ListDeletedOpenFiles,
            watch: Some(token.clone()),
            origin: ActOrigin::Direct,
        };
        assert!(!format!("{request:?}").contains(token.expose()));
    }

    #[test]
    fn limits_are_enforced() {
        let delete = |count: usize| {
            ActCommand::DeletePaths(DeletePaths {
                paths: vec!["/tmp/a".into(); count],
                acknowledge_warning: false,
            })
        };
        assert!(delete(MAX_PATHS).check_limits().is_ok());
        assert_eq!(
            delete(MAX_PATHS + 1).check_limits().unwrap_err().code,
            ActionErrorCode::TooMany
        );
        assert!(delete(0).check_limits().is_err());
        let long = ActCommand::DeletePaths(DeletePaths {
            paths: vec!["a".repeat(MAX_PATH_BYTES + 1)],
            acknowledge_warning: false,
        });
        assert!(long.check_limits().is_err());
        let force = ActCommand::ForceDelete(ForceDelete {
            paths: vec!["/tmp/a".into()],
            terminate: vec![target(); MAX_TERMINATE + 1],
            stop_services: Vec::new(),
            fallback: ForceDeleteFallback::Report,
            acknowledge_warning: false,
        });
        assert_eq!(
            force.check_limits().unwrap_err().code,
            ActionErrorCode::TooMany
        );
        for (depth, top_files, ok) in [
            (1, 0, true),
            (3, 200, true),
            (0, 0, false),
            (4, 0, false),
            (2, 201, false),
        ] {
            let measure = ActCommand::MeasureTree(MeasureTree {
                path: "/home".into(),
                depth,
                top_files,
            });
            assert_eq!(measure.check_limits().is_ok(), ok, "{depth} {top_files}");
        }
    }

    #[test]
    fn capabilities_pick_the_deciding_entry() {
        let mut caps = ActionCapabilities::all(Availability::Available);
        caps.graceful_kill = Availability::unsupported("No.");
        let graceful = ActCommand::KillProcess(KillProcess {
            target: target(),
            mode: KillMode::Graceful,
            acknowledge_warning: false,
        });
        assert!(!caps.for_command(&graceful).is_available());
        let decoded: ActionCapabilities = FrameCodec::decode(
            &FrameCodec::encode(&std::collections::BTreeMap::<String, u8>::new()).unwrap(),
        )
        .unwrap();
        assert!(!decoded.kill_process.is_available());
    }
}
