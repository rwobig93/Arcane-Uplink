use uplink_proto::events::{EventListQuery, KindSetting, NEEDS_ELEVATION_TO_EXCLUDE_SYSTEM_FILES};
use uplink_proto::query::TimeRange;
use uplink_proto::transport::{PeerCredentials, UnixPeer, WindowsPeer};

use super::super::hub::test_support::{draft, Fixture};
use super::super::sink::EventDraft;
use super::*;

const WAIT: Duration = Duration::from_secs(5);
/// Longer than [`UNREAD_COUNT_MIN_INTERVAL`] plus a store round trip.
const QUIET: Duration = Duration::from_millis(800);

fn windows_user(sid: &str) -> RequestContext {
    RequestContext {
        peer: PeerCredentials::Windows(WindowsPeer {
            pid: 1,
            user_sid: sid.into(),
            is_local_system: false,
            is_elevated_admin: false,
            is_interactive: true,
        }),
        protocol_version: 1,
    }
}

fn unix_user(uid: u32) -> RequestContext {
    RequestContext {
        peer: PeerCredentials::Unix(UnixPeer {
            pid: Some(1),
            uid,
            gid: uid,
            process_start_time: None,
        }),
        protocol_version: 1,
    }
}

async fn service() -> (Fixture, EventsService) {
    let fixture = Fixture::open().await;
    let service = EventsService::new(fixture.hub.clone());
    (fixture, service)
}

async fn unread(service: &EventsService, ctx: &RequestContext) -> u32 {
    match service
        .handle(Command::Read(ReadCommand::UnreadCount), ctx)
        .await
        .expect("count")
    {
        Response::UnreadCount(count) => count,
        other => panic!("unexpected {other:?}"),
    }
}

async fn configure(
    service: &EventsService,
    ctx: &RequestContext,
    command: ConfigureCommand,
) -> Result<Response, RemoteError> {
    service.handle(Command::Configure(command), ctx).await
}

async fn next(rx: &mut mpsc::Receiver<Event>) -> Event {
    tokio::time::timeout(WAIT, rx.recv())
        .await
        .expect("event in time")
        .expect("subscription open")
}

async fn assert_quiet(rx: &mut mpsc::Receiver<Event>) {
    if let Ok(event) = tokio::time::timeout(QUIET, rx.recv()).await {
        panic!("expected nothing, got {event:?}");
    }
}

#[tokio::test]
async fn an_event_is_unread_for_every_user_and_is_published() {
    let (fixture, service) = service().await;
    let (alice, bob) = (windows_user("S-1-5-21-1-1001"), unix_user(1000));
    assert_eq!(unread(&service, &alice).await, 0);
    assert_eq!(unread(&service, &bob).await, 0);
    let mut stream = service.subscribe(Topic::Stream, &alice).await.expect("sub");

    let record = fixture
        .hub
        .record(draft(EventKind::InstallAdded))
        .await
        .expect("stored");

    assert_eq!(next(&mut stream).await, Event::Appended(record));
    assert_eq!(unread(&service, &alice).await, 1);
    assert_eq!(unread(&service, &bob).await, 1);
}

#[tokio::test]
async fn a_first_contact_user_starts_with_nothing_unread() {
    let (fixture, service) = service().await;
    fixture
        .hub
        .record(draft(EventKind::DeviceAdded))
        .await
        .expect("stored before the user ever connected");
    assert_eq!(unread(&service, &unix_user(1001)).await, 0);
}

#[tokio::test]
async fn users_have_independent_counts_and_subscriptions() {
    let (fixture, service) = service().await;
    let (alice, bob) = (
        windows_user("S-1-5-21-1-1001"),
        windows_user("S-1-5-21-1-1002"),
    );
    let mut alice_count = service
        .subscribe(Topic::UnreadCount, &alice)
        .await
        .expect("alice");
    let mut bob_count = service
        .subscribe(Topic::UnreadCount, &bob)
        .await
        .expect("bob");
    let mut bob_stream = service.subscribe(Topic::Stream, &bob).await.expect("bob");
    assert_eq!(next(&mut alice_count).await, Event::UnreadCount(0));
    assert_eq!(next(&mut bob_count).await, Event::UnreadCount(0));

    let record = fixture
        .hub
        .record(draft(EventKind::InstallUpdated))
        .await
        .expect("stored");
    assert_eq!(next(&mut alice_count).await, Event::UnreadCount(1));
    assert_eq!(next(&mut bob_count).await, Event::UnreadCount(1));
    assert_eq!(next(&mut bob_stream).await, Event::Appended(record.clone()));

    configure(
        &service,
        &alice,
        ConfigureCommand::MarkRead {
            ids: vec![record.id],
        },
    )
    .await
    .expect("mark");
    assert_eq!(next(&mut alice_count).await, Event::UnreadCount(0));
    assert_quiet(&mut bob_count).await;
    assert_quiet(&mut bob_stream).await;
    assert_eq!(unread(&service, &bob).await, 1);

    let listed = match service
        .handle(
            Command::Read(ReadCommand::List(EventListQuery::new(
                TimeRange::new(0, i64::MAX),
                10,
            ))),
            &bob,
        )
        .await
        .expect("list")
    {
        Response::Events(records) => records,
        other => panic!("unexpected {other:?}"),
    };
    assert!(!listed[0].read, "alice's read is not bob's");
}

#[tokio::test]
async fn mark_all_read_publishes_zero_to_every_session_of_that_user() {
    let (fixture, service) = service().await;
    let alice = unix_user(1000);
    let mut first = service
        .subscribe(Topic::UnreadCount, &alice)
        .await
        .expect("ui");
    let mut second = service
        .subscribe(Topic::UnreadCount, &alice)
        .await
        .expect("second session");
    let mut stream = service
        .subscribe(Topic::Stream, &alice)
        .await
        .expect("stream");
    assert_eq!(next(&mut first).await, Event::UnreadCount(0));
    assert_eq!(next(&mut second).await, Event::UnreadCount(0));

    let mut newest = 0;
    for kind in [EventKind::InstallAdded, EventKind::InstallRemoved] {
        newest = fixture.hub.record(draft(kind)).await.expect("stored").id;
    }
    for rx in [&mut first, &mut second] {
        let mut count = next(rx).await;
        if count == Event::UnreadCount(1) {
            count = next(rx).await;
        }
        assert_eq!(count, Event::UnreadCount(2));
    }
    assert!(matches!(next(&mut stream).await, Event::Appended(_)));
    assert!(matches!(next(&mut stream).await, Event::Appended(_)));

    configure(
        &service,
        &alice,
        ConfigureCommand::MarkAllRead { up_to_id: newest },
    )
    .await
    .expect("mark all");
    assert_eq!(next(&mut first).await, Event::UnreadCount(0));
    assert_eq!(next(&mut second).await, Event::UnreadCount(0));
    assert_eq!(next(&mut stream).await, Event::ReadStateChanged);
}

#[tokio::test]
async fn mark_unread_publishes_the_new_count_to_that_users_sessions() {
    let (fixture, service) = service().await;
    let (alice, bob) = (unix_user(1000), unix_user(1001));
    let mut first = service
        .subscribe(Topic::UnreadCount, &alice)
        .await
        .expect("ui");
    let mut second = service
        .subscribe(Topic::UnreadCount, &alice)
        .await
        .expect("second session");
    let mut stream = service
        .subscribe(Topic::Stream, &alice)
        .await
        .expect("stream");
    let mut bob_count = service
        .subscribe(Topic::UnreadCount, &bob)
        .await
        .expect("bob");
    for rx in [&mut first, &mut second, &mut bob_count] {
        assert_eq!(next(rx).await, Event::UnreadCount(0));
    }

    let record = fixture
        .hub
        .record(draft(EventKind::InstallAdded))
        .await
        .expect("stored");
    for rx in [&mut first, &mut second, &mut bob_count] {
        assert_eq!(next(rx).await, Event::UnreadCount(1));
    }
    assert_eq!(next(&mut stream).await, Event::Appended(record.clone()));
    configure(
        &service,
        &alice,
        ConfigureCommand::MarkAllRead {
            up_to_id: record.id,
        },
    )
    .await
    .expect("mark all");
    assert_eq!(next(&mut first).await, Event::UnreadCount(0));
    assert_eq!(next(&mut second).await, Event::UnreadCount(0));
    assert_eq!(next(&mut stream).await, Event::ReadStateChanged);

    let reply = configure(
        &service,
        &alice,
        ConfigureCommand::MarkUnread {
            ids: vec![record.id],
        },
    )
    .await
    .expect("mark unread");
    assert_eq!(reply, Response::Ack);
    assert_eq!(next(&mut first).await, Event::UnreadCount(1));
    assert_eq!(next(&mut second).await, Event::UnreadCount(1));
    assert_eq!(next(&mut stream).await, Event::ReadStateChanged);
    assert_quiet(&mut bob_count).await;
    assert_eq!(unread(&service, &alice).await, 1);
    assert_eq!(unread(&service, &bob).await, 1);
}

#[tokio::test]
async fn invalid_input_is_refused_with_bad_request() {
    let (_fixture, service) = service().await;
    let ctx = windows_user("S-1-5-21-1-1001");

    let mut settings = EventSettings::default();
    settings.system_files.ignore_paths.push(String::new());
    let err = configure(&service, &ctx, ConfigureCommand::SetSettings(settings))
        .await
        .expect_err("invalid settings");
    assert_eq!(err.code, ErrorCode::BadRequest);

    let err = configure(
        &service,
        &ctx,
        ConfigureCommand::MarkRead {
            ids: vec![1; MAX_MARK_READ_IDS + 1],
        },
    )
    .await
    .expect_err("too many ids");
    assert_eq!(err.code, ErrorCode::BadRequest);
    let err = configure(
        &service,
        &ctx,
        ConfigureCommand::MarkUnread {
            ids: vec![1; MAX_MARK_READ_IDS + 1],
        },
    )
    .await
    .expect_err("too many ids to mark unread");
    assert_eq!(err.code, ErrorCode::BadRequest);
    configure(
        &service,
        &ctx,
        ConfigureCommand::MarkUnread {
            ids: vec![1; MAX_MARK_READ_IDS],
        },
    )
    .await
    .expect("at the cap");

    let mut query = EventListQuery::new(TimeRange::new(0, 1), 10);
    query.kinds = vec![EventKind::DeviceAdded; MAX_LIST_KINDS + 1];
    let err = service
        .handle(Command::Read(ReadCommand::List(query)), &ctx)
        .await
        .expect_err("too many kinds");
    assert_eq!(err.code, ErrorCode::BadRequest);

    match configure(
        &service,
        &ctx,
        ConfigureCommand::SetSettings(EventSettings::default()),
    )
    .await
    .expect("valid settings")
    {
        Response::Settings(stored) => assert_eq!(stored, EventSettings::default()),
        other => panic!("unexpected {other:?}"),
    }
}

fn windows_peer(sid: &str, elevated: bool) -> RequestContext {
    RequestContext {
        peer: PeerCredentials::Windows(WindowsPeer {
            pid: 1,
            user_sid: sid.into(),
            is_local_system: false,
            is_elevated_admin: elevated,
            is_interactive: true,
        }),
        protocol_version: 1,
    }
}

/// Settings with one extra path in this host's path style.
fn with_extra_path(name: &str) -> EventSettings {
    let mut settings = EventSettings::default();
    settings.system_files.extra_paths.push(native_path(name));
    settings
}

fn native_path(name: &str) -> String {
    if cfg!(windows) {
        format!(r"C:\{name}")
    } else {
        format!("/{name}")
    }
}

/// Captures every formatted log line written while it is the default
/// subscriber on this thread.
#[derive(Clone, Default)]
struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn install(&self) -> tracing::subscriber::DefaultGuard {
        // With a single live dispatcher, tracing computes a new callsite's interest from the
        // registering thread's own default, so a parallel test without a subscriber caches
        // this callsite as disabled. A second permanent dispatcher forces it to consult
        // every dispatcher instead.
        static ANCHOR: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
        ANCHOR.get_or_init(|| {
            tracing::Dispatch::new(
                tracing_subscriber::fmt()
                    .with_writer(std::io::sink)
                    .with_max_level(tracing::Level::INFO)
                    .finish(),
            )
        });
        let writer = self.clone();
        let guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::INFO)
                .finish(),
        );
        // Another test may have cached this callsite as disabled while no subscriber was set.
        tracing::callsite::rebuild_interest_cache();
        guard
    }

    fn lines(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn system_files(setting: KindSetting) -> EventSettings {
    let mut settings = EventSettings::default();
    settings.kinds.insert(EventKind::SystemFileChanged, setting);
    settings
}

/// The silencing moves away from the default `Notify`.
const SILENCED: [KindSetting; 3] = [
    KindSetting::new(false, Criticality::Notify),
    KindSetting::new(true, Criticality::Event),
    KindSetting::new(true, Criticality::Log),
];

fn watch_paths(extra: &[&str], system_file_changed: Option<KindSetting>) -> ConfigureCommand {
    ConfigureCommand::SetWatchPaths(WatchGuard {
        system_files: Some(uplink_proto::events::SystemFileWatch {
            extra_paths: extra.iter().map(|name| native_path(name)).collect(),
            ignore_paths: Vec::new(),
        }),
        system_file_changed,
        excluded_mode: None,
        system_file_exclusions: None,
    })
}

/// Paths and silencing System file changed travel only through
/// `SetWatchPaths`, whoever sends `SetSettings`.
#[tokio::test]
async fn set_settings_refuses_paths_and_silencing_system_files_for_every_caller() {
    let (fixture, service) = service().await;
    let callers = [
        windows_peer("S-1-5-21-1-1001", false),
        windows_peer("S-1-5-21-1-1001", true),
        unix_user(1000),
    ];
    let mut ignored = EventSettings::default();
    ignored.system_files.ignore_paths.push(native_path("Data"));
    for ctx in &callers {
        for settings in [with_extra_path("Data"), ignored.clone()] {
            let err = configure(&service, ctx, ConfigureCommand::SetSettings(settings))
                .await
                .expect_err("paths need SetWatchPaths");
            assert_eq!(err.code, ErrorCode::BadRequest);
            assert_eq!(err.message, PATHS_NEED_SET_WATCH_PATHS);
        }
        for setting in SILENCED {
            let err = configure(
                &service,
                ctx,
                ConfigureCommand::SetSettings(system_files(setting)),
            )
            .await
            .expect_err("silencing system files needs SetWatchPaths");
            assert_eq!(err.code, ErrorCode::BadRequest);
            assert!(
                err.message.contains("System file changed")
                    && err.message.contains("SetWatchPaths"),
                "{}",
                err.message
            );
        }
    }
    assert_eq!(fixture.hub.settings(), EventSettings::default());

    let standard = &callers[0];
    let raised = system_files(KindSetting::new(true, Criticality::Alert));
    configure(
        &service,
        standard,
        ConfigureCommand::SetSettings(raised.clone()),
    )
    .await
    .expect("raising system files needs no elevation");
    assert_eq!(fixture.hub.settings(), raised);
    let err = configure(
        &service,
        standard,
        ConfigureCommand::SetSettings(EventSettings::default()),
    )
    .await
    .expect_err("lowering system files back to the default needs SetWatchPaths");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert_eq!(fixture.hub.settings(), raised);

    let mut off = system_files(KindSetting::new(false, Criticality::Notify));
    configure(
        &service,
        &callers[1],
        ConfigureCommand::SetWatchPaths(WatchGuard {
            system_files: None,
            system_file_changed: off.kinds.get(&EventKind::SystemFileChanged).copied(),
            excluded_mode: None,
            system_file_exclusions: None,
        }),
    )
    .await
    .expect("elevated");
    assert_eq!(fixture.hub.settings(), off);
    off.kinds.insert(
        EventKind::SystemFileChanged,
        KindSetting::new(true, Criticality::Notify),
    );
    configure(
        &service,
        standard,
        ConfigureCommand::SetSettings(off.clone()),
    )
    .await
    .expect("turning system files back on needs no elevation");
    assert_eq!(fixture.hub.settings(), off);
}

#[tokio::test]
async fn set_watch_paths_needs_an_elevated_windows_token() {
    let (fixture, service) = service().await;
    let standard = windows_peer("S-1-5-21-1-1001", false);
    let elevated = windows_peer("S-1-5-21-1-1001", true);

    let err = configure(&service, &standard, watch_paths(&["Data"], None))
        .await
        .expect_err("paths need elevation");
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert_ne!(
        err.message,
        crate::authz::NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES
    );
    for setting in SILENCED {
        let err = configure(&service, &standard, watch_paths(&[], Some(setting)))
            .await
            .expect_err("silencing needs elevation");
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert_eq!(
            err.message,
            crate::authz::NEEDS_ELEVATION_TO_SILENCE_SYSTEM_FILES
        );
    }
    configure(&service, &standard, watch_paths(&[], None))
        .await
        .expect_err("the command itself is privileged");
    assert_eq!(fixture.hub.settings(), EventSettings::default());

    configure(&service, &elevated, watch_paths(&["Data"], None))
        .await
        .expect("an elevated administrator may add a path");
    assert_eq!(fixture.hub.settings(), with_extra_path("Data"));
    let silenced = KindSetting::new(true, Criticality::Log);
    configure(
        &service,
        &elevated,
        ConfigureCommand::SetWatchPaths(WatchGuard {
            system_files: None,
            system_file_changed: Some(silenced),
            excluded_mode: None,
            system_file_exclusions: None,
        }),
    )
    .await
    .expect("an elevated administrator may lower system files");
    let stored = fixture.hub.settings();
    assert_eq!(stored.system_files, with_extra_path("Data").system_files);
    assert_eq!(stored.effective(&EventKind::SystemFileChanged), silenced);
}

/// The settings an older UI sends back carry the stored paths and the
/// stored System file changed setting unchanged, so it keeps working.
#[tokio::test]
async fn set_settings_with_the_stored_paths_and_system_files_is_accepted() {
    let (fixture, service) = service().await;
    let lowered = KindSetting::new(true, Criticality::Event);
    configure(
        &service,
        &windows_peer("S-1-5-21-1-1001", true),
        watch_paths(&["Data"], Some(lowered)),
    )
    .await
    .expect("elevated");
    let mut resent = fixture.hub.settings();
    resent.kinds.insert(
        EventKind::InstallAdded,
        KindSetting::new(false, Criticality::Notify),
    );
    resent.network_throughput.inbound.threshold_mbps = 250;
    for ctx in [windows_peer("S-1-5-21-1-1002", false), unix_user(1000)] {
        configure(
            &service,
            &ctx,
            ConfigureCommand::SetSettings(resent.clone()),
        )
        .await
        .expect("nothing reserved for SetWatchPaths changed");
        assert_eq!(fixture.hub.settings(), resent);
    }
}

#[tokio::test]
async fn remote_device_and_pseudo_paths_are_bad_requests_even_when_elevated() {
    let (fixture, service) = service().await;
    let elevated = windows_peer("S-1-5-21-1-1001", true);
    let refused: &[&str] = if cfg!(windows) {
        &[r"\\attacker@80\x", r"\\?\UNC\host\share", r"\\.\pipe\x"]
    } else {
        &["/proc/1/environ", "/dev/sda", "/etc/../sys"]
    };
    for path in refused {
        let system_files = uplink_proto::events::SystemFileWatch {
            extra_paths: vec![(*path).into()],
            ignore_paths: Vec::new(),
        };
        let settings = EventSettings {
            system_files: system_files.clone(),
            ..EventSettings::default()
        };
        let guard = WatchGuard {
            system_files: Some(system_files),
            system_file_changed: None,
            excluded_mode: None,
            system_file_exclusions: None,
        };
        for command in [
            ConfigureCommand::SetSettings(settings),
            ConfigureCommand::SetWatchPaths(guard),
        ] {
            let err = configure(&service, &elevated, command)
                .await
                .expect_err("refused path");
            assert_eq!(err.code, ErrorCode::BadRequest, "{path}");
        }
    }
    assert_eq!(fixture.hub.settings(), EventSettings::default());
}

#[tokio::test]
async fn an_unelevated_windows_user_may_make_the_log_louder() {
    let (fixture, service) = service().await;
    let standard = windows_peer("S-1-5-21-1-1001", false);
    let mut louder = EventSettings::default();
    louder.kinds.insert(
        EventKind::InstallAdded,
        KindSetting::new(true, Criticality::Alert),
    );
    louder.kinds.insert(
        EventKind::DeviceAdded,
        KindSetting::new(true, Criticality::Notify),
    );
    louder.network_throughput.combined.threshold_mbps = 900;
    configure(
        &service,
        &standard,
        ConfigureCommand::SetSettings(louder.clone()),
    )
    .await
    .expect("raising and the threshold need no elevation");
    assert_eq!(fixture.hub.settings(), louder);
    configure(
        &service,
        &standard,
        ConfigureCommand::MarkAllRead { up_to_id: 1 },
    )
    .await
    .expect("read state needs no elevation");
    configure(
        &service,
        &standard,
        ConfigureCommand::MarkUnread { ids: vec![1] },
    )
    .await
    .expect("unread state needs no elevation");
}

#[tokio::test]
async fn an_unelevated_windows_user_may_quieten_ordinary_kinds_and_is_audited() {
    let (fixture, service) = service().await;
    let captured = Captured::default();
    let _guard = captured.install();
    let standard = windows_peer("S-1-5-21-1-1002", false);
    let mut quieter = EventSettings::default();
    quieter.kinds.insert(
        EventKind::InstallAdded,
        KindSetting::new(false, Criticality::Notify),
    );
    quieter.kinds.insert(
        EventKind::InstallUpdated,
        KindSetting::new(true, Criticality::Log),
    );
    quieter.network_throughput.combined.threshold_mbps = 900;
    configure(
        &service,
        &standard,
        ConfigureCommand::SetSettings(quieter.clone()),
    )
    .await
    .expect("turning off and lowering an ordinary kind need no elevation");
    assert_eq!(fixture.hub.settings(), quieter);

    let audit: Vec<String> = captured
        .lines()
        .into_iter()
        .filter(|line| line.contains("event settings changed over ipc"))
        .collect();
    assert_eq!(audit.len(), 1, "{audit:?}");
    let line = &audit[0];
    assert!(line.contains("win:S-1-5-21-1-1002"), "{line}");
    assert!(line.contains("LocalSetting"), "{line}");
    assert!(line.contains("disabled [install_added]"), "{line}");
    assert!(
        line.contains("criticality lowered [install_updated Notify->Log]"),
        "{line}"
    );
}

/// Linux applies polkit in the dispatcher (`auth_admin` for the
/// `Privileged` `SetWatchPaths`), so a request that reaches the pillar is
/// not asked again.
#[tokio::test]
async fn a_linux_caller_changes_paths_through_set_watch_paths() {
    let (fixture, service) = service().await;
    configure(&service, &unix_user(1000), watch_paths(&["data"], None))
        .await
        .expect("admitted by the dispatcher");
    assert_eq!(fixture.hub.settings(), with_extra_path("data"));
}

#[tokio::test]
async fn a_burst_of_appends_collapses_into_one_recount() {
    let (fixture, service) = service().await;
    let alice = unix_user(1000);
    let mut count = service
        .subscribe(Topic::UnreadCount, &alice)
        .await
        .expect("sub");
    assert_eq!(next(&mut count).await, Event::UnreadCount(0));

    let started = std::time::Instant::now();
    for index in 0..5 {
        fixture
            .hub
            .record(EventDraft {
                ts_unix_ms: 1_000 + index,
                ..draft(EventKind::InstallAdded)
            })
            .await
            .expect("stored");
    }
    // A slow burst spans more than one interval, each allowed its own recount.
    let intervals = started.elapsed().as_millis() / UNREAD_COUNT_MIN_INTERVAL.as_millis();

    let mut seen = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(QUIET, count.recv()).await {
        seen.push(event);
    }
    assert_eq!(seen.last(), Some(&Event::UnreadCount(5)), "{seen:?}");
    assert!(
        seen.len() as u128 <= 2 + intervals,
        "one recount per interval: {seen:?}"
    );
}

#[tokio::test]
async fn a_lagging_stream_subscriber_is_told_to_refresh_read_state() {
    let (fixture, service) = service().await;
    let alice = unix_user(1000);
    let mut stream = service.subscribe(Topic::Stream, &alice).await.expect("sub");
    let other = UserKey("unix:2000".into());
    for _ in 0..200 {
        fixture.hub.read_state_changed(&other);
    }
    assert_eq!(next(&mut stream).await, Event::ReadStateChanged);
}
#[tokio::test]
async fn a_subscriber_that_misses_appended_events_is_told_to_reload_and_counted() {
    let (fixture, service) = service().await;
    let alice = unix_user(1000);
    let mut stream = service.subscribe(Topic::Stream, &alice).await.expect("sub");
    // Let the forwarding task park on the broadcast before flooding it.
    tokio::task::yield_now().await;
    for _ in 0..200 {
        fixture
            .hub
            .record(draft(EventKind::InstallAdded))
            .await
            .expect("stored");
    }
    let mut saw_reload = false;
    while let Ok(Some(event)) = tokio::time::timeout(QUIET, stream.recv()).await {
        saw_reload |= event == Event::ReadStateChanged;
    }
    assert!(saw_reload);
    assert!(service.stream_lagged_total() > 0);
}

#[tokio::test]
async fn an_accepted_change_writes_one_audit_line_without_path_values() {
    let (_fixture, service) = service().await;
    let captured = Captured::default();
    let _guard = captured.install();
    let elevated = windows_peer("S-1-5-21-1-1001", true);
    configure(
        &service,
        &elevated,
        watch_paths(
            &["Secret-Folder-Name"],
            Some(KindSetting::new(false, Criticality::Log)),
        ),
    )
    .await
    .expect("stored");

    let audit: Vec<String> = captured
        .lines()
        .into_iter()
        .filter(|line| line.contains("event settings changed over ipc"))
        .collect();
    assert_eq!(audit.len(), 1, "{audit:?}");
    let line = &audit[0];
    assert!(line.contains("INFO"), "{line}");
    assert!(line.contains("win:S-1-5-21-1-1001"), "{line}");
    assert!(line.contains("Privileged"), "{line}");
    assert!(line.contains("extra_paths changed (1 entries)"), "{line}");
    assert!(line.contains("disabled [system_file_changed]"), "{line}");
    assert!(
        line.contains("criticality lowered [system_file_changed Notify->Log]"),
        "{line}"
    );
    assert!(!line.contains("Secret-Folder-Name"), "{line}");
}

#[test]
fn a_settings_change_lists_sections_and_kinds() {
    let current = EventSettings::default();
    assert_eq!(
        SettingsChange::between(&current, &current).to_string(),
        "no changes"
    );
    let mut requested = current.clone();
    requested.kinds.insert(
        EventKind::DeviceRemoved,
        KindSetting::new(true, Criticality::Alert),
    );
    requested.network_throughput.combined.threshold_mbps = 750;
    requested.system_files.ignore_paths = vec!["/a".into(), "/b".into()];
    let change = SettingsChange::between(&current, &requested);
    assert_eq!(change.ignore_paths, Some(2));
    assert_eq!(change.extra_paths, None);
    assert!(change.disabled.is_empty() && change.lowered.is_empty());
    assert_eq!(
        change.to_string(),
        "ignore_paths changed (2 entries); criticality raised [device_removed Log->Alert]; \
         combined throughput threshold 1000->750 Mbps"
    );
}

#[test]
fn a_throughput_change_names_the_direction_that_changed() {
    let current = EventSettings::default();
    let mut requested = current.clone();
    requested.network_throughput.inbound.threshold_mbps = 300;
    requested.network_throughput.outbound.enabled = false;
    let change = SettingsChange::between(&current, &requested);
    assert_eq!(
        change.to_string(),
        "inbound throughput threshold 500->300 Mbps; outbound throughput disabled"
    );
    assert_eq!(change.throughput.len(), 2);
    assert_eq!(change.throughput[0].0, ThroughputDirection::Inbound);
}

fn exclusion(id: &str) -> uplink_proto::events::EntityExclusion {
    uplink_proto::events::EntityExclusion::new(
        id,
        format!("Secret-App-{id}"),
        Some(format!(r"C:\Secret-Folder\{id}.exe")),
    )
}

#[test]
fn an_exclusion_change_counts_entries_and_names_no_app() {
    let kind = EventKind::NetworkThroughput;
    let current = EventSettings::default()
        .with_exclusion(&kind, exclusion("app-1"))
        .with_exclusion(&kind, exclusion("app-2"));
    let requested = current
        .without_exclusion(&kind, "app-1")
        .with_exclusion(&kind, exclusion("app-3"))
        .with_exclusion(&kind, exclusion("app-4"));
    let change = SettingsChange::between(&current, &requested);
    assert_eq!(change.exclusions, [(kind.clone(), 2, 1, 0)]);
    let line = change.to_string();
    assert_eq!(line, "exclusions network_throughput +2 -1 ~0");
    assert!(!line.contains("Secret") && !line.contains("app-"), "{line}");

    assert_eq!(
        SettingsChange::between(&current, &EventSettings::default()).to_string(),
        "exclusions network_throughput +0 -2 ~0"
    );
    assert!(SettingsChange::between(&current, &current)
        .exclusions
        .is_empty());
}

#[test]
fn editing_an_exclusion_pattern_counts_as_changed_and_names_no_pattern() {
    let kind = EventKind::NetworkThroughput;
    let current = EventSettings::default()
        .with_exclusion(&kind, exclusion("app-1"))
        .with_exclusion(&kind, exclusion("app-2").with_pattern("^/Secret-Old$"));
    let mut requested = current.clone();
    let mut list = requested.exclusions_for(&kind).clone();
    assert!(list.set_pattern("app-2", Some("^/Secret-New$".into())));
    requested.exclusions.insert(kind.clone(), list);

    let change = SettingsChange::between(&current, &requested);
    assert_eq!(change.exclusions, [(kind.clone(), 0, 0, 1)]);
    let line = change.to_string();
    assert_eq!(line, "exclusions network_throughput +0 -0 ~1");
    assert!(!line.contains("Secret"), "{line}");

    let mut cleared = requested.clone();
    let mut list = cleared.exclusions_for(&kind).clone();
    assert!(list.set_pattern("app-1", Some("^/a$".into())));
    assert!(list.set_pattern("app-2", None));
    cleared.exclusions.insert(kind.clone(), list);
    assert_eq!(
        SettingsChange::between(&requested, &cleared).exclusions,
        [(kind, 0, 0, 2)],
        "adding or dropping a pattern is a change too"
    );
}

#[tokio::test]
async fn an_unelevated_user_may_exclude_an_app_and_is_audited_by_count() {
    let (fixture, service) = service().await;
    let captured = Captured::default();
    let _guard = captured.install();
    let standard = windows_peer("S-1-5-21-1-1003", false);
    let excluded =
        EventSettings::default().with_exclusion(&EventKind::NetworkThroughput, exclusion("app-1"));
    configure(
        &service,
        &standard,
        ConfigureCommand::SetSettings(excluded.clone()),
    )
    .await
    .expect("an exclusion needs no elevation");
    assert_eq!(fixture.hub.settings(), excluded);
    configure(
        &service,
        &unix_user(1000),
        ConfigureCommand::SetSettings(EventSettings::default()),
    )
    .await
    .expect("removing it needs no elevation either");
    assert_eq!(fixture.hub.settings(), EventSettings::default());

    let audit: Vec<String> = captured
        .lines()
        .into_iter()
        .filter(|line| line.contains("event settings changed over ipc"))
        .collect();
    assert_eq!(audit.len(), 2, "{audit:?}");
    assert!(audit[0].contains("LocalSetting"), "{}", audit[0]);
    assert!(
        audit[0].contains("exclusions network_throughput +1 -0"),
        "{}",
        audit[0]
    );
    assert!(
        audit[1].contains("exclusions network_throughput +0 -1"),
        "{}",
        audit[1]
    );
    assert!(
        audit.iter().all(|line| !line.contains("Secret")),
        "{audit:?}"
    );
}

#[tokio::test]
async fn exclusions_for_system_file_changed_are_a_bad_request_for_every_caller() {
    let (fixture, service) = service().await;
    let mut settings = EventSettings::default();
    settings.exclusions.insert(
        EventKind::SystemFileChanged,
        [exclusion("app-1")].into_iter().collect(),
    );
    assert_eq!(settings.validate(), Ok(()), "valid, but reserved");
    for ctx in [
        windows_peer("S-1-5-21-1-1001", false),
        windows_peer("S-1-5-21-1-1001", true),
        unix_user(1000),
    ] {
        let err = configure(
            &service,
            &ctx,
            ConfigureCommand::SetSettings(settings.clone()),
        )
        .await
        .expect_err("needs SetWatchPaths");
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(err.message, SYSTEM_FILE_EXCLUSIONS_NEED_SET_WATCH_PATHS);
    }
    let unknown = EventSettings::default().with_exclusion(
        &EventKind::NetworkThroughput,
        uplink_proto::events::EntityExclusion::new(
            uplink_core::identity::UNKNOWN_PROCESS_ID,
            "Unknown process",
            None,
        ),
    );
    let err = configure(
        &service,
        &unix_user(1000),
        ConfigureCommand::SetSettings(unknown),
    )
    .await
    .expect_err("the shared unknown process cannot be excluded");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert_eq!(fixture.hub.settings(), EventSettings::default());
}

#[test]
fn an_ignore_system_change_names_the_kind() {
    let current = EventSettings::default();
    let mut requested = current.clone();
    requested.network_first_seen.ignore_system_services = false;
    let change = SettingsChange::between(&current, &requested);
    assert_eq!(
        change.ignore_system,
        [(EventKind::NetworkServiceFirstSeen, false)]
    );
    assert_eq!(
        change.to_string(),
        format!(
            "{} ignore system processes off",
            EventKind::NetworkServiceFirstSeen.id()
        )
    );
    assert_eq!(
        SettingsChange::between(&requested, &current).to_string(),
        format!(
            "{} ignore system processes on",
            EventKind::NetworkServiceFirstSeen.id()
        )
    );
}

fn with_mode(settings: &EventSettings, excluded_mode: ExcludedMode) -> EventSettings {
    EventSettings {
        excluded_mode,
        ..settings.clone()
    }
}

/// Settings excluding one entry from System file changed. `SetSettings` may
/// not add it, so tests store it directly as `SetWatchPaths` would have.
fn excluding_system_files() -> EventSettings {
    let mut settings = EventSettings::default();
    settings.exclusions.insert(
        EventKind::SystemFileChanged,
        [exclusion("file-1")].into_iter().collect(),
    );
    settings
}

/// A service over a hub whose stored settings are `stored`, saved without
/// validation.
async fn service_storing(stored: &EventSettings) -> (Fixture, EventsService) {
    use super::super::hub::SETTINGS_NAME;
    use uplink_collectors::service::settings_key;
    let fixture = Fixture::open().await;
    fixture
        .settings
        .save_typed(&settings_key(PILLAR, SETTINGS_NAME), stored)
        .await
        .expect("save");
    let hub = Fixture::hub(&fixture.temp, &fixture.settings, &fixture.alerts).await;
    assert_eq!(&hub.settings(), stored);
    let service = EventsService::new(hub.clone());
    (Fixture { hub, ..fixture }, service)
}

#[test]
fn an_excluded_mode_change_is_audited_and_notes_system_file_exclusions() {
    let current = EventSettings::default();
    let ignore = with_mode(&current, ExcludedMode::Ignore);
    let change = SettingsChange::between(&current, &ignore);
    assert_eq!(
        change.excluded_mode,
        Some((ExcludedMode::Log, ExcludedMode::Ignore))
    );
    assert!(!change.system_file_exclusions);
    assert_eq!(change.to_string(), "excluded mode log->ignore");
    assert_eq!(
        SettingsChange::between(&ignore, &current).to_string(),
        "excluded mode ignore->log"
    );
    assert_eq!(
        SettingsChange::between(&ignore, &ignore).excluded_mode,
        None
    );

    let guarded = excluding_system_files();
    assert!(SettingsChange::between(&guarded, &current).system_file_exclusions);
    assert!(SettingsChange::between(&current, &guarded).system_file_exclusions);
    assert!(SettingsChange::between(&guarded, &guarded).system_file_exclusions);
}

#[test]
fn set_settings_reserves_a_mode_switch_only_while_system_files_have_exclusions() {
    let plain = EventSettings::default();
    let guarded = excluding_system_files();
    for (current, requested) in [
        (&guarded, with_mode(&guarded, ExcludedMode::Ignore)),
        (&with_mode(&guarded, ExcludedMode::Ignore), guarded.clone()),
        (&guarded, with_mode(&plain, ExcludedMode::Ignore)),
        (&plain, with_mode(&guarded, ExcludedMode::Ignore)),
    ] {
        let change = SettingsChange::between(current, &requested);
        let err = EventsService::reserved_for_watch_paths(&change).expect_err("reserved");
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(err.message, EXCLUDED_MODE_NEEDS_SET_WATCH_PATHS, "{change}");
    }
    for (current, requested) in [
        (&plain, with_mode(&plain, ExcludedMode::Ignore)),
        (&with_mode(&plain, ExcludedMode::Ignore), plain.clone()),
        (&guarded, guarded.clone()),
    ] {
        let change = SettingsChange::between(current, &requested);
        assert!(
            EventsService::reserved_for_watch_paths(&change).is_ok(),
            "{change}"
        );
    }
}

#[tokio::test]
async fn an_unelevated_user_may_switch_the_mode_without_system_file_exclusions() {
    let (fixture, service) = service().await;
    let captured = Captured::default();
    let _guard = captured.install();
    let ignore = with_mode(&EventSettings::default(), ExcludedMode::Ignore);
    configure(
        &service,
        &windows_peer("S-1-5-21-1-1004", false),
        ConfigureCommand::SetSettings(ignore.clone()),
    )
    .await
    .expect("an ordinary setting");
    assert_eq!(fixture.hub.settings(), ignore);
    configure(
        &service,
        &unix_user(1000),
        ConfigureCommand::SetSettings(EventSettings::default()),
    )
    .await
    .expect("and back");
    assert_eq!(fixture.hub.settings(), EventSettings::default());

    let audit: Vec<String> = captured
        .lines()
        .into_iter()
        .filter(|line| line.contains("event settings changed over ipc"))
        .collect();
    assert_eq!(audit.len(), 2, "{audit:?}");
    assert!(audit[0].contains("LocalSetting"), "{}", audit[0]);
    assert!(
        audit[0].contains("excluded mode log->ignore"),
        "{}",
        audit[0]
    );
    assert!(
        audit[1].contains("excluded mode ignore->log"),
        "{}",
        audit[1]
    );
}

#[tokio::test]
async fn set_settings_refuses_a_mode_switch_while_system_files_have_exclusions() {
    let guarded = excluding_system_files();
    let (fixture, service) = service_storing(&guarded).await;
    let switched = with_mode(&EventSettings::default(), ExcludedMode::Ignore);
    for ctx in [
        windows_peer("S-1-5-21-1-1001", false),
        windows_peer("S-1-5-21-1-1001", true),
        unix_user(1000),
    ] {
        let err = configure(
            &service,
            &ctx,
            ConfigureCommand::SetSettings(switched.clone()),
        )
        .await
        .expect_err("needs SetWatchPaths");
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert_eq!(err.message, EXCLUDED_MODE_NEEDS_SET_WATCH_PATHS);
    }
    assert_eq!(fixture.hub.settings(), guarded);
}

#[tokio::test]
async fn set_watch_paths_switches_the_mode_only_for_an_elevated_token() {
    let (fixture, service) = service().await;
    let captured = Captured::default();
    let _guard = captured.install();
    let guard = |mode| {
        ConfigureCommand::SetWatchPaths(WatchGuard {
            excluded_mode: Some(mode),
            ..WatchGuard::default()
        })
    };

    let err = configure(
        &service,
        &windows_peer("S-1-5-21-1-1001", false),
        guard(ExcludedMode::Ignore),
    )
    .await
    .expect_err("needs elevation");
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert_eq!(fixture.hub.settings(), EventSettings::default());

    configure(
        &service,
        &windows_peer("S-1-5-21-1-1001", true),
        guard(ExcludedMode::Ignore),
    )
    .await
    .expect("elevated");
    assert_eq!(
        fixture.hub.settings(),
        with_mode(&EventSettings::default(), ExcludedMode::Ignore)
    );

    let audit: Vec<String> = captured
        .lines()
        .into_iter()
        .filter(|line| line.contains("event settings changed over ipc"))
        .collect();
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert!(audit[0].contains("Privileged"), "{}", audit[0]);
    assert!(
        audit[0].contains("excluded mode log->ignore"),
        "{}",
        audit[0]
    );
}

fn file_exclusion(name: &str) -> uplink_proto::events::EntityExclusion {
    uplink_proto::events::EntityExclusion::new(
        format!("file-{name}"),
        name,
        Some(format!("/etc/Secret-{name}")),
    )
    .with_pattern(format!("^/etc/Secret\\-{name}$"))
}

fn with_system_file_exclusions(
    settings: &EventSettings,
    entries: &[uplink_proto::events::EntityExclusion],
) -> EventSettings {
    let mut settings = settings.clone();
    settings.exclusions.remove(&EventKind::SystemFileChanged);
    if !entries.is_empty() {
        settings.exclusions.insert(
            EventKind::SystemFileChanged,
            entries.iter().cloned().collect(),
        );
    }
    settings
}

#[tokio::test]
async fn set_settings_refuses_any_system_file_exclusion_change_for_every_caller() {
    let stored = with_system_file_exclusions(&EventSettings::default(), &[file_exclusion("hosts")]);
    let (fixture, service) = service_storing(&stored).await;
    let added = with_system_file_exclusions(
        &stored,
        &[file_exclusion("hosts"), file_exclusion("passwd")],
    );
    let removed = with_system_file_exclusions(&stored, &[]);
    let edited = with_system_file_exclusions(
        &stored,
        &[file_exclusion("hosts").with_pattern("^/etc/Secret\\-hosts.*$")],
    );
    for (requested, counts) in [
        (&added, "+1 -0 ~0"),
        (&removed, "+0 -1 ~0"),
        (&edited, "+0 -0 ~1"),
    ] {
        let change = SettingsChange::between(&stored, requested);
        assert_eq!(
            ConsentPolicy::event_change_class(&change),
            crate::authz::ConsentClass::Privileged,
            "{change}"
        );
        assert_eq!(
            change.to_string(),
            format!("exclusions system_file_changed {counts}")
        );
        for ctx in [
            windows_peer("S-1-5-21-1-1001", false),
            windows_peer("S-1-5-21-1-1001", true),
            unix_user(1000),
        ] {
            let err = configure(
                &service,
                &ctx,
                ConfigureCommand::SetSettings(requested.clone()),
            )
            .await
            .expect_err("needs SetWatchPaths");
            assert_eq!(err.code, ErrorCode::BadRequest, "{change}");
            assert_eq!(err.message, SYSTEM_FILE_EXCLUSIONS_NEED_SET_WATCH_PATHS);
        }
    }
    assert_eq!(fixture.hub.settings(), stored);
}

#[tokio::test]
async fn set_settings_keeping_the_system_file_exclusions_may_change_other_kinds() {
    let stored = with_system_file_exclusions(&EventSettings::default(), &[file_exclusion("hosts")]);
    let (fixture, service) = service_storing(&stored).await;
    let captured = Captured::default();
    let _guard = captured.install();
    let other_kind = stored.with_exclusion(&EventKind::NetworkThroughput, exclusion("app-1"));
    configure(
        &service,
        &windows_peer("S-1-5-21-1-1005", false),
        ConfigureCommand::SetSettings(other_kind.clone()),
    )
    .await
    .expect("an ordinary setting");
    assert_eq!(fixture.hub.settings(), other_kind);
    let mut louder = other_kind.clone();
    louder.kinds.insert(
        EventKind::InstallAdded,
        KindSetting::new(true, Criticality::Alert),
    );
    configure(
        &service,
        &unix_user(1000),
        ConfigureCommand::SetSettings(louder.clone()),
    )
    .await
    .expect("the list is kept");
    assert_eq!(fixture.hub.settings(), louder);
    assert_eq!(
        fixture
            .hub
            .settings()
            .exclusions_for(&EventKind::SystemFileChanged),
        stored.exclusions_for(&EventKind::SystemFileChanged)
    );

    let audit: Vec<String> = captured
        .lines()
        .into_iter()
        .filter(|line| line.contains("event settings changed over ipc"))
        .collect();
    assert_eq!(audit.len(), 2, "{audit:?}");
    assert!(
        audit.iter().all(|line| line.contains("LocalSetting")),
        "{audit:?}"
    );
    assert!(
        audit[0].contains("exclusions network_throughput +1 -0 ~0"),
        "{}",
        audit[0]
    );
    assert!(
        audit
            .iter()
            .all(|line| !line.contains("system_file_changed")),
        "{audit:?}"
    );
}

#[tokio::test]
async fn set_watch_paths_changes_system_file_exclusions_only_for_an_elevated_token() {
    let stored = with_system_file_exclusions(
        &with_mode(&EventSettings::default(), ExcludedMode::Ignore),
        &[file_exclusion("hosts"), file_exclusion("group")],
    );
    let (fixture, service) = service_storing(&stored).await;
    let captured = Captured::default();
    let _guard = captured.install();
    let replacement: uplink_proto::events::ExclusionList = [
        file_exclusion("hosts").with_pattern("^/etc/Secret\\-hosts.*$"),
        file_exclusion("passwd"),
        file_exclusion("shadow"),
    ]
    .into_iter()
    .collect();
    let guard = |list: ExclusionList| {
        ConfigureCommand::SetWatchPaths(WatchGuard {
            system_file_exclusions: Some(list),
            ..WatchGuard::default()
        })
    };

    let err = configure(
        &service,
        &windows_peer("S-1-5-21-1-1001", false),
        guard(replacement.clone()),
    )
    .await
    .expect_err("needs elevation");
    assert_eq!(err.code, ErrorCode::PermissionDenied);
    assert_eq!(err.message, NEEDS_ELEVATION_TO_EXCLUDE_SYSTEM_FILES);
    assert_eq!(fixture.hub.settings(), stored);

    let invalid: ExclusionList = [file_exclusion("bad").with_pattern("(unclosed")]
        .into_iter()
        .collect();
    let err = configure(
        &service,
        &windows_peer("S-1-5-21-1-1001", true),
        guard(invalid),
    )
    .await
    .expect_err("validated like SetSettings");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert_eq!(fixture.hub.settings(), stored);

    configure(
        &service,
        &windows_peer("S-1-5-21-1-1001", true),
        guard(replacement.clone()),
    )
    .await
    .expect("elevated");
    let applied = fixture.hub.settings();
    assert_eq!(
        applied.exclusions_for(&EventKind::SystemFileChanged),
        &replacement
    );
    assert_eq!(
        applied.excluded_mode,
        ExcludedMode::Ignore,
        "the guard changes only the list"
    );

    let audit: Vec<String> = captured
        .lines()
        .into_iter()
        .filter(|line| line.contains("event settings changed over ipc"))
        .collect();
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert!(audit[0].contains("Privileged"), "{}", audit[0]);
    assert!(
        audit[0].contains("exclusions system_file_changed +2 -1 ~1"),
        "{}",
        audit[0]
    );
    assert!(!audit[0].contains("Secret"), "{}", audit[0]);
}
