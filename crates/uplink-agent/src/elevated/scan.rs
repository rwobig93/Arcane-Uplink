//! `uplink-agent elevated-scan`: reads one internal NTFS volume's file table
//! inside the elevated process and streams the parsed facts to the app's
//! single-use pipe. Never reads from the pipe, so nothing the app sends
//! after the approval reaches this process.
//!
//! Order, all fail closed: elevated token; the request checks shared with
//! `elevated-action` (arguments, path shape, digest, version, kind,
//! freshness); the body's exact shapes (pipe name, volume GUID path,
//! non-zero app pid) before any pipe or volume is opened; the volume's
//! eligibility again; the pipe opened at identification level and its
//! server process checked against the declared app pid; then streaming.
//! Facts carry names, sizes, flags and record references only, never the
//! resident contents the file table also holds for small files.

use std::io::Write;
use std::time::{Duration, Instant};

use uplink_osops::scan::ntfs::frame::{FrameProgress, FrameWriter, ScanFrame};
use uplink_osops::scan::ntfs::MftFactBatch;
use uplink_proto::elevated::{ElevatedKind, HelperExit, VolumeScanBody, SCAN_SUBCOMMAND};

use super::action::is_sid;
use super::audit::{AuditEntry, AuditSink, ScanAudit};
use super::request::{load_request, HelperArgs, RequestReader};

/// Hard lifetime of the scan helper.
pub const SCAN_LIFETIME: Duration = Duration::from_secs(600);
/// Progress frames at most this often.
pub const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// The parsed file table of one volume.
pub trait FactSource {
    /// Records the volume's file table holds, for progress.
    fn total_records(&self) -> u64;
    /// The next batch; `Err` carries the sentence shown to the user.
    fn next_batch(&mut self) -> Option<Result<MftFactBatch, String>>;
}

/// Opens a volume for direct reading, re-checking that it is a fixed,
/// internal NTFS volume.
pub trait VolumeOpener {
    /// `Err` carries the sentence shown to the user.
    fn open(&self, volume_guid_path: &str) -> Result<Box<dyn FactSource>, String>;
}

/// The client end of the app's pipe.
pub trait ScanPipe: Write {
    /// The process that created the pipe.
    fn server_pid(&self) -> Option<u32>;
}

pub trait PipeConnector {
    fn connect(&self, pipe: &str) -> Option<Box<dyn ScanPipe>>;
}

/// One run of the scan helper with every outside dependency injected.
pub struct ScanHelper<'a> {
    pub elevated: bool,
    pub account: Option<String>,
    pub now_ms: i64,
    pub reader: &'a dyn RequestReader,
    pub volumes: &'a dyn VolumeOpener,
    pub pipes: &'a dyn PipeConnector,
    pub audit: &'a dyn AuditSink,
    pub lifetime: Duration,
}

impl ScanHelper<'_> {
    /// Runs every check, streams at most one scan and writes one audit line
    /// whatever the outcome.
    pub fn run(&self, args: &[String]) -> HelperExit {
        let mut entry = AuditEntry {
            subcommand: SCAN_SUBCOMMAND.into(),
            elevated_account: self.account.clone(),
            command_kind: Some("VolumeScan".into()),
            ..AuditEntry::default()
        };
        let (exit, outcome) = self.scan(args, &mut entry);
        entry.outcome = outcome;
        entry.exit_code = exit.code();
        self.audit.append(&entry);
        exit
    }

    fn scan(&self, args: &[String], entry: &mut AuditEntry) -> (HelperExit, String) {
        if !self.elevated {
            return (HelperExit::NotElevated, "not_elevated".into());
        }
        let refused = |label: &str| (HelperExit::Refused, format!("refused {label}"));
        let args = match HelperArgs::parse(args) {
            Ok(args) => args,
            Err(error) => return (error.exit(), format!("refused {}", error.label())),
        };
        let envelope = match load_request::<VolumeScanBody>(
            &args,
            self.reader,
            self.now_ms,
            ElevatedKind::VolumeScan,
        ) {
            Ok(envelope) => envelope,
            Err(error) => {
                return (
                    error.exit(),
                    format!("{} {}", error.exit().label(), error.label()),
                )
            }
        };
        let sid = envelope.requested_by.sid;
        if !is_sid(&sid) {
            return refused("bad_envelope");
        }
        entry.requested_by = Some(sid);
        let body = envelope.body;
        if !body.is_well_formed() {
            return refused("bad_body");
        }
        let mut counts = ScanAudit {
            volume: body.volume.clone(),
            ..ScanAudit::default()
        };
        let outcome = self.stream(&body, &mut counts);
        entry.scan = Some(counts);
        outcome
    }

    fn stream(&self, body: &VolumeScanBody, counts: &mut ScanAudit) -> (HelperExit, String) {
        let source = self.volumes.open(&body.volume);
        let pipe = self
            .pipes
            .connect(&body.pipe)
            .filter(|pipe| pipe.server_pid() == Some(body.app_pid));
        let mut source = match source {
            Ok(source) => source,
            Err(reason) => {
                if let Some(pipe) = pipe {
                    let _ = FrameWriter::new(pipe).write(&ScanFrame::Failed { reason });
                }
                return (HelperExit::ScanNotEligible, "not_eligible".into());
            }
        };
        let Some(pipe) = pipe else {
            return (HelperExit::ScanPipeCheckFailed, "pipe_check_failed".into());
        };
        let mut writer = FrameWriter::new(pipe);
        let cancelled = || (HelperExit::Submitted, "cancelled".into());
        let started = Instant::now();
        let total = source.total_records();
        let mut last_progress: Option<Instant> = None;
        let mut read = 0u64;
        while let Some(batch) = source.next_batch() {
            if started.elapsed() >= self.lifetime {
                let reason = "The fast scan took too long. Scanned normally".to_string();
                let _ = writer.write(&ScanFrame::Failed { reason });
                return (HelperExit::ScanReadFailed, "read_failed lifetime".into());
            }
            let batch = match batch {
                Ok(batch) => batch,
                Err(reason) => {
                    let _ = writer.write(&ScanFrame::Failed { reason });
                    return (HelperExit::ScanReadFailed, "read_failed".into());
                }
            };
            read += u64::from(batch.records_read);
            counts.records = read;
            counts.corrupt += u64::from(batch.corrupt);
            counts.torn += u64::from(batch.torn);
            if writer.write_batch(batch).is_err() {
                return cancelled();
            }
            if last_progress.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY) {
                last_progress = Some(Instant::now());
                let progress = ScanFrame::Progress(FrameProgress {
                    records_read: read,
                    records_total: total,
                });
                if writer.write(&progress).is_err() {
                    return cancelled();
                }
            }
        }
        let done = ScanFrame::Done {
            records: counts.records,
            corrupt: counts.corrupt,
            torn: counts.torn,
        };
        if writer.write(&done).is_err() {
            return cancelled();
        }
        (HelperExit::Submitted, "completed".into())
    }
}

/// Entry point of `uplink-agent elevated-scan`; returns the exit code.
pub fn run_scan(args: &[String]) -> u8 {
    #[cfg(windows)]
    {
        live::run(args)
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        HelperExit::Unsupported.code()
    }
}

/// The flags the pipe is opened with: the server, genuine or squatting, can
/// identify the elevated token but never impersonate it.
#[cfg(windows)]
pub const PIPE_OPEN_FLAGS: u32 = windows::Win32::Storage::FileSystem::SECURITY_SQOS_PRESENT.0
    | windows::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION.0;

#[cfg(windows)]
mod live {
    use std::fs::File;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    use uplink_osops::scan::ntfs::volume::{FactStream, NtfsVolume};
    use uplink_osops::scan::{no_progress, CancelToken};
    use uplink_osops::volumes::Volumes;
    use uplink_proto::elevated::{HelperExit, SCAN_PIPE_CLIENT_ACCESS, SCAN_SUBCOMMAND};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING,
    };
    use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;

    use super::super::audit::{AuditEntry, AuditSink, FileAudit};
    use super::super::request::FileRequestReader;
    use super::*;

    pub fn run(args: &[String]) -> u8 {
        start_watchdog();
        let audit = FileAudit::production();
        let now_ms = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
        let helper = ScanHelper {
            elevated: crate::elevation::is_process_elevated().unwrap_or(false),
            account: uplink_proto::transport::windows::current_process_user_sid().ok(),
            now_ms: i64::try_from(now_ms).unwrap_or(i64::MAX),
            reader: &FileRequestReader,
            volumes: &LiveVolumes,
            pipes: &LivePipes,
            audit: &audit,
            lifetime: SCAN_LIFETIME,
        };
        helper.run(args).code()
    }

    /// Ends the process shortly after [`SCAN_LIFETIME`] whatever it waits on.
    fn start_watchdog() {
        std::thread::spawn(|| {
            std::thread::sleep(SCAN_LIFETIME + Duration::from_secs(30));
            FileAudit::production().append(&AuditEntry {
                subcommand: SCAN_SUBCOMMAND.into(),
                outcome: "failed watchdog".into(),
                exit_code: HelperExit::Failed.code(),
                ..AuditEntry::default()
            });
            std::process::exit(i32::from(HelperExit::Failed.code()));
        });
    }

    struct LiveVolumes;

    impl VolumeOpener for LiveVolumes {
        fn open(&self, guid_path: &str) -> Result<Box<dyn FactSource>, String> {
            let list = Volumes::shared().list(uplink_osops::volumes::DEFAULT_PROBE_TIMEOUT);
            let volume = list
                .volumes
                .into_iter()
                .find(|volume| {
                    volume
                        .id
                        .0
                        .split('#')
                        .next()
                        .is_some_and(|id| id.eq_ignore_ascii_case(guid_path))
                })
                .ok_or_else(|| "The drive was not found. Scanned normally".to_string())?;
            let reader = NtfsVolume::open(&volume).map_err(|error| error.reason())?;
            let total = reader.layout().record_count;
            Ok(Box::new(LiveFacts {
                stream: reader.into_facts(CancelToken::new(), no_progress()),
                total,
            }))
        }
    }

    struct LiveFacts {
        stream: FactStream,
        total: u64,
    }

    impl FactSource for LiveFacts {
        fn total_records(&self) -> u64 {
            self.total
        }

        fn next_batch(&mut self) -> Option<Result<MftFactBatch, String>> {
            self.stream
                .next()
                .map(|batch| batch.map_err(|error| error.reason()))
        }
    }

    pub(super) struct LivePipes;

    impl PipeConnector for LivePipes {
        fn connect(&self, pipe: &str) -> Option<Box<dyn ScanPipe>> {
            let name: Vec<u16> = pipe.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: a NUL-terminated name; no security attributes or
            // template. The flags limit the server to identification.
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(name.as_ptr()),
                    SCAN_PIPE_CLIENT_ACCESS,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(PIPE_OPEN_FLAGS),
                    None,
                )
            }
            .ok()?;
            // SAFETY: a handle this call just opened and nothing else owns.
            let file = unsafe { File::from_raw_handle(handle.0) };
            Some(Box::new(LivePipe { file }))
        }
    }

    struct LivePipe {
        file: File,
    }

    impl Write for LivePipe {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.file.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.file.flush()
        }
    }

    impl ScanPipe for LivePipe {
        fn server_pid(&self) -> Option<u32> {
            let mut pid = 0u32;
            // SAFETY: a live pipe handle owned by `self.file`.
            unsafe { GetNamedPipeServerProcessId(HANDLE(self.file.as_raw_handle()), &mut pid) }
                .ok()
                .map(|()| pid)
        }
    }
}

/// The real pipe client, for the in-process integration test.
#[cfg(all(windows, test))]
fn live_pipes() -> live::LivePipes {
    live::LivePipes
}

#[cfg(test)]
mod tests;
