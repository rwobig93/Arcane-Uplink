//! Golden frames for the current protocol version and the previous one.
//!
//! `fixtures/frames/v2/` holds frames encoded by the 0.5.0 release (protocol
//! version 2), the previous version this build still accepts; they never
//! change. `fixtures/frames/v3/` holds the same frames as this tree encodes
//! them; a change to any of them is a wire change to review. Regenerate them
//! with `UPDATE_GOLDEN_FRAMES=1 cargo test -p uplink-proto --test golden_frames`.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;

use uplink_proto::actions::{self, JobId, JobKind, JobState, JobView};
use uplink_proto::agent;
use uplink_proto::alerts::{
    self, ChannelConfig, ChannelKind, ChannelView, ConfigureCommand, Secret, SmtpTls,
};
use uplink_proto::codec::FrameCodec;
use uplink_proto::compat::PeerCompat;
use uplink_proto::envelope::{Envelope, EventPush, Message, Request, Response, SubscriptionId};
use uplink_proto::events::{
    self, Criticality, EntityExclusion, EventField, EventKind, EventRecord, EventSettings,
    SourceRef,
};
use uplink_proto::handshake::{
    evaluate_client_hello, ClientHello, ServerHello, PREVIOUS_PROTOCOL_VERSION, PROTOCOL_VERSION,
    SUPPORTED_PROTOCOL_VERSIONS,
};
use uplink_proto::network::{self, LiveView};
use uplink_proto::resources::{self, MemoryBreakdown, ResourceMetric, SeriesDescriptor, SeriesKey};
use uplink_proto::updates::{self, InstallState, UpdateStatus};

/// The frames the current version's fixtures hold: the six the previous
/// version's fixtures hold, then frames appended since.
const FRAMES: [&str; 20] = [
    "client_hello",
    "server_hello",
    "read_request",
    "read_reply",
    "event_push",
    "configure_request",
    "memory_breakdown_request",
    "memory_breakdown_reply",
    "mail_channel_request",
    "mail_channel_reply",
    "network_live_push",
    "cancelled_delete_reply",
    "overdue_install_push",
    "set_proxy_request",
    "proxy_reply",
    "test_proxy_request",
    "proxy_test_reply",
    "disk_health_push",
    "set_up_disk_health_request",
    "disk_health_setup_reply",
];

fn fixture_dir(version: u16) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/frames")
        .join(format!("v{version}"))
}

fn fixture(version: u16, name: &str) -> Vec<u8> {
    let path = fixture_dir(version).join(format!("{name}.msgpack"));
    std::fs::read(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
}

fn encode<T: serde::Serialize>(value: &T) -> Vec<u8> {
    FrameCodec::encode(value).unwrap()
}

fn series_reply(metrics: &[(ResourceMetric, Option<&str>)]) -> resources::Response {
    resources::Response::Series(
        metrics
            .iter()
            .map(|(metric, instance)| SeriesDescriptor {
                key: SeriesKey::new(*metric, instance.map(str::to_string)),
                unit: "%".into(),
            })
            .collect(),
    )
}

/// The series list of the previous version's `read_reply`, plus a metric it
/// cannot decode.
fn current_series() -> resources::Response {
    series_reply(&[
        (ResourceMetric::CpuTotalPct, None),
        (ResourceMetric::DiskBusyPct, Some("C:")),
        (ResourceMetric::NetworkUtilPct, None),
        (ResourceMetric::PressureMemoryFullAvg10, None),
    ])
}

/// A Windows breakdown: Linux-only figures are absent.
fn memory_breakdown() -> MemoryBreakdown {
    MemoryBreakdown {
        total: 34_216_591_360,
        free: Some(6_442_450_944),
        apps_private: None,
        cache_standby: Some(12_884_901_888),
        modified: Some(268_435_456),
        compressed: Some(536_870_912),
        kernel_paged: Some(805_306_368),
        kernel_nonpaged: Some(402_653_184),
        kernel_other: None,
        shared: None,
        hugepages: None,
        sampled_unix_ms: 1_765_620_000_000,
    }
}

/// A channel to a mail server on the local network.
fn mail_channel() -> ChannelConfig {
    ChannelConfig {
        id: "mail".into(),
        name: "Mail".into(),
        enabled: true,
        kind: ChannelKind::Smtp {
            host: "mail.example.lan".into(),
            port: 587,
            tls: SmtpTls::StartTls,
            username: None,
            username_set: true,
            from: "uplink@example.com".into(),
            to: vec!["me@example.com".into()],
            allow_private_networks: true,
        },
    }
}

fn mail_channel_view() -> ChannelView {
    ChannelView {
        config: mail_channel(),
        secret_set: true,
        problem: Some("Set Encryption to STARTTLS or SSL/TLS.".into()),
    }
}

/// One app with one open flow.
fn live_view() -> LiveView {
    let app = network::AppRef {
        app_identity_id: "app-1".into(),
        display_name: "Code.exe".into(),
        exe_path: Some(r"C:\Apps\Code.exe".into()),
        pid: Some(4_242),
        services: Vec::new(),
        system_process: false,
        systemd_unit: None,
    };
    LiveView {
        ts_unix_ms: 1_765_620_000_000,
        window_ms: 1_000,
        apps: vec![network::AppTraffic {
            app: app.clone(),
            tx_bps: Some(1_024.0),
            rx_bps: Some(2_048.0),
            bytes_sent: Some(1_024),
            bytes_recv: Some(2_048),
            active_flows: 1,
        }],
        flows: vec![network::FlowStat {
            app,
            transport: network::Transport::Tcp,
            direction: network::Direction::Outbound,
            remote: network::RemoteEndpoint::new(
                [93, 184, 216, 34].into(),
                443,
                Some("example.com".into()),
                network::HostSource::DnsObserved,
            ),
            bytes_sent: Some(1_024),
            bytes_recv: Some(2_048),
            tx_bps: Some(1_024.0),
            rx_bps: Some(2_048.0),
            connection_count: 1,
            first_seen_unix_ms: 1_765_619_999_000,
            last_seen_unix_ms: 1_765_620_000_000,
            idle_secs: Some(0),
        }],
        capabilities: network::NetworkCapabilities::unavailable("test"),
    }
}

/// A delete that was cancelled after it removed twelve items.
fn cancelled_delete() -> JobView {
    let id: JobId = FrameCodec::decode(&encode(&"0123456789abcdef0123456789abcdef")).unwrap();
    JobView {
        id,
        kind: JobKind::DeletePaths,
        state: JobState::Cancelled,
        progress: None,
        started_at_ms: 1_765_620_000_000,
        finished_at_ms: Some(1_765_620_001_000),
        deleted_items: Some(12),
    }
}

/// An update whose installer still runs past the usual time.
fn overdue_install() -> UpdateStatus {
    UpdateStatus {
        current: "1.5.0".into(),
        install: InstallState::Installing {
            version: "1.6.0".into(),
        },
        install_overdue: true,
        install_supported: true,
        ..UpdateStatus::default()
    }
}

fn proxy_config() -> agent::ProxyConfig {
    agent::ProxyConfig {
        mode: agent::ProxyMode::Manual,
        address: "http://proxy.example.com:3128".into(),
        bypass: vec!["example.net".into(), "10.0.0.0/8".into()],
    }
}

fn set_proxy() -> agent::Command {
    agent::Command::Configure(agent::ConfigureCommand::SetProxy(agent::ProxyChange {
        config: proxy_config(),
        login: agent::ProxyLoginChange::Set {
            username: Secret("svc-user".into()),
            password: Secret("example-password".into()),
        },
    }))
}

fn proxy_view() -> agent::ProxyView {
    let proxy = |origin| agent::EffectiveProxy {
        address: Some(proxy_config().address),
        signs_in: true,
        origin,
    };
    agent::ProxyView {
        config: proxy_config(),
        username_set: true,
        password_set: true,
        http: Some(proxy(agent::ProxyOrigin::Setting)),
        https: Some(proxy(agent::ProxyOrigin::Variable("HTTPS_PROXY".into()))),
        problem: None,
    }
}

fn proxy_test() -> agent::ProxyTest {
    agent::ProxyTest {
        proxied: true,
        problem: Some("the proxy could not be reached".into()),
        unsent: false,
    }
}

/// A volume whose disk sits behind a USB bridge.
fn disk_health() -> resources::ResourceSnapshot {
    resources::ResourceSnapshot {
        ts_unix_ms: 1_765_620_000_000,
        cpu: resources::CpuStats::default(),
        memory: resources::MemoryStats::default(),
        disks: vec![resources::DiskStats {
            name: "/dev/sdb1".into(),
            mount_point: Some("/mnt/backup".into()),
            total_bytes: 2_000,
            used_bytes: 1_000,
            read_bps: None,
            write_bps: None,
            smart: Some(resources::SmartHealth::Unknown),
            busy_pct: None,
            is_system: false,
        }],
        interfaces: Vec::new(),
        gpus: Vec::new(),
        top_processes: Vec::new(),
        system: resources::SystemStats {
            uptime_secs: 60,
            load_average: None,
        },
        pressure: None,
        temperatures: Vec::new(),
        capabilities: resources::ResourceCapabilities {
            smart_problem: Some(resources::SmartProblem::ToolMissing),
            smart_details: [(
                "/dev/sdb1".to_owned(),
                resources::SmartDetail {
                    disk: Some("sdb".into()),
                    unknown: Some(resources::SmartUnknownReason::UsbBridge),
                },
            )]
            .into(),
            ..resources::ResourceCapabilities::default()
        },
    }
}

/// A machine without the tool, after a setup without a network.
fn disk_health_setup() -> agent::DiskHealthSetupView {
    agent::DiskHealthSetupView {
        install_tool: true,
        repair_helper: false,
        blocked: Some(agent::DiskHealthSetupBlock::UpdateRunning),
        commands: vec!["sudo apt install smartmontools".into()],
        running: false,
        last: Some(agent::DiskHealthSetupOutcome::DownloadFailed),
    }
}

fn reply_body(envelope: &Envelope) -> &[u8] {
    match &envelope.message {
        Message::Response(Response::Ok { body }) => body,
        other => panic!("expected an Ok reply, got {other:?}"),
    }
}

/// The frames this tree sends, in [`FRAMES`] order.
fn current_frames() -> Vec<Vec<u8>> {
    let read = resources::Command::Read(resources::ReadCommand::ListSeries);
    let record = EventRecord {
        id: 42,
        ts_unix_ms: 1_765_620_000_000,
        kind: EventKind::NetworkFirstSeen,
        criticality: Criticality::Notify,
        title: "New network app: Code.exe".into(),
        summary: "Code.exe made its first tcp connection".into(),
        details: None,
        source_ref: Some(SourceRef::NetworkApp {
            app_identity_id: "app-1".into(),
        }),
        dedup_key: Some("first-seen:app-1".into()),
        read: false,
        fields: vec![EventField::new("app_id", "app-1")],
        path: None,
    };
    let settings = EventSettings::default().with_exclusion(
        &EventKind::NetworkThroughput,
        EntityExclusion::new("app-1", "Code.exe", Some(r"C:\Apps\Code.exe".into())),
    );
    let configure = events::Command::Configure(events::ConfigureCommand::SetSettings(settings));
    let memory = resources::Command::Read(resources::ReadCommand::MemoryBreakdown);
    let mail = alerts::Command::Configure(ConfigureCommand::UpsertChannel(mail_channel()));
    let test_proxy = agent::Command::Configure(agent::ConfigureCommand::TestProxy);
    let set_up_disk_health = agent::Command::Configure(agent::ConfigureCommand::SetUpDiskHealth);
    vec![
        encode(&ClientHello::new("uplink-ui")),
        encode(&ServerHello::Accepted {
            version: PROTOCOL_VERSION,
            agent_version: "1.0.0".into(),
        }),
        encode(&Envelope::new(
            1,
            Message::Request(Request::from_command(&read).unwrap()),
        )),
        encode(&Envelope::new(
            1,
            Message::Response(Response::Ok {
                body: encode(&current_series()),
            }),
        )),
        encode(&Envelope::new(
            0,
            Message::Event(EventPush {
                subscription: SubscriptionId(1),
                body: encode(&events::Event::Appended(record)),
            }),
        )),
        encode(&Envelope::new(
            2,
            Message::Request(Request::from_command(&configure).unwrap()),
        )),
        encode(&Envelope::new(
            3,
            Message::Request(Request::from_command(&memory).unwrap()),
        )),
        encode(&Envelope::new(
            3,
            Message::Response(Response::Ok {
                body: encode(&resources::Response::MemoryBreakdown(memory_breakdown())),
            }),
        )),
        encode(&Envelope::new(
            4,
            Message::Request(Request::from_command(&mail).unwrap()),
        )),
        encode(&Envelope::new(
            5,
            Message::Response(Response::Ok {
                body: encode(&alerts::Response::Channels(vec![mail_channel_view()])),
            }),
        )),
        encode(&Envelope::new(
            0,
            Message::Event(EventPush {
                subscription: SubscriptionId(2),
                body: encode(&network::Event::Live(Arc::new(live_view()))),
            }),
        )),
        encode(&Envelope::new(
            6,
            Message::Response(Response::Ok {
                body: encode(&actions::Response::Job(cancelled_delete())),
            }),
        )),
        encode(&Envelope::new(
            0,
            Message::Event(EventPush {
                subscription: SubscriptionId(3),
                body: encode(&updates::Event::Status(overdue_install())),
            }),
        )),
        encode(&Envelope::new(
            7,
            Message::Request(Request::from_command(&set_proxy()).unwrap()),
        )),
        encode(&Envelope::new(
            7,
            Message::Response(Response::Ok {
                body: encode(&agent::Response::Proxy(proxy_view())),
            }),
        )),
        encode(&Envelope::new(
            8,
            Message::Request(Request::from_command(&test_proxy).unwrap()),
        )),
        encode(&Envelope::new(
            8,
            Message::Response(Response::Ok {
                body: encode(&agent::Response::ProxyTest(proxy_test())),
            }),
        )),
        encode(&Envelope::new(
            0,
            Message::Event(EventPush {
                subscription: SubscriptionId(4),
                body: encode(&resources::Event::Snapshot(Box::new(disk_health()))),
            }),
        )),
        encode(&Envelope::new(
            9,
            Message::Request(Request::from_command(&set_up_disk_health).unwrap()),
        )),
        encode(&Envelope::new(
            9,
            Message::Response(Response::Ok {
                body: encode(&agent::Response::DiskHealthSetup(disk_health_setup())),
            }),
        )),
    ]
}

#[test]
fn current_frames_match_the_reviewed_golden_files() {
    let dir = fixture_dir(PROTOCOL_VERSION);
    let update = std::env::var_os("UPDATE_GOLDEN_FRAMES").is_some();
    for (name, bytes) in FRAMES.iter().zip(current_frames()) {
        let path = dir.join(format!("{name}.msgpack"));
        if update {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, &bytes).unwrap();
        } else {
            assert_eq!(
                fixture(PROTOCOL_VERSION, name),
                bytes,
                "{name}: the wire encoding changed; review it and regenerate the golden frames"
            );
        }
    }
}

#[test]
fn previous_version_frames_decode_with_the_current_types() {
    let previous = PREVIOUS_PROTOCOL_VERSION;

    let hello: ClientHello = FrameCodec::decode(&fixture(previous, "client_hello")).unwrap();
    assert_eq!(
        evaluate_client_hello(&hello, SUPPORTED_PROTOCOL_VERSIONS),
        Ok(previous)
    );

    let accepted: ServerHello = FrameCodec::decode(&fixture(previous, "server_hello")).unwrap();
    match accepted {
        ServerHello::Accepted { version, .. } => {
            assert!(ClientHello::new("uplink-ui")
                .supported_versions
                .contains(&version));
        }
        other => panic!("expected an accepted hello, got {other:?}"),
    }

    let request: Envelope = FrameCodec::decode(&fixture(previous, "read_request")).unwrap();
    assert_eq!(request.version, previous);
    let Message::Request(request) = request.message else {
        panic!("expected a request");
    };
    assert_eq!(request.pillar, resources::PILLAR);
    assert_eq!(
        FrameCodec::decode::<resources::Command>(&request.body).unwrap(),
        resources::Command::Read(resources::ReadCommand::ListSeries)
    );

    let reply: Envelope = FrameCodec::decode(&fixture(previous, "read_reply")).unwrap();
    let series: resources::Response = FrameCodec::decode(reply_body(&reply)).unwrap();
    assert_eq!(
        series,
        series_reply(&[
            (ResourceMetric::CpuTotalPct, None),
            (ResourceMetric::DiskBusyPct, Some("C:")),
            (ResourceMetric::NetworkUtilPct, None),
        ])
    );

    let push: Envelope = FrameCodec::decode(&fixture(previous, "event_push")).unwrap();
    let Message::Event(push) = push.message else {
        panic!("expected an event push");
    };
    match FrameCodec::decode::<events::Event>(&push.body).unwrap() {
        events::Event::Appended(record) => {
            assert_eq!(record.kind, EventKind::NetworkFirstSeen);
            assert_eq!(record.criticality, Criticality::Notify);
            assert_eq!(record.fields, vec![EventField::new("app_id", "app-1")]);
        }
        other => panic!("expected an appended event, got {other:?}"),
    }

    let configure: Envelope = FrameCodec::decode(&fixture(previous, "configure_request")).unwrap();
    let Message::Request(configure) = configure.message else {
        panic!("expected a request");
    };
    match FrameCodec::decode::<events::Command>(&configure.body).unwrap() {
        events::Command::Configure(events::ConfigureCommand::SetSettings(settings)) => {
            assert!(settings.is_excluded(&EventKind::NetworkThroughput, "app-1"));
            let entry = settings
                .exclusions_for(&EventKind::NetworkThroughput)
                .iter()
                .next()
                .unwrap();
            assert_eq!(entry.label, "Code.exe");
            assert_eq!(entry.detail.as_deref(), Some(r"C:\Apps\Code.exe"));
        }
        other => panic!("expected event settings, got {other:?}"),
    }
}

#[test]
fn agent_frames_decode_to_the_appended_types() {
    let frame = |name| FrameCodec::decode::<Envelope>(&fixture(PROTOCOL_VERSION, name)).unwrap();
    let test_proxy = agent::Command::Configure(agent::ConfigureCommand::TestProxy);
    let set_up_disk_health = agent::Command::Configure(agent::ConfigureCommand::SetUpDiskHealth);
    for (name, command) in [
        ("set_proxy_request", set_proxy()),
        ("test_proxy_request", test_proxy),
        ("set_up_disk_health_request", set_up_disk_health),
    ] {
        let Message::Request(request) = frame(name).message else {
            panic!("expected a request");
        };
        assert_eq!(request.pillar, agent::PILLAR);
        assert_eq!(
            FrameCodec::decode::<agent::Command>(&request.body).unwrap(),
            command
        );
    }
    for (name, response) in [
        ("proxy_reply", agent::Response::Proxy(proxy_view())),
        ("proxy_test_reply", agent::Response::ProxyTest(proxy_test())),
        (
            "disk_health_setup_reply",
            agent::Response::DiskHealthSetup(disk_health_setup()),
        ),
    ] {
        assert_eq!(
            FrameCodec::decode::<agent::Response>(reply_body(&frame(name))).unwrap(),
            response
        );
    }
}

#[test]
fn memory_breakdown_frames_decode_to_the_appended_types() {
    let current = PROTOCOL_VERSION;
    let request: Envelope =
        FrameCodec::decode(&fixture(current, "memory_breakdown_request")).unwrap();
    let Message::Request(request) = request.message else {
        panic!("expected a request");
    };
    assert_eq!(request.pillar, resources::PILLAR);
    assert_eq!(
        FrameCodec::decode::<resources::Command>(&request.body).unwrap(),
        resources::Command::Read(resources::ReadCommand::MemoryBreakdown)
    );

    let reply: Envelope = FrameCodec::decode(&fixture(current, "memory_breakdown_reply")).unwrap();
    assert_eq!(
        FrameCodec::decode::<resources::Response>(reply_body(&reply)).unwrap(),
        resources::Response::MemoryBreakdown(memory_breakdown())
    );
}

/// The channel types as they were before `allow_private_networks` and
/// `problem`, standing in for an older app or service.
mod before_mail_fields {
    use serde::{Deserialize, Serialize};
    use uplink_proto::alerts::SmtpTls;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    pub enum Kind {
        Smtp {
            host: String,
            port: u16,
            tls: SmtpTls,
            username: Option<String>,
            username_set: bool,
            from: String,
            to: Vec<String>,
        },
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    pub struct Config {
        pub id: String,
        pub name: String,
        pub enabled: bool,
        pub kind: Kind,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    pub struct View {
        pub config: Config,
        pub secret_set: bool,
    }
}

#[test]
fn mail_channel_frames_decode_to_the_current_types() {
    let current = PROTOCOL_VERSION;
    let request: Envelope = FrameCodec::decode(&fixture(current, "mail_channel_request")).unwrap();
    let Message::Request(request) = request.message else {
        panic!("expected a request");
    };
    assert_eq!(request.pillar, alerts::PILLAR);
    assert_eq!(
        FrameCodec::decode::<alerts::Command>(&request.body).unwrap(),
        alerts::Command::Configure(ConfigureCommand::UpsertChannel(mail_channel()))
    );

    let reply: Envelope = FrameCodec::decode(&fixture(current, "mail_channel_reply")).unwrap();
    assert_eq!(
        FrameCodec::decode::<alerts::Response>(reply_body(&reply)).unwrap(),
        alerts::Response::Channels(vec![mail_channel_view()])
    );
}

/// An older peer reads a mail channel that uses the new fields, and what it
/// sends back reads as the local network not being allowed.
#[test]
fn mail_channels_cross_to_and_from_a_peer_without_the_new_fields() {
    let old: before_mail_fields::View = FrameCodec::decode(&encode(&mail_channel_view())).unwrap();
    assert!(old.secret_set);

    let mut expected = mail_channel_view();
    expected.problem = None;
    if let ChannelKind::Smtp {
        allow_private_networks,
        ..
    } = &mut expected.config.kind
    {
        *allow_private_networks = false;
    }
    let resent = encode(&old);
    assert_eq!(
        FrameCodec::decode::<ChannelView>(&resent).unwrap(),
        expected
    );
    assert_eq!(
        encode(&expected),
        resent,
        "both fields stay off the wire at their defaults"
    );
}

/// The types as they were before `Request::defaulted` and
/// `JobView::deleted_items`, standing in for an older app or service.
mod before_defaulted_fields {
    use serde::{Deserialize, Serialize};
    use uplink_core::tier::PermissionTier;
    use uplink_proto::actions::{JobId, JobKind, JobProgress, JobState};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    pub struct Request {
        pub tier: PermissionTier,
        pub pillar: String,
        #[serde(with = "serde_bytes")]
        pub body: Vec<u8>,
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    pub struct JobView {
        pub id: JobId,
        pub kind: JobKind,
        pub state: JobState,
        #[serde(default)]
        pub progress: Option<JobProgress>,
        pub started_at_ms: i64,
        #[serde(default)]
        pub finished_at_ms: Option<i64>,
    }
}

/// An older service reads a request that names left-out fields, and a request
/// from an older app reads as naming none.
#[test]
fn requests_cross_to_and_from_a_peer_without_the_defaulted_list() {
    let mut off = mail_channel();
    if let ChannelKind::Smtp {
        allow_private_networks,
        ..
    } = &mut off.kind
    {
        *allow_private_networks = false;
    }
    let command = alerts::Command::Configure(ConfigureCommand::UpsertChannel(off));
    let mut request = Request::from_command(&command).unwrap();
    assert!(request.defaulted.is_some());

    let old: before_defaulted_fields::Request = FrameCodec::decode(&encode(&request)).unwrap();
    assert_eq!(
        FrameCodec::decode::<alerts::Command>(&old.body).unwrap(),
        command
    );

    request.defaulted = None;
    let resent = encode(&old);
    assert_eq!(FrameCodec::decode::<Request>(&resent).unwrap(), request);
    assert_eq!(
        encode(&request),
        resent,
        "an absent list stays off the wire"
    );
}

/// An older app reads a cancelled delete without its count, and a job from an
/// older service reads as one that does not know it.
#[test]
fn cancelled_deletes_cross_to_and_from_a_peer_without_the_count() {
    let mut job = cancelled_delete();
    let old: before_defaulted_fields::JobView = FrameCodec::decode(&encode(&job)).unwrap();
    assert_eq!(old.state, JobState::Cancelled);

    job.deleted_items = None;
    let resent = encode(&old);
    assert_eq!(FrameCodec::decode::<JobView>(&resent).unwrap(), job);
    assert_eq!(encode(&job), resent, "an absent count stays off the wire");
}

/// The status as it was before `install_overdue`, standing in for an older app
/// or service.
mod before_overdue_field {
    use serde::{Deserialize, Serialize};
    use uplink_proto::updates::{InstallFailure, InstallOutcome, InstallState, ReleaseInfo};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    pub enum Event {
        Status(UpdateStatus),
    }

    #[derive(Debug, PartialEq, Default, Serialize, Deserialize)]
    #[serde(default)]
    pub struct UpdateStatus {
        pub current: String,
        pub latest: Option<ReleaseInfo>,
        pub checked_at_unix_ms: Option<i64>,
        pub error: Option<String>,
        pub install: InstallState,
        pub install_failure: InstallFailure,
        pub last_install: Option<InstallOutcome>,
        pub install_supported: bool,
    }
}

/// An older app reads an overdue install as one that is running, and a status
/// from an older service reads as not overdue.
#[test]
fn overdue_installs_cross_to_and_from_a_peer_without_the_field() {
    let push: Envelope =
        FrameCodec::decode(&fixture(PROTOCOL_VERSION, "overdue_install_push")).unwrap();
    let Message::Event(push) = push.message else {
        panic!("expected an event push");
    };
    let before_overdue_field::Event::Status(old) = FrameCodec::decode(&push.body).unwrap();
    let mut status = overdue_install();
    assert_eq!(old.install, status.install);
    assert!(old.install_supported);

    status.install_overdue = false;
    let resent = encode(&old);
    assert_eq!(FrameCodec::decode::<UpdateStatus>(&resent).unwrap(), status);
    assert_eq!(
        encode(&status),
        resent,
        "the field stays off the wire at its default"
    );
}

/// A breakdown with only some figures (a Linux service before it reads
/// `/proc/meminfo` in full) decodes with the rest absent.
#[test]
fn a_partial_memory_breakdown_decodes_with_absent_figures() {
    #[derive(serde::Serialize)]
    struct Partial {
        total: u64,
        free: Option<u64>,
    }
    let body = encode(&Partial {
        total: 8_000,
        free: Some(6_000),
    });
    assert_eq!(
        FrameCodec::decode::<MemoryBreakdown>(&body).unwrap(),
        MemoryBreakdown {
            total: 8_000,
            free: Some(6_000),
            ..MemoryBreakdown::default()
        }
    );
}

/// A series list sent to a previous-version peer is byte for byte what the
/// previous release itself sent, so that release decodes it.
#[test]
fn the_shim_sends_previous_version_peers_what_they_can_decode() {
    let previous_reply: Envelope =
        FrameCodec::decode(&fixture(PREVIOUS_PROTOCOL_VERSION, "read_reply")).unwrap();
    let previous_body = reply_body(&previous_reply).to_vec();

    let current = Response::Ok {
        body: encode(&current_series()),
    };
    assert_ne!(reply_body_of(&current), previous_body.as_slice());

    let adapted =
        PeerCompat::new(PREVIOUS_PROTOCOL_VERSION).adapt_reply(resources::PILLAR, current);
    assert_eq!(reply_body_of(&adapted), previous_body.as_slice());

    let untouched = PeerCompat::new(PREVIOUS_PROTOCOL_VERSION).adapt_reply(
        resources::PILLAR,
        Response::Ok {
            body: previous_body.clone(),
        },
    );
    assert_eq!(reply_body_of(&untouched), previous_body.as_slice());
}

fn reply_body_of(response: &Response) -> &[u8] {
    match response {
        Response::Ok { body } => body,
        other => panic!("expected an Ok reply, got {other:?}"),
    }
}

/// The proxy test result as it was before `unsent`, standing in for an older
/// app or service.
mod before_unsent {
    use serde::{Deserialize, Serialize};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    pub struct ProxyTest {
        pub proxied: bool,
        pub problem: Option<String>,
    }
}

#[test]
fn proxy_test_results_cross_to_and_from_a_peer_without_unsent() {
    let old = before_unsent::ProxyTest {
        proxied: true,
        problem: Some("the proxy could not be reached".into()),
    };
    let current: agent::ProxyTest = FrameCodec::decode(&encode(&old)).unwrap();
    assert_eq!(current, proxy_test());
    assert_eq!(
        encode(&current),
        encode(&old),
        "the field stays off the wire at its default"
    );

    let unsent = agent::ProxyTest {
        unsent: true,
        ..proxy_test()
    };
    let read: before_unsent::ProxyTest = FrameCodec::decode(&encode(&unsent)).unwrap();
    assert_eq!(read, old);
    assert_eq!(
        FrameCodec::decode::<agent::ProxyTest>(&encode(&unsent)).unwrap(),
        unsent
    );
}
