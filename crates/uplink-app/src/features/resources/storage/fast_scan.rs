//! The NTFS fast scan: decides whether a volume's file table can be read
//! directly, reads it in this process when the app is already elevated or
//! through one administrator prompt per scan (`uplink-agent elevated-scan`),
//! and builds the same tree the walker does. Every failure ends in a
//! [`FallbackReason`] the Storage tab shows before it scans normally.
//!
//! Helper mode: the app creates a single-use inbound pipe first, writes the
//! request naming it, starts the helper, accepts exactly one client whose
//! process is the helper it started, and reads frames as untrusted input
//! (`uplink_osops::scan::ntfs::frame`). Results of an elevated scan list
//! every user's file names on the volume, so they are never saved.

use std::io::Read;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use uplink_osops::scan::ntfs::frame::{FrameReader, ScanFrame};
use uplink_osops::scan::ntfs::MftTreeBuilder;
use uplink_osops::scan::{
    BuildLimits, CancelToken, ScanOptions, ScanProgress, ScanReport, ScanSource, ScanTree,
};
use uplink_osops::volumes::{Volume, VolumeKind};
use uplink_proto::elevated::{ElevatedKind, HelperExit, RequestedBy, VolumeScanBody};

use crate::entity::plan::UacPolicy;
use crate::platform::elevated_request::{ElevatedActionError, ElevatedRequestFile};
use crate::platform::elevation::AdminAccess;

#[cfg(windows)]
mod pipe;
#[cfg(test)]
mod tests;

/// How long the helper gets to connect after the prompt was approved.
pub const CONNECT_LIMIT: Duration = Duration::from_secs(30);
/// How long the helper gets to exit after it sent everything.
pub const EXIT_LIMIT: Duration = Duration::from_secs(10);

/// Which prompt a helper scan costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanApproval {
    /// An administrator confirms.
    UacConsent,
    /// A standard user types an administrator's credentials.
    UacCredentials,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastScanMode {
    /// The app is elevated and reads the volume itself.
    InProcess,
    Helper {
        approval: ScanApproval,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastScanEligibility {
    Eligible {
        mode: FastScanMode,
    },
    /// `reason` is `None` where no fast scan is ever offered (Linux).
    NotEligible {
        reason: Option<String>,
    },
}

pub const NEEDS_NTFS: &str = "Fast scan needs an NTFS drive";
pub const INTERNAL_ONLY: &str = "Fast scan is only used for internal drives";
pub const UAC_REFUSES: &str = "Windows is set to refuse administrator requests from this account";

impl FastScanEligibility {
    /// Whether `volume` can be read directly, and how. The elevated helper
    /// re-checks the volume itself; USB drives that report as fixed are
    /// refused there.
    pub fn check(volume: &Volume, access: AdminAccess, uac: UacPolicy) -> Self {
        Self::check_facts(cfg!(windows), &volume.fs_type, volume.kind, access, uac)
    }

    /// [`Self::check`] on the facts it uses, so every host tests the table.
    pub fn check_facts(
        windows: bool,
        fs_type: &str,
        kind: VolumeKind,
        access: AdminAccess,
        uac: UacPolicy,
    ) -> Self {
        let not = |reason: &str| Self::NotEligible {
            reason: Some(reason.to_string()),
        };
        if !windows || access == AdminAccess::Unsupported {
            return Self::NotEligible { reason: None };
        }
        if !fs_type.eq_ignore_ascii_case("NTFS") {
            return not(NEEDS_NTFS);
        }
        if kind != VolumeKind::Fixed {
            return not(INTERNAL_ONLY);
        }
        let mode = match access {
            AdminAccess::Elevated => FastScanMode::InProcess,
            AdminAccess::Administrator => FastScanMode::Helper {
                approval: ScanApproval::UacConsent,
            },
            AdminAccess::Standard if uac.refuses_standard_user() => return not(UAC_REFUSES),
            AdminAccess::Standard => FastScanMode::Helper {
                approval: ScanApproval::UacCredentials,
            },
            AdminAccess::Unsupported => return Self::NotEligible { reason: None },
        };
        Self::Eligible { mode }
    }
}

/// Why a fast scan was not used; every message ends by saying the drive was
/// scanned normally, except a cancel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FallbackReason {
    NotEligible(String),
    ApprovalCancelled,
    /// The prompt could not be shown or the helper could not start.
    ApprovalUnavailable(String),
    /// A process other than the helper connected to the pipe.
    PipeHijacked,
    /// The helper never connected.
    NoAnswer,
    /// The helper sent bytes that failed the frame rules.
    Unreadable,
    /// The helper or the in-process reader could not read the drive.
    ReadFailed(String),
    /// The helper ended with an exit code other than success.
    HelperFailed(String),
    /// The user cancelled the scan; nothing falls back.
    Cancelled,
}

impl FallbackReason {
    pub fn message(&self) -> String {
        match self {
            Self::NotEligible(reason) | Self::ReadFailed(reason) => reason.clone(),
            Self::ApprovalCancelled => {
                "Administrator approval was cancelled. Scanned normally".into()
            }
            Self::ApprovalUnavailable(reason) => {
                format!("Administrator approval isn't available: {reason} Scanned normally")
            }
            Self::PipeHijacked => {
                "Another program tried to answer the scan. Scanned normally".into()
            }
            Self::NoAnswer => "The fast scan did not start in time. Scanned normally".into(),
            Self::Unreadable => uplink_osops::scan::ntfs::frame::UNREADABLE_REASON.into(),
            Self::HelperFailed(reason) => {
                format!("The fast scan failed: {reason} Scanned normally")
            }
            Self::Cancelled => "The scan was cancelled".into(),
        }
    }

    /// The reason for a helper's exit code; `failed` is the reason the
    /// helper sent before exiting, if any.
    pub fn from_exit(code: Option<u32>, failed: Option<String>) -> Self {
        let sent = |fallback: &str| failed.clone().unwrap_or_else(|| fallback.to_string());
        match code.and_then(HelperExit::from_code) {
            Some(HelperExit::ScanNotEligible) => {
                Self::NotEligible(sent("This drive can't be read directly. Scanned normally"))
            }
            Some(HelperExit::ScanPipeCheckFailed) => Self::HelperFailed(
                "the helper could not confirm it was talking to Arcane Uplink.".into(),
            ),
            Some(HelperExit::ScanReadFailed) => {
                Self::ReadFailed(sent("Reading the drive failed. Scanned normally"))
            }
            Some(HelperExit::Submitted) => Self::Unreadable,
            _ => match ElevatedActionError::from_exit_code(code) {
                Err(error) => Self::HelperFailed(error.to_string()),
                Ok(()) => Self::Unreadable,
            },
        }
    }
}

#[derive(Debug)]
pub enum FastScanEvent {
    /// The prompt is on screen.
    AwaitingApproval,
    Progress(ScanProgress),
    Finished(Box<Result<(ScanTree, ScanReport), FallbackReason>>),
}

/// The app's end of the single-use pipe.
pub trait ScanPipeServer: Send {
    fn name(&self) -> &str;
    /// Waits for the one client; `false` on timeout or cancel.
    fn accept(&mut self, limit: Duration, cancel: &CancelToken) -> bool;
    fn client_pid(&self) -> Option<u32>;
    /// The pipe's bytes; a read stops with an error soon after `cancel`.
    fn reader<'a>(&'a mut self, cancel: &'a CancelToken) -> Box<dyn Read + 'a>;
}

/// A helper that was approved and started.
pub trait StartedHelper: Send {
    fn pid(&self) -> Option<u32>;
    /// The exit code, waiting at most `limit`.
    fn wait(self: Box<Self>, limit: Duration) -> Option<u32>;
}

/// Shows the prompt and starts `uplink-agent elevated-scan`.
pub trait HelperStarter: Send + Sync {
    /// Blocks until the prompt is answered.
    fn start(
        &self,
        request: &ElevatedRequestFile,
    ) -> Result<Box<dyn StartedHelper>, ElevatedActionError>;
}

/// One helper scan with every outside dependency injected.
pub struct HelperSession<'a> {
    pub volume_guid_path: String,
    pub root_path: &'a Path,
    pub volume_id: &'a str,
    pub limits: BuildLimits,
    pub request_folder: &'a Path,
    pub requested_by: RequestedBy,
    pub now_ms: i64,
    pub starter: &'a dyn HelperStarter,
}

impl HelperSession<'_> {
    pub fn run(
        &self,
        mut server: Box<dyn ScanPipeServer>,
        events: &Sender<FastScanEvent>,
        cancel: &CancelToken,
    ) -> Result<(ScanTree, ScanReport), FallbackReason> {
        let body = VolumeScanBody {
            volume: self.volume_guid_path.clone(),
            pipe: server.name().to_string(),
            app_pid: std::process::id(),
        };
        let request = ElevatedRequestFile::create_in(
            self.request_folder,
            ElevatedKind::VolumeScan,
            self.requested_by.clone(),
            self.now_ms,
            body,
        )
        .map_err(|error| FallbackReason::ApprovalUnavailable(error.to_string()))?;
        let _ = events.send(FastScanEvent::AwaitingApproval);
        let helper = match self.starter.start(&request) {
            Ok(helper) => helper,
            Err(ElevatedActionError::Cancelled) => return Err(FallbackReason::ApprovalCancelled),
            Err(error) => return Err(FallbackReason::ApprovalUnavailable(error.to_string())),
        };
        if !server.accept(CONNECT_LIMIT, cancel) {
            return Err(if cancel.is_cancelled() {
                FallbackReason::Cancelled
            } else {
                FallbackReason::NoAnswer
            });
        }
        let client = server.client_pid();
        if client.is_none() || client != helper.pid() {
            return Err(FallbackReason::PipeHijacked);
        }

        let mut builder = MftTreeBuilder::new(self.root_path, self.volume_id, self.limits);
        let mut failed = None;
        let mut done = false;
        {
            let mut frames = FrameReader::new(server.reader(cancel));
            loop {
                match frames.next_frame() {
                    Ok(Some(ScanFrame::Progress(progress))) => {
                        let _ = events.send(FastScanEvent::Progress(ScanProgress {
                            records: Some((progress.records_read, progress.records_total)),
                            ..ScanProgress::default()
                        }));
                    }
                    Ok(Some(ScanFrame::Batch(batch))) => builder.push(batch),
                    Ok(Some(ScanFrame::Done { .. })) => {
                        done = true;
                        break;
                    }
                    Ok(Some(ScanFrame::Failed { reason })) => {
                        failed = Some(reason);
                        break;
                    }
                    Ok(None) => break,
                    Err(_) if cancel.is_cancelled() => return Err(FallbackReason::Cancelled),
                    Err(_) => return Err(FallbackReason::Unreadable),
                }
            }
        }
        // Closing the pipe is the helper's cancel signal if it is still
        // writing.
        drop(server);
        if cancel.is_cancelled() {
            return Err(FallbackReason::Cancelled);
        }
        let exit = helper.wait(EXIT_LIMIT);
        if done && exit == Some(u32::from(HelperExit::Submitted.code())) {
            let (tree, mut report) = builder.finish();
            report.source = ScanSource::NtfsMft;
            report.elevated = true;
            return Ok((tree, report));
        }
        Err(FallbackReason::from_exit(exit, failed))
    }
}

/// A running fast scan.
pub struct FastScanHandle {
    pub events: Receiver<FastScanEvent>,
    cancel: CancelToken,
}

impl FastScanHandle {
    /// Closes the pipe (helper mode) or stops the reader; the
    /// `Finished(Err(Cancelled))` event follows within about a second.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// The cancel flag, for an owner that moves `events` elsewhere.
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }
}

pub struct FastScan;

impl FastScan {
    /// Starts a fast scan of `volume` on its own thread. A `NotEligible`
    /// volume finishes at once with its reason.
    pub fn start(
        volume: Volume,
        eligibility: FastScanEligibility,
        options: ScanOptions,
    ) -> FastScanHandle {
        let (sender, events) = mpsc::channel();
        let cancel = CancelToken::new();
        let worker_cancel = cancel.clone();
        std::thread::spawn(move || {
            let result = match eligibility {
                FastScanEligibility::NotEligible { reason } => Err(FallbackReason::NotEligible(
                    reason.unwrap_or_else(|| NEEDS_NTFS.to_string()),
                )),
                FastScanEligibility::Eligible { mode } => {
                    Self::run(&volume, mode, &options, &sender, &worker_cancel)
                }
            };
            let _ = sender.send(FastScanEvent::Finished(Box::new(result)));
        });
        FastScanHandle { events, cancel }
    }

    #[cfg(windows)]
    fn run(
        volume: &Volume,
        mode: FastScanMode,
        options: &ScanOptions,
        events: &Sender<FastScanEvent>,
        cancel: &CancelToken,
    ) -> Result<(ScanTree, ScanReport), FallbackReason> {
        use uplink_osops::scan::ntfs::MftScan;

        match mode {
            FastScanMode::InProcess => {
                let progress_events = events.clone();
                let progress = Box::new(move |progress: &ScanProgress| {
                    let _ = progress_events.send(FastScanEvent::Progress(progress.clone()));
                });
                match MftScan::run(volume, options, cancel.clone(), progress) {
                    Ok(outcome) => {
                        let mut report = outcome.report;
                        report.elevated = true;
                        Ok((outcome.tree, report))
                    }
                    Err(_) if cancel.is_cancelled() => Err(FallbackReason::Cancelled),
                    Err(error) => Err(FallbackReason::ReadFailed(error.reason())),
                }
            }
            FastScanMode::Helper { .. } => {
                use crate::platform::elevated_request::{request_folder, requested_by};

                let guid = volume.id.0.split('#').next().unwrap_or_default();
                let guid_path = if guid.ends_with('\\') {
                    guid.to_string()
                } else {
                    format!("{guid}\\")
                };
                let unavailable = |error: ElevatedActionError| {
                    FallbackReason::ApprovalUnavailable(error.to_string())
                };
                let folder = request_folder().map_err(unavailable)?;
                let requested_by = requested_by().map_err(unavailable)?;
                let starter = pipe::UacHelperStarter::beside_this_app().map_err(unavailable)?;
                let server = pipe::OverlappedPipeServer::create()
                    .map_err(|error| FallbackReason::ApprovalUnavailable(format!("{error}.")))?;
                let root = volume.primary_path().unwrap_or_default();
                let now_ms = uplink_core::time::now_unix_ms();
                HelperSession {
                    volume_guid_path: guid_path,
                    root_path: Path::new(root),
                    volume_id: &volume.id.0,
                    limits: options.limits(),
                    request_folder: &folder,
                    requested_by,
                    now_ms,
                    starter: &starter,
                }
                .run(Box::new(server), events, cancel)
            }
        }
    }

    #[cfg(not(windows))]
    fn run(
        _volume: &Volume,
        _mode: FastScanMode,
        _options: &ScanOptions,
        _events: &Sender<FastScanEvent>,
        _cancel: &CancelToken,
    ) -> Result<(ScanTree, ScanReport), FallbackReason> {
        Err(FallbackReason::NotEligible(NEEDS_NTFS.to_string()))
    }
}
