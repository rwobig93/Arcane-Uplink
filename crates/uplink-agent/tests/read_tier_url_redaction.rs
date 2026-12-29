//! A service check's HTTP URL is write-only over every `Read`-tier
//! surface - the reachability backend, the IPC transport and the local REST
//! API - while the agent keeps and uses the full URL, and an edit that does
//! not touch the URL preserves it exactly.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uplink_agent::alerts::secrets::FileSecretStore;
use uplink_agent::authz::{Authorizer, AuthzDecision};
use uplink_agent::host::AgentHost;
use uplink_agent::local_api::control::LocalApiControl;
use uplink_agent::runtime::{PillarFactories, Runtime, RuntimeConfig};
use uplink_collectors::error::PersistError;
use uplink_collectors::reachability::common::{
    HopSeries, PingOptions, PingSeries, ProbeError, ProbeMode, ProbeModes, ProbePersistence,
    Prober, ResolvedTarget, TraceOptions,
};
use uplink_collectors::reachability::service::{
    EngineConfig, EngineDeps, ReachabilityBackend, ReachabilityCollector, ReachabilityEngine,
};
use uplink_collectors::service::{
    AlertSink, BackendContext, MemorySettingsStore, NoEnrichment, PillarBackend,
    PillarBuildContext, PillarParts, SettingsStore,
};
use uplink_core::collector::PrivilegeMode;
use uplink_core::tier::PermissionTier;
use uplink_proto::client::{Connection, ConnectionConfig};
use uplink_proto::error::ErrorCode;
use uplink_proto::query::{EventQuery, HistoryQuery, SeriesPoint};
use uplink_proto::reachability::{
    CheckKind, Command, ConfigureCommand, HttpMethod, ProbeRun, ReadCommand, Response,
    ServiceCheck, Target,
};
use uplink_proto::transport::{
    Endpoint, PeerCredentials, PlatformTransport, ServerTrust, Transport, TransportOptions,
    WindowsPeer,
};
use uplink_store::StoreConfig;

const TIMEOUT: Duration = Duration::from_secs(20);
const PASSWORD: &str = "hunter2-password";
const TOKEN: &str = "s3cr3t-token";
/// Saved through `UpsertTarget`: the guard admits a query-string token.
const TOKEN_URL: &str = "https://api.example.com:8443/v1/health?token=s3cr3t-token&region=eu";
const TOKEN_URL_REDACTED: &str = "https://api.example.com:8443/v1/health";
/// Only reachable through storage: the guard refuses embedded credentials on
/// save, so this is what an older build or a direct settings write left.
const CREDENTIALS_URL: &str =
    "https://svc-user:hunter2-password@api.example.com/v1/health?token=s3cr3t-token";

/// Never probes: these tests are about what leaves the agent, not runs.
struct IdleProber;

#[async_trait]
impl Prober for IdleProber {
    fn mode(&self) -> ProbeMode {
        ProbeMode::Degraded
    }

    fn probe_modes(&self) -> ProbeModes {
        ProbeModes::ICMP_ONLY
    }

    async fn ping(
        &self,
        _target: &ResolvedTarget,
        _options: &PingOptions,
    ) -> Result<PingSeries, ProbeError> {
        Ok(PingSeries { rtts_ms: vec![] })
    }

    async fn trace(
        &self,
        _target: &ResolvedTarget,
        _options: &TraceOptions,
    ) -> Result<Vec<HopSeries>, ProbeError> {
        Ok(vec![])
    }
}

struct NoRuns;

#[async_trait]
impl ProbePersistence for NoRuns {
    async fn record_run(&self, _run: &ProbeRun) -> Result<(), PersistError> {
        Ok(())
    }

    async fn query_runs(
        &self,
        _target_id: &str,
        _query: EventQuery,
    ) -> Result<Vec<ProbeRun>, PersistError> {
        Ok(vec![])
    }

    async fn latency_history(
        &self,
        _target_id: &str,
        _query: HistoryQuery,
    ) -> Result<Vec<SeriesPoint>, PersistError> {
        Ok(vec![])
    }
}

fn http_target(id: &str, url: &str) -> Target {
    let mut target = Target::new(id, "api.example.com").with_check(ServiceCheck::new(
        CheckKind::Http {
            url: url.into(),
            method: HttpMethod::Get,
        },
        ["[STATUS] == 200"],
    ));
    // Kept disabled so the scheduler never runs it.
    target.enabled = false;
    target
}

fn url_of(target: &Target) -> &str {
    match target.check.as_ref().map(|check| &check.kind) {
        Some(CheckKind::Http { url, .. }) => url,
        other => panic!("not an HTTP check: {other:?}"),
    }
}

fn engine(
    settings: Arc<dyn SettingsStore>,
    store: Arc<dyn ProbePersistence>,
) -> Arc<ReachabilityEngine> {
    ReachabilityEngine::new(
        EngineDeps {
            prober: Arc::new(IdleProber),
            store,
            enricher: Arc::new(NoEnrichment),
            alerts: AlertSink::disconnected(),
            settings,
            proxy: uplink_core::net_guard::ProxyRouter::default(),
        },
        EngineConfig::default(),
    )
}

/// Fails with the secret named when `rendered` carries any part of it.
fn assert_no_secret(surface: &str, rendered: &str) {
    for secret in [PASSWORD, TOKEN, "svc-user", "region=eu"] {
        assert!(
            !rendered.contains(secret),
            "{surface} leaked `{secret}`: {rendered}"
        );
    }
}

/// An elevated interactive Windows caller, which the consent gate admits for
/// `UpsertTarget` on every host OS.
fn consented() -> BackendContext {
    BackendContext {
        peer: Some(PeerCredentials::Windows(WindowsPeer {
            pid: 42,
            user_sid: "S-1-5-21-1-2-3-1001".into(),
            is_local_system: false,
            is_elevated_admin: true,
            is_interactive: true,
        })),
        protocol_version: 1,
    }
}

async fn read_target(backend: &ReachabilityBackend, id: &str) -> Target {
    let response = backend
        .handle(
            Command::Read(ReadCommand::Target {
                target_id: id.into(),
            }),
            &consented(),
        )
        .await
        .expect("target reads");
    assert_no_secret("ReadCommand::Target", &format!("{response:?}"));
    match response {
        Response::Target(status) => status.target,
        other => panic!("unexpected {other:?}"),
    }
}

async fn upsert(backend: &ReachabilityBackend, target: Target) -> Result<Response, ErrorCode> {
    backend
        .handle(
            Command::Configure(ConfigureCommand::UpsertTarget(target)),
            &consented(),
        )
        .await
        .map_err(|err| err.code)
}

async fn persisted(settings: &Arc<dyn SettingsStore>) -> Vec<Target> {
    settings
        .load_or_default(&ReachabilityEngine::targets_key())
        .await
        .expect("targets decode")
}

/// Edit-and-resave keeps the stored URL byte for byte, replacing it works,
/// and dropping it takes a deliberate change of check kind.
#[tokio::test]
async fn an_unchanged_url_survives_an_edit_and_a_new_one_replaces_it() {
    let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
    let engine = engine(Arc::clone(&settings), Arc::new(NoRuns));
    let backend = ReachabilityBackend::new(Arc::clone(&engine));

    assert_eq!(
        upsert(&backend, http_target("svc", CREDENTIALS_URL)).await,
        Err(ErrorCode::BadRequest),
        "the guard still refuses embedded credentials on save"
    );
    assert_eq!(
        upsert(&backend, http_target("svc", TOKEN_URL)).await,
        Ok(Response::Ack)
    );

    // The read form identifies the target without its token.
    let read = read_target(&backend, "svc").await;
    assert_eq!(url_of(&read), TOKEN_URL_REDACTED);
    assert!(read.check.as_ref().is_some_and(|check| check.url_set));

    // Edit something else and re-save exactly what was read.
    let mut edited = read.clone();
    edited.name = "renamed".into();
    assert_eq!(upsert(&backend, edited).await, Ok(Response::Ack));
    let kept = engine.target("svc").expect("stored");
    assert_eq!(kept.name, "renamed");
    assert_eq!(
        url_of(&kept),
        TOKEN_URL,
        "execution still gets the full URL"
    );
    let stored = persisted(&settings).await;
    assert_eq!(
        url_of(&stored[0]),
        TOKEN_URL,
        "the persisted URL is untouched"
    );
    assert!(
        !stored[0].check.as_ref().unwrap().url_set,
        "the flag never persists"
    );

    // Replace: a new URL with `url_set` cleared.
    let mut replaced = read_target(&backend, "svc").await;
    let check = replaced.check.as_mut().unwrap();
    check.kind = CheckKind::Http {
        url: "https://status.example.org/ping?key=rotated".into(),
        method: HttpMethod::Head,
    };
    check.url_set = false;
    assert_eq!(upsert(&backend, replaced).await, Ok(Response::Ack));
    assert_eq!(
        url_of(&persisted(&settings).await[0]),
        "https://status.example.org/ping?key=rotated"
    );
    assert_eq!(
        url_of(&read_target(&backend, "svc").await),
        "https://status.example.org/ping"
    );

    // Clearing is explicit: switching the check kind drops the URL, after
    // which there is nothing left to keep.
    let mut cleared = read_target(&backend, "svc").await;
    cleared.check.as_mut().unwrap().kind = CheckKind::TcpPort { port: 443 };
    assert_eq!(upsert(&backend, cleared).await, Ok(Response::Ack));
    let read = read_target(&backend, "svc").await;
    assert!(!read.check.as_ref().unwrap().url_set);
    let mut keep_nothing = http_target("svc", "");
    keep_nothing.check.as_mut().unwrap().url_set = true;
    assert_eq!(
        upsert(&backend, keep_nothing).await,
        Err(ErrorCode::BadRequest)
    );
}

struct ConfigureTier;

#[async_trait]
impl Authorizer for ConfigureTier {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::Allow
    }

    async fn authorize(&self, _peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        if PermissionTier::Configure.satisfies(required) {
            AuthzDecision::Allow
        } else {
            AuthzDecision::deny("configure tier only")
        }
    }
}

/// The real reachability engine over the runtime's settings store, seeded
/// with a token URL and a stored credentials URL.
fn seeded_factories() -> PillarFactories {
    PillarFactories {
        resources: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        installs: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        network: Box::new(|_: &PillarBuildContext, _| Ok(PillarParts::unimplemented())),
        reachability: Box::new(|ctx: &PillarBuildContext, store| {
            let settings = Arc::clone(&ctx.settings);
            let seed = vec![
                http_target("token", TOKEN_URL),
                http_target("credentials", CREDENTIALS_URL),
            ];
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    settings
                        .save_typed(&ReachabilityEngine::targets_key(), &seed)
                        .await
                        .expect("targets are seeded");
                });
            });
            let engine = engine(settings, store);
            let collector = Arc::new(ReachabilityCollector::new(
                Arc::clone(&engine),
                ctx.privilege_mode,
            ));
            Ok(PillarParts::new(ReachabilityBackend::new(engine)).with_collector(collector))
        }),
    }
}

async fn local_api_get(address: std::net::SocketAddr, token: &str) -> String {
    let mut stream = TcpStream::connect(address).await.expect("connects");
    let request = format!(
        "GET /v1/reachability HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.expect("writes");
    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("reads");
    response
}

/// Through the wired runtime: neither the IPC `Targets`/`Target` responses
/// nor the local REST API body carries userinfo or a query string.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_read_tier_surface_returns_a_check_url_in_full() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = StoreConfig::at_path(dir.path().join("store.db"));
    store.writer_batch.flush_interval = Duration::from_millis(20);
    let config = RuntimeConfig::at_store(PrivilegeMode::Degraded, store).without_update_checks();
    let secrets = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
    let runtime = Runtime::open(config, secrets).await.unwrap();
    let endpoint = Endpoint::unique("read-tier-url-redaction");
    let transport = PlatformTransport::new(TransportOptions {
        server_trust: ServerTrust::PrivilegedOrCurrentUser,
        unix_socket_group: None,
    });
    let running = runtime
        .start(
            AgentHost::builder().authorizer(Arc::new(ConfigureTier)),
            seeded_factories(),
            &transport,
            &endpoint,
        )
        .await
        .unwrap();

    // IPC.
    let stream = transport.connect(&endpoint).await.unwrap();
    let conn = Connection::establish(stream, &ConnectionConfig::default())
        .await
        .unwrap();
    let targets = conn
        .request(&Command::Read(ReadCommand::Targets))
        .await
        .expect("targets read over IPC");
    assert_no_secret("IPC Targets", &format!("{targets:?}"));
    let Response::Targets(statuses) = targets else {
        panic!("expected targets");
    };
    assert_eq!(statuses.len(), 2, "both seeded targets are loaded");
    for status in &statuses {
        let check = status.target.check.as_ref().expect("a check");
        assert!(check.url_set, "{}", status.target.id);
        let expected = match status.target.id.as_str() {
            "token" => TOKEN_URL_REDACTED,
            // The guard refuses userinfo, so nothing of that URL is rendered.
            _ => "",
        };
        assert_eq!(url_of(&status.target), expected);
    }
    for id in ["token", "credentials"] {
        let one = conn
            .request(&Command::Read(ReadCommand::Target {
                target_id: id.into(),
            }))
            .await
            .expect("target reads over IPC");
        assert_no_secret("IPC Target", &format!("{one:?}"));
    }
    drop(conn);

    // Local REST API.
    let local_api = running.local_api();
    let token = local_api.rotate_token().await.expect("mints a token");
    let view = local_api
        .set_config(uplink_proto::agent::LocalApiConfig {
            enabled: true,
            port: 0,
        })
        .await
        .expect("enables the API");
    assert!(view.listening, "{:?}", view.problem);
    let body = local_api_get(local_api.bound_address().expect("bound"), &token).await;
    assert!(body.starts_with("HTTP/1.1 200 "), "{body}");
    assert!(body.contains(TOKEN_URL_REDACTED), "{body}");
    assert!(body.contains("\"url_set\":true"), "{body}");
    assert_no_secret("local API /v1/reachability", &body);

    tokio::time::timeout(TIMEOUT, running.shutdown())
        .await
        .expect("shutdown completes")
        .expect("shutdown is clean");
}
