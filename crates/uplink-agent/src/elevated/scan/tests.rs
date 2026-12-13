use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;

use uplink_osops::scan::ntfs::facts::{FactName, MftFact, Sizes};
use uplink_osops::scan::ntfs::frame::FrameReader;
use uplink_proto::elevated::{
    request_file_name, scan_pipe_name, ElevatedEnvelope, RequestedBy, REQUEST_VERSION,
};

use super::*;
use crate::elevated::request::{digest_of, RequestError};

const NOW: i64 = 1_800_000_000_000;
const SID: &str = "S-1-5-21-1-2-3-1001";
const VOLUME: &str = r"\\?\Volume{0a1b2c3d-0000-4e5f-8a9b-0123456789ab}\";

#[derive(Default)]
struct Files(HashMap<PathBuf, Vec<u8>>);

impl RequestReader for Files {
    fn read(&self, path: &Path) -> Result<Vec<u8>, RequestError> {
        self.0.get(path).cloned().ok_or(RequestError::Unreadable)
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<AuditEntry>>);

impl AuditSink for Lines {
    fn append(&self, entry: &AuditEntry) {
        self.0.lock().unwrap().push(entry.clone());
    }
}

impl Lines {
    fn only(&self) -> AuditEntry {
        let lines = self.0.lock().unwrap();
        assert_eq!(lines.len(), 1);
        lines[0].clone()
    }
}

/// Fails the test if a volume or pipe is opened.
struct Unreachable;

impl VolumeOpener for Unreachable {
    fn open(&self, volume: &str) -> Result<Box<dyn FactSource>, String> {
        panic!("{volume} was opened before the body was checked");
    }
}

impl PipeConnector for Unreachable {
    fn connect(&self, pipe: &str) -> Option<Box<dyn ScanPipe>> {
        panic!("{pipe} was opened before the body was checked");
    }
}

struct Batches(Vec<MftFactBatch>, Option<String>);

impl FactSource for Batches {
    fn total_records(&self) -> u64 {
        100
    }

    fn next_batch(&mut self) -> Option<Result<MftFactBatch, String>> {
        if self.0.is_empty() {
            return self.1.take().map(Err);
        }
        Some(Ok(self.0.remove(0)))
    }
}

enum Volume {
    Facts(Vec<MftFactBatch>, Option<String>),
    NotEligible,
}

impl VolumeOpener for Volume {
    fn open(&self, volume: &str) -> Result<Box<dyn FactSource>, String> {
        assert_eq!(volume, VOLUME);
        match self {
            Volume::Facts(batches, error) => Ok(Box::new(Batches(batches.clone(), error.clone()))),
            Volume::NotEligible => Err("This drive's file table could not be read: the drive is not formatted with NTFS. Scanned normally".into()),
        }
    }
}

/// A pipe whose bytes the test reads back; `accept` writes are taken before
/// every further write fails like a closed pipe.
struct FakePipes {
    server_pid: u32,
    accept: usize,
    written: Rc<RefCell<Vec<u8>>>,
}

impl FakePipes {
    fn new(server_pid: u32) -> Self {
        Self {
            server_pid,
            accept: usize::MAX,
            written: Rc::default(),
        }
    }
}

struct FakePipe {
    server_pid: u32,
    accept: usize,
    written: Rc<RefCell<Vec<u8>>>,
}

impl Write for FakePipe {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.accept == 0 {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.accept -= 1;
        self.written.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl ScanPipe for FakePipe {
    fn server_pid(&self) -> Option<u32> {
        Some(self.server_pid)
    }
}

impl PipeConnector for FakePipes {
    fn connect(&self, _pipe: &str) -> Option<Box<dyn ScanPipe>> {
        Some(Box::new(FakePipe {
            server_pid: self.server_pid,
            accept: self.accept,
            written: Rc::clone(&self.written),
        }))
    }
}

fn request(body: VolumeScanBody) -> (Files, Vec<String>) {
    let envelope = ElevatedEnvelope {
        version: REQUEST_VERSION,
        kind: ElevatedKind::VolumeScan,
        created_at_ms: NOW,
        requested_by: RequestedBy {
            sid: SID.into(),
            pid: 77,
        },
        body,
    };
    let bytes = serde_json::to_vec(&envelope).unwrap();
    let path = PathBuf::from(format!(r"C:\Windows\Temp\{}", request_file_name()));
    let args = vec![
        "--request".to_string(),
        path.to_string_lossy().into_owned(),
        "--digest".to_string(),
        digest_of(&bytes),
    ];
    let mut files = Files::default();
    files.0.insert(path, bytes);
    (files, args)
}

fn body() -> VolumeScanBody {
    VolumeScanBody {
        volume: VOLUME.into(),
        pipe: scan_pipe_name(),
        app_pid: 4242,
    }
}

fn helper<'a>(
    reader: &'a Files,
    volumes: &'a dyn VolumeOpener,
    pipes: &'a dyn PipeConnector,
    audit: &'a Lines,
) -> ScanHelper<'a> {
    ScanHelper {
        elevated: true,
        account: Some("S-1-5-21-1-2-3-500".into()),
        now_ms: NOW,
        reader,
        volumes,
        pipes,
        audit,
        lifetime: SCAN_LIFETIME,
    }
}

fn fact(frn: u64, parent: u64, name: &str, dir: bool) -> MftFact {
    MftFact {
        frn,
        seq: if frn == 5 { 5 } else { 1 },
        is_dir: dir,
        names: vec![FactName {
            parent,
            parent_seq: if parent == 5 { 5 } else { 1 },
            namespace: 1,
            name: name.encode_utf16().collect(),
        }],
        unnamed: (!dir).then_some(Sizes {
            alloc: 8192,
            logical: 8000,
        }),
        si_attrs: Some(if dir { 0x10 } else { 0x20 }),
        ..MftFact::default()
    }
}

fn fixture() -> Vec<MftFactBatch> {
    let mut facts = vec![fact(5, 5, ".", true), fact(40, 5, "Users", true)];
    facts.extend((0..50).map(|n| fact(100 + n, 40, &format!("f{n}.txt"), false)));
    facts
        .chunks(20)
        .map(|chunk| MftFactBatch {
            facts: chunk.to_vec(),
            corrupt: 1,
            torn: 0,
            records_read: chunk.len() as u32,
        })
        .collect()
}

fn frames(bytes: &[u8]) -> Vec<ScanFrame> {
    let mut reader = FrameReader::new(bytes);
    std::iter::from_fn(|| reader.next_frame().unwrap()).collect()
}

#[test]
fn malformed_bodies_are_refused_before_any_pipe_or_volume_is_opened() {
    let good = body();
    let bad = [
        VolumeScanBody {
            pipe: r"\\.\pipe\other".into(),
            ..good.clone()
        },
        VolumeScanBody {
            pipe: format!("{}0", good.pipe),
            ..good.clone()
        },
        VolumeScanBody {
            pipe: good.pipe.to_uppercase(),
            ..good.clone()
        },
        VolumeScanBody {
            volume: r"\\.\PhysicalDrive0".into(),
            ..good.clone()
        },
        VolumeScanBody {
            volume: r"C:\".into(),
            ..good.clone()
        },
        VolumeScanBody {
            volume: VOLUME.trim_end_matches('\\').into(),
            ..good.clone()
        },
        VolumeScanBody { app_pid: 0, ..good },
    ];
    for body in bad {
        let (files, args) = request(body.clone());
        let audit = Lines::default();
        let exit = helper(&files, &Unreachable, &Unreachable, &audit).run(&args);
        assert_eq!(exit, HelperExit::Refused, "{body:?}");
        assert_eq!(exit.code(), 11);
        assert!(audit.only().outcome.starts_with("refused"));
    }
}

#[test]
fn an_action_request_or_an_unelevated_helper_is_refused() {
    let (files, args) = request(body());
    let audit = Lines::default();
    let mut unelevated = helper(&files, &Unreachable, &Unreachable, &audit);
    unelevated.elevated = false;
    assert_eq!(unelevated.run(&args), HelperExit::NotElevated);

    let mut stale = helper(&files, &Unreachable, &Unreachable, &audit);
    stale.now_ms = NOW + 10 * 60 * 1000;
    assert_eq!(stale.run(&args), HelperExit::Expired);
}

#[cfg(windows)]
#[test]
fn the_pipe_is_opened_at_identification_level() {
    use windows::Win32::Storage::FileSystem::{SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};
    assert_eq!(
        PIPE_OPEN_FLAGS,
        SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0
    );
    assert_eq!(PIPE_OPEN_FLAGS, 0x0011_0000);
}

#[test]
fn a_pipe_served_by_another_process_gets_nothing() {
    let (files, args) = request(body());
    let audit = Lines::default();
    let pipes = FakePipes::new(999);
    let volume = Volume::Facts(fixture(), None);
    let exit = helper(&files, &volume, &pipes, &audit).run(&args);
    assert_eq!(exit, HelperExit::ScanPipeCheckFailed);
    assert_eq!(exit.code(), 18);
    assert!(pipes.written.borrow().is_empty());
}

#[test]
fn a_volume_that_is_not_eligible_sends_the_reason_and_exits_17() {
    let (files, args) = request(body());
    let audit = Lines::default();
    let pipes = FakePipes::new(4242);
    let exit = helper(&files, &Volume::NotEligible, &pipes, &audit).run(&args);
    assert_eq!(exit.code(), 17);
    let frames = frames(&pipes.written.borrow());
    assert!(matches!(&frames[..], [ScanFrame::Failed { reason }] if reason.contains("NTFS")));
}

#[test]
fn a_read_failure_after_streaming_began_exits_19() {
    let (files, args) = request(body());
    let audit = Lines::default();
    let pipes = FakePipes::new(4242);
    let volume = Volume::Facts(fixture(), Some("A read failed. Scanned normally".into()));
    let exit = helper(&files, &volume, &pipes, &audit).run(&args);
    assert_eq!(exit.code(), 19);
    let frames = frames(&pipes.written.borrow());
    assert!(matches!(frames.last(), Some(ScanFrame::Failed { .. })));
}

#[test]
fn a_failing_write_stops_streaming_and_is_audited_as_cancelled() {
    let (files, args) = request(body());
    let audit = Lines::default();
    let mut pipes = FakePipes::new(4242);
    // Length and body of the first frame, then the pipe closes.
    pipes.accept = 2;
    let volume = Volume::Facts(fixture(), None);
    let exit = helper(&files, &volume, &pipes, &audit).run(&args);
    assert_eq!(exit, HelperExit::Submitted);
    let entry = audit.only();
    assert_eq!(entry.outcome, "cancelled");
    assert_eq!(entry.exit_code, 0);
    assert_eq!(entry.scan.unwrap().records, 20);
}

#[test]
fn a_full_scan_streams_every_batch_then_done_and_audits_the_counts() {
    let (files, args) = request(body());
    let audit = Lines::default();
    let pipes = FakePipes::new(4242);
    let volume = Volume::Facts(fixture(), None);
    let exit = helper(&files, &volume, &pipes, &audit).run(&args);
    assert_eq!(exit, HelperExit::Submitted);
    let frames = frames(&pipes.written.borrow());
    let batches: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame {
            ScanFrame::Batch(batch) => Some(batch.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(batches, fixture());
    assert!(matches!(
        frames.last(),
        Some(ScanFrame::Done {
            records: 52,
            corrupt: 3,
            torn: 0
        })
    ));
    let entry = audit.only();
    assert_eq!(entry.outcome, "completed");
    assert_eq!(entry.requested_by.as_deref(), Some(SID));
    let scan = entry.scan.clone().unwrap();
    assert_eq!((scan.volume.as_str(), scan.records), (VOLUME, 52));
    let line = entry.line("t", 1);
    assert!(
        !line.contains("f1.txt") && !line.contains("Users"),
        "{line}"
    );
}

/// The live pipe client against a pipe server in this process: the fixture
/// batches arrive intact and build the same tree as feeding them directly.
#[cfg(windows)]
#[test]
fn the_live_pipe_client_streams_into_a_pipe_server_in_this_process() {
    use std::fs::File;
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;

    use uplink_osops::scan::ntfs::MftTreeBuilder;
    use uplink_osops::scan::BuildLimits;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    let pipe = scan_pipe_name();
    let wide: Vec<u16> = pipe.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: a NUL-terminated name and default security.
    let server = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            1 << 20,
            0,
            None,
        )
    };
    assert!(!server.is_invalid(), "pipe server");
    // SAFETY: the handle was just created and is owned by this File.
    let mut server = unsafe { File::from_raw_handle(server.0) };
    let reader = std::thread::spawn(move || {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: a live pipe handle; blocks until the client connects.
        let _ = unsafe {
            ConnectNamedPipe(
                windows::Win32::Foundation::HANDLE(server.as_raw_handle()),
                None,
            )
        };
        let mut bytes = Vec::new();
        let _ = server.read_to_end(&mut bytes);
        bytes
    });

    let request_body = VolumeScanBody {
        pipe,
        app_pid: std::process::id(),
        ..body()
    };
    let (files, args) = request(request_body);
    let audit = Lines::default();
    let volume = Volume::Facts(fixture(), None);
    let exit = helper(&files, &volume, &super::live_pipes(), &audit).run(&args);
    assert_eq!(exit, HelperExit::Submitted);
    let bytes = reader.join().unwrap();

    let build = |batches: Vec<MftFactBatch>| {
        let mut builder = MftTreeBuilder::new(Path::new("C:\\"), "vol", BuildLimits::default());
        for batch in batches {
            builder.push(batch);
        }
        builder.finish().0.snapshot()
    };
    let received: Vec<MftFactBatch> = frames(&bytes)
        .into_iter()
        .filter_map(|frame| match frame {
            ScanFrame::Batch(batch) => Some(batch),
            _ => None,
        })
        .collect();
    assert_eq!(build(received), build(fixture()));
}
