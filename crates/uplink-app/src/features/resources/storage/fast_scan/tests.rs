use std::io::{self, Cursor};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use uplink_osops::scan::ntfs::facts::{FactName, MftFact, Sizes};
use uplink_osops::scan::ntfs::frame::{FrameProgress, FrameWriter};
use uplink_osops::scan::ntfs::MftFactBatch;

use super::*;
use crate::platform::elevated_request::test_support::ScratchDir;

const SID: &str = "S-1-5-21-1-2-3-1001";
const GUID_PATH: &str = r"\\?\Volume{0a1b2c3d-0000-4e5f-8a9b-0123456789ab}\";

fn uac(refuses: bool) -> UacPolicy {
    UacPolicy {
        enable_lua: true,
        consent_prompt_behavior_user: if refuses { 0 } else { 3 },
    }
}

#[test]
fn the_eligibility_table() {
    let check = |fs: &str, kind, access, refuses| {
        FastScanEligibility::check_facts(true, fs, kind, access, uac(refuses))
    };
    let eligible = |mode| FastScanEligibility::Eligible { mode };
    let not = |reason: &str| FastScanEligibility::NotEligible {
        reason: Some(reason.into()),
    };
    use AdminAccess::*;
    use VolumeKind::*;
    assert_eq!(
        check("NTFS", Fixed, Elevated, false),
        eligible(FastScanMode::InProcess)
    );
    assert_eq!(
        check("NTFS", Fixed, Administrator, false),
        eligible(FastScanMode::Helper {
            approval: ScanApproval::UacConsent
        })
    );
    assert_eq!(
        check("ntfs", Fixed, Standard, false),
        eligible(FastScanMode::Helper {
            approval: ScanApproval::UacCredentials
        })
    );
    assert_eq!(check("NTFS", Fixed, Standard, true), not(UAC_REFUSES));
    for fs in ["ReFS", "exFAT", "FAT32"] {
        assert_eq!(check(fs, Fixed, Elevated, false), not(NEEDS_NTFS), "{fs}");
    }
    for kind in [Network, Removable, Optical, Virtual] {
        assert_eq!(check("NTFS", kind, Elevated, false), not(INTERNAL_ONLY));
    }
    assert_eq!(
        FastScanEligibility::check_facts(false, "NTFS", Fixed, Elevated, uac(false)),
        FastScanEligibility::NotEligible { reason: None }
    );
}

#[test]
fn exit_codes_map_to_reasons() {
    let text = "This drive's file table could not be read: USB. Scanned normally".to_string();
    let sent = Some(text.clone());
    assert_eq!(
        FallbackReason::from_exit(Some(17), sent.clone()),
        FallbackReason::NotEligible(text.clone())
    );
    assert!(matches!(
        FallbackReason::from_exit(Some(18), None),
        FallbackReason::HelperFailed(_)
    ));
    assert_eq!(
        FallbackReason::from_exit(Some(19), sent),
        FallbackReason::ReadFailed(text)
    );
    for code in [Some(10), Some(11), Some(14), Some(16), None] {
        assert!(matches!(
            FallbackReason::from_exit(code, None),
            FallbackReason::HelperFailed(_)
        ));
    }
    for reason in [
        FallbackReason::ApprovalCancelled,
        FallbackReason::PipeHijacked,
        FallbackReason::NoAnswer,
        FallbackReason::Unreadable,
        FallbackReason::from_exit(Some(11), None),
    ] {
        assert!(reason.message().ends_with("Scanned normally"), "{reason:?}");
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
            alloc: 4096,
            logical: 4000,
        }),
        si_attrs: Some(if dir { 0x10 } else { 0x20 }),
        ..MftFact::default()
    }
}

fn fixture() -> Vec<MftFactBatch> {
    let mut facts = vec![fact(5, 5, ".", true), fact(40, 5, "Data", true)];
    facts.extend((0..30).map(|n| fact(100 + n, 40, &format!("f{n}.bin"), false)));
    facts
        .chunks(8)
        .map(|chunk| MftFactBatch {
            facts: chunk.to_vec(),
            records_read: chunk.len() as u32,
            ..MftFactBatch::default()
        })
        .collect()
}

fn stream(done: bool) -> Vec<u8> {
    let mut writer = FrameWriter::new(Vec::new());
    writer
        .write(&ScanFrame::Progress(FrameProgress {
            records_read: 0,
            records_total: 32,
        }))
        .unwrap();
    for batch in fixture() {
        writer.write_batch(batch).unwrap();
    }
    if done {
        writer
            .write(&ScanFrame::Done {
                records: 32,
                corrupt: 0,
                torn: 0,
            })
            .unwrap();
    }
    writer.into_inner()
}

fn direct_tree() -> uplink_osops::scan::TreeSnapshot {
    let mut builder = MftTreeBuilder::new(Path::new("C:\\"), "vol", BuildLimits::default());
    for batch in fixture() {
        builder.push(batch);
    }
    builder.finish().0.snapshot()
}

/// Bytes, a client pid and whether reads block until cancel.
struct FakeServer {
    client: Option<u32>,
    bytes: Vec<u8>,
    blocks: bool,
    closed: Arc<AtomicBool>,
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

struct BlockingReader<'a>(&'a CancelToken);

impl Read for BlockingReader<'_> {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        while !self.0.is_cancelled() {
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(io::Error::other("cancelled"))
    }
}

impl ScanPipeServer for FakeServer {
    fn name(&self) -> &str {
        r"\\.\pipe\arcane-uplink-scan-0123456789abcdef0123456789abcdef"
    }

    fn accept(&mut self, _limit: Duration, _cancel: &CancelToken) -> bool {
        true
    }

    fn client_pid(&self) -> Option<u32> {
        self.client
    }

    fn reader<'a>(&'a mut self, cancel: &'a CancelToken) -> Box<dyn Read + 'a> {
        if self.blocks {
            Box::new(BlockingReader(cancel))
        } else {
            Box::new(Cursor::new(self.bytes.clone()))
        }
    }
}

struct FakeHelper {
    pid: u32,
    exit: Option<u32>,
}

impl StartedHelper for FakeHelper {
    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn wait(self: Box<Self>, _limit: Duration) -> Option<u32> {
        self.exit
    }
}

struct FakeStarter {
    answer: Result<(u32, Option<u32>), ElevatedActionError>,
    requests: Mutex<Vec<PathBuf>>,
}

impl FakeStarter {
    fn helper(pid: u32, exit: Option<u32>) -> Self {
        Self {
            answer: Ok((pid, exit)),
            requests: Mutex::default(),
        }
    }
}

impl HelperStarter for FakeStarter {
    fn start(
        &self,
        request: &ElevatedRequestFile,
    ) -> Result<Box<dyn StartedHelper>, ElevatedActionError> {
        let bytes = std::fs::read(request.path()).unwrap();
        let envelope: uplink_proto::elevated::ElevatedEnvelope<VolumeScanBody> =
            serde_json::from_slice(&bytes).unwrap();
        assert_eq!(envelope.kind, ElevatedKind::VolumeScan);
        assert!(envelope.body.is_well_formed(), "{:?}", envelope.body);
        self.requests
            .lock()
            .unwrap()
            .push(request.path().to_path_buf());
        let (pid, exit) = self.answer.clone()?;
        Ok(Box::new(FakeHelper { pid, exit }))
    }
}

fn session<'a>(folder: &'a Path, starter: &'a dyn HelperStarter) -> HelperSession<'a> {
    HelperSession {
        volume_guid_path: GUID_PATH.into(),
        root_path: Path::new("C:\\"),
        volume_id: "vol",
        limits: BuildLimits::default(),
        request_folder: folder,
        requested_by: RequestedBy {
            sid: SID.into(),
            pid: std::process::id(),
        },
        now_ms: 1_800_000_000_000,
        starter,
    }
}

fn fake_server(client: u32, bytes: Vec<u8>) -> (Box<FakeServer>, Arc<AtomicBool>) {
    let closed = Arc::new(AtomicBool::new(false));
    (
        Box::new(FakeServer {
            client: Some(client),
            bytes,
            blocks: false,
            closed: Arc::clone(&closed),
        }),
        closed,
    )
}

#[test]
fn a_complete_stream_from_the_started_helper_builds_the_tree() {
    let folder = ScratchDir::new();
    let starter = FakeStarter::helper(77, Some(0));
    let (events, received) = mpsc::channel();
    let (server, _) = fake_server(77, stream(true));
    let (tree, report) = session(folder.path(), &starter)
        .run(server, &events, &CancelToken::new())
        .unwrap();
    assert_eq!(tree.snapshot(), direct_tree());
    assert!(report.elevated);
    assert_eq!(report.source, ScanSource::NtfsMft);
    let events: Vec<_> = received.try_iter().collect();
    assert!(matches!(events[0], FastScanEvent::AwaitingApproval));
    assert!(events
        .iter()
        .any(|event| matches!(event, FastScanEvent::Progress(p) if p.records == Some((0, 32)))));
    let requests = starter.requests.lock().unwrap();
    assert!(!requests[0].exists(), "the request file is deleted");
}

#[test]
fn a_client_that_is_not_the_helper_is_disconnected() {
    let folder = ScratchDir::new();
    let starter = FakeStarter::helper(77, Some(0));
    let (events, _received) = mpsc::channel();
    let (server, closed) = fake_server(78, stream(true));
    let result = session(folder.path(), &starter).run(server, &events, &CancelToken::new());
    assert_eq!(result.unwrap_err(), FallbackReason::PipeHijacked);
    assert!(closed.load(Ordering::SeqCst));
}

#[test]
fn a_failing_exit_after_done_discards_the_tree() {
    let folder = ScratchDir::new();
    let starter = FakeStarter::helper(77, Some(14));
    let (events, _received) = mpsc::channel();
    let (server, _) = fake_server(77, stream(true));
    let result = session(folder.path(), &starter).run(server, &events, &CancelToken::new());
    assert!(matches!(result, Err(FallbackReason::HelperFailed(_))));

    let starter = FakeStarter::helper(77, Some(0));
    let (server, _) = fake_server(77, stream(false));
    let result = session(folder.path(), &starter).run(server, &events, &CancelToken::new());
    assert_eq!(result.unwrap_err(), FallbackReason::Unreadable, "no Done");
}

#[test]
fn a_cancelled_prompt_falls_back_with_its_reason() {
    let folder = ScratchDir::new();
    let starter = FakeStarter {
        answer: Err(ElevatedActionError::Cancelled),
        requests: Mutex::default(),
    };
    let (events, _received) = mpsc::channel();
    let (server, _) = fake_server(77, Vec::new());
    let result = session(folder.path(), &starter).run(server, &events, &CancelToken::new());
    assert_eq!(result.unwrap_err(), FallbackReason::ApprovalCancelled);
    assert!(FallbackReason::ApprovalCancelled
        .message()
        .starts_with("Administrator approval was cancelled"));
}

#[test]
fn cancel_closes_the_pipe_and_returns_within_two_seconds() {
    let folder = ScratchDir::new();
    let starter = FakeStarter::helper(77, None);
    let (events, _received) = mpsc::channel();
    let closed = Arc::new(AtomicBool::new(false));
    let server = Box::new(FakeServer {
        client: Some(77),
        bytes: Vec::new(),
        blocks: true,
        closed: Arc::clone(&closed),
    });
    let cancel = CancelToken::new();
    let trigger = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        trigger.cancel();
    });
    let started = Instant::now();
    let result = session(folder.path(), &starter).run(server, &events, &cancel);
    assert_eq!(result.unwrap_err(), FallbackReason::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(closed.load(Ordering::SeqCst));
}

/// The real pipe server with a writer in this process: one approved client
/// (this process) streams the fixture and the tree matches.
#[cfg(windows)]
#[test]
fn the_pipe_server_accepts_this_process_and_rebuilds_the_fixture_tree() {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;

    use uplink_proto::elevated::SCAN_PIPE_CLIENT_ACCESS;

    struct WritingStarter;

    impl HelperStarter for WritingStarter {
        fn start(
            &self,
            request: &ElevatedRequestFile,
        ) -> Result<Box<dyn StartedHelper>, ElevatedActionError> {
            let bytes = std::fs::read(request.path()).unwrap();
            let envelope: uplink_proto::elevated::ElevatedEnvelope<VolumeScanBody> =
                serde_json::from_slice(&bytes).unwrap();
            let pipe = envelope.body.pipe;
            std::thread::spawn(move || {
                // GENERIC_WRITE carries the right to create pipe instances,
                // which the pipe grants nobody.
                let generic = std::fs::OpenOptions::new().write(true).open(&pipe);
                assert_eq!(
                    generic.unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied
                );
                let mut client = std::fs::OpenOptions::new()
                    .access_mode(SCAN_PIPE_CLIENT_ACCESS)
                    .open(&pipe)
                    .expect("open the pipe");
                client.write_all(&stream(true)).unwrap();
            });
            Ok(Box::new(FakeHelper {
                pid: std::process::id(),
                exit: Some(0),
            }))
        }
    }

    let folder = ScratchDir::new();
    let sid = crate::platform::elevation::Elevation::current_user_sid().unwrap();
    let server = pipe::OverlappedPipeServer::create_for(&sid).expect("pipe server");
    let (events, _received) = mpsc::channel();
    let (tree, _) = session(folder.path(), &WritingStarter)
        .run(Box::new(server), &events, &CancelToken::new())
        .unwrap();
    assert_eq!(tree.snapshot(), direct_tree());
}

#[cfg(windows)]
#[test]
fn the_pipe_dacl_names_only_the_user_and_administrators() {
    assert_eq!(
        pipe::OverlappedPipeServer::sddl(SID),
        format!("D:P(A;;0x100082;;;{SID})(A;;0x100082;;;BA)")
    );
}
