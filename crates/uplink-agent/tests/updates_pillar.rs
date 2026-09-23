//! `updates` pillar through the real dispatcher (items 12-1/12-2/12-7): tier
//! mapping (Read status, Configure check/settings/install), the Windows
//! consent gate, the install pinning (latest known, strictly newer, verified),
//! notify-only refusal and status events.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use uplink_agent::authz::{Authorizer, AuthzDecision};
use uplink_agent::dispatch::{Dispatcher, RequestContext};
use uplink_agent::local_clock::LocalClock;
use uplink_agent::updates::checker::{
    asset_file_name, CheckError, CheckSchedule, ManifestFetcher, ReleaseEndpoints,
};
use uplink_agent::updates::download::{PackageDownloader, VerifiedPackage};
use uplink_agent::updates::installer::{InstallError, NotifyOnlyInstaller, PlatformInstaller};
use uplink_agent::updates::verify::UpdateVerifier;
use uplink_agent::updates::{SystemWallClock, UpdatesDeps, UpdatesHub, UpdatesService};
use uplink_collectors::service::MemorySettingsStore;
use uplink_core::tier::PermissionTier;
use uplink_proto::codec::FrameCodec;
use uplink_proto::envelope::{Request, Response, Subscribe};
use uplink_proto::error::ErrorCode;
use uplink_proto::transport::{PeerCredentials, WindowsPeer};
use uplink_proto::updates::{
    Command, ConfigureCommand, Event, InstallState, ReadCommand, Response as UpdatesResponse,
    Topic, UpdateSettings, PILLAR,
};

/// The version every test hub reports as running.
const CURRENT: &str = "0.1.0";
const KEY: &str = "windows-x86_64-nsis";

struct FixedTier(PermissionTier);

#[async_trait]
impl Authorizer for FixedTier {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::Allow
    }

    async fn authorize(&self, _peer: &PeerCredentials, required: PermissionTier) -> AuthzDecision {
        if self.0.satisfies(required) {
            AuthzDecision::Allow
        } else {
            AuthzDecision::deny(format!("fixed tier {:?} < {required:?}", self.0))
        }
    }
}

/// Serves whatever manifest bytes the test set.
struct StaticManifest(Mutex<Vec<u8>>);

#[async_trait]
impl ManifestFetcher for StaticManifest {
    async fn fetch(&self) -> Result<Vec<u8>, CheckError> {
        Ok(self.0.lock().unwrap().clone())
    }
}

/// A manifest for `version` with an entry for [`KEY`] whose signature is not
/// minisign text, so an accepted install fails verification before any
/// download (no network, nothing executed).
fn manifest(version: &str) -> Vec<u8> {
    let v = semver::Version::parse(version).unwrap();
    let url = ReleaseEndpoints::production().asset_url(&v, &asset_file_name(KEY, &v).unwrap());
    serde_json::to_vec(&json!({
        "version": version,
        "notes": "",
        "platforms": { KEY: {
            "url": url,
            "signature": "bm90IGEgcmVhbCBzaWduYXR1cmU=",
            "sha256": "0".repeat(64),
        }},
    }))
    .unwrap()
}

/// An installer that can install (has a manifest key) but never runs
/// anything: verification always fails first with [`manifest`].
struct NeverRunsInstaller(tempfile::TempDir);

#[async_trait]
impl PlatformInstaller for NeverRunsInstaller {
    fn manifest_key(&self) -> Option<&'static str> {
        Some(KEY)
    }

    fn staging_dir(&self) -> Result<PathBuf, InstallError> {
        Ok(self.0.path().to_path_buf())
    }

    async fn install(&self, _package: VerifiedPackage) -> Result<(), InstallError> {
        panic!("an unverifiable package must never reach the installer")
    }
}

struct Harness {
    dispatcher: Dispatcher,
    hub: Arc<UpdatesHub>,
    manifest: Arc<StaticManifest>,
}

impl Harness {
    async fn new(tier: PermissionTier, installer: Arc<dyn PlatformInstaller>) -> Self {
        let manifest = Arc::new(StaticManifest(Mutex::new(manifest("999.0.0"))));
        let verifier = UpdateVerifier::embedded().unwrap();
        let hub = UpdatesHub::load(UpdatesDeps {
            settings: Arc::new(MemorySettingsStore::default()),
            fetcher: manifest.clone(),
            endpoints: ReleaseEndpoints::production(),
            downloader: Arc::new(PackageDownloader::new(Arc::new(verifier), true).unwrap()),
            installer,
            clock: Arc::new(SystemWallClock),
            local_clock: Arc::new(LocalClock::utc()),
            current: semver::Version::parse(CURRENT).unwrap(),
            schedule: CheckSchedule::default(),
        })
        .await;
        let mut dispatcher = Dispatcher::new(Arc::new(FixedTier(tier)));
        dispatcher
            .register(UpdatesService::new(hub.clone()))
            .unwrap();
        Self {
            dispatcher,
            hub,
            manifest,
        }
    }

    /// Can install; the latest release is `999.0.0` once checked.
    async fn installable(tier: PermissionTier) -> Self {
        let installer = Arc::new(NeverRunsInstaller(tempfile::tempdir().unwrap()));
        Self::new(tier, installer).await
    }

    async fn notify_only(tier: PermissionTier) -> Self {
        Self::new(tier, Arc::new(NotifyOnlyInstaller)).await
    }

    async fn publish(&self, version: &str) {
        *self.manifest.0.lock().unwrap() = manifest(version);
        let status = self.hub.check_now().await;
        assert_eq!(status.latest.unwrap().version, version);
    }

    async fn call(
        &self,
        req: &Request,
        ctx: &RequestContext,
    ) -> Result<UpdatesResponse, (ErrorCode, String)> {
        match self.dispatcher.handle_request(req, ctx).await {
            Response::Ok { body } => Ok(FrameCodec::decode(&body).unwrap()),
            Response::Error(err) => Err((err.code, err.message)),
            other => panic!("unexpected response {other:?}"),
        }
    }
}

/// A Windows peer: `interactive` alone is the unelevated desktop user
/// (`Configure`); neither flag is a service/network token (`Read`).
fn ctx(system: bool, admin: bool, interactive: bool) -> RequestContext {
    RequestContext {
        peer: PeerCredentials::Windows(WindowsPeer {
            pid: 1,
            user_sid: "S-1-5-21-1-2-3-1001".into(),
            is_local_system: system,
            is_elevated_admin: admin,
            is_interactive: interactive,
        }),
        protocol_version: 1,
    }
}

fn standard_user() -> RequestContext {
    ctx(false, false, true)
}

fn request(command: Command) -> Request {
    Request::from_command(&command).unwrap()
}

fn install(version: &str) -> Request {
    request(Command::Configure(ConfigureCommand::Install {
        version: version.into(),
    }))
}

#[tokio::test]
async fn status_is_read_tier_and_unknown_before_any_check() {
    let h = Harness::notify_only(PermissionTier::Read).await;
    let Ok(UpdatesResponse::Status(status)) = h
        .call(
            &request(Command::Read(ReadCommand::Status)),
            &standard_user(),
        )
        .await
    else {
        panic!("status must be readable at Read tier");
    };
    assert_eq!(
        status.latest, None,
        "never checked = unknown, not up to date"
    );
    assert_eq!(status.checked_at_unix_ms, None);
    assert!(!status.install_supported);
    let Ok(UpdatesResponse::Settings(settings)) = h
        .call(
            &request(Command::Read(ReadCommand::Settings)),
            &standard_user(),
        )
        .await
    else {
        panic!("settings must be readable at Read tier");
    };
    assert_eq!(settings, UpdateSettings::default());
}

/// Item 12-7: the unelevated desktop user (Windows `Configure`) may request
/// the install, and it reaches the hub, which claims it.
#[tokio::test]
async fn a_configure_caller_can_install_the_latest_newer_release() {
    let h = Harness::installable(PermissionTier::Configure).await;
    h.publish("999.0.0").await;
    let Ok(UpdatesResponse::Status(status)) = h.call(&install("999.0.0"), &standard_user()).await
    else {
        panic!("an unelevated interactive user may install the pinned release");
    };
    assert_eq!(
        status.install,
        InstallState::Downloading {
            version: "999.0.0".into()
        }
    );
    // The unverifiable test package then fails verification, never runs.
    let mut events = h.hub.subscribe();
    let failed = tokio::time::timeout(
        Duration::from_secs(5),
        events.wait_for(|s| matches!(s.install, InstallState::Failed { .. })),
    )
    .await
    .expect("the install attempt must finish")
    .unwrap()
    .clone();
    assert!(
        matches!(failed.install, InstallState::Failed { ref version, .. } if version == "999.0.0")
    );
}

/// Widget windows only ever hold `Read` (and the UI refuses them before
/// routing); a `Read` caller never reaches the pillar.
#[tokio::test]
async fn read_callers_are_refused_install_and_check() {
    let h = Harness::installable(PermissionTier::Read).await;
    h.publish("999.0.0").await;
    for req in [
        install("999.0.0"),
        request(Command::Configure(ConfigureCommand::CheckNow)),
    ] {
        let (code, _) = h.call(&req, &ctx(true, true, true)).await.unwrap_err();
        assert_eq!(code, ErrorCode::PermissionDenied);
    }
    assert_eq!(h.hub.status().install, InstallState::Idle);
}

/// Defence in depth: past an authorizer that (wrongly) admitted it, a
/// non-interactive Windows token is still refused by the pillar.
#[tokio::test]
async fn the_pillar_rechecks_the_windows_token_before_installing() {
    let h = Harness::installable(PermissionTier::Configure).await;
    h.publish("999.0.0").await;
    let (code, _) = h
        .call(&install("999.0.0"), &ctx(false, false, false))
        .await
        .unwrap_err();
    assert_eq!(code, ErrorCode::PermissionDenied);
    assert_eq!(h.hub.status().install, InstallState::Idle);
}

/// The request's only input is a version, and it must name exactly the
/// latest known release, which must be newer than the running agent.
#[tokio::test]
async fn only_the_latest_strictly_newer_version_is_installed() {
    let h = Harness::installable(PermissionTier::Configure).await;
    let user = standard_user();

    let (code, message) = h.call(&install("999.0.0"), &user).await.unwrap_err();
    assert_eq!(code, ErrorCode::BadRequest, "nothing known yet: {message}");

    h.publish("999.0.0").await;
    for (version, why) in [
        ("998.0.0", "not the latest"),
        ("1000.0.0", "not the latest"),
        (CURRENT, "not the latest"),
        ("https://evil.example/x.exe", "not a version"),
        ("C:\\Windows\\Temp\\x.exe", "not a version"),
    ] {
        let (code, message) = h.call(&install(version), &user).await.unwrap_err();
        assert_eq!(code, ErrorCode::BadRequest, "{version}: {message}");
        assert!(message.contains(why), "{version}: {message}");
    }

    // The manifest's latest is the running version, or older: never newer.
    for latest in [CURRENT, "0.0.9"] {
        h.publish(latest).await;
        let (code, message) = h.call(&install(latest), &user).await.unwrap_err();
        assert_eq!(code, ErrorCode::BadRequest, "{latest}: {message}");
        assert!(message.contains("not newer"), "{latest}: {message}");
    }
    assert_eq!(h.hub.status().install, InstallState::Idle);
}

/// The 12-1 `Act` label is not a way around any of this: `updates` has no
/// `Act` namespace, so an `Act`-labelled install is refused before decoding.
#[tokio::test]
async fn an_act_labelled_install_is_refused_for_every_caller() {
    for (tier, expected) in [
        (PermissionTier::Read, ErrorCode::PermissionDenied),
        (PermissionTier::Configure, ErrorCode::PermissionDenied),
        (PermissionTier::Act, ErrorCode::Unimplemented),
    ] {
        let h = Harness::installable(tier).await;
        h.publish("999.0.0").await;
        let mut relabelled = install("999.0.0");
        relabelled.tier = PermissionTier::Act;
        let (code, _) = h
            .call(&relabelled, &ctx(true, true, true))
            .await
            .unwrap_err();
        assert_eq!(code, expected, "caller {tier:?}");
        assert_eq!(h.hub.status().install, InstallState::Idle);
    }
}

#[tokio::test]
async fn a_notify_only_build_refuses_install_as_unimplemented() {
    let h = Harness::notify_only(PermissionTier::Configure).await;
    h.hub.check_now().await;
    let (code, message) = h
        .call(&install("999.0.0"), &standard_user())
        .await
        .unwrap_err();
    assert_eq!(code, ErrorCode::Unimplemented);
    assert!(message.contains("not supported"), "{message}");
}

#[tokio::test]
async fn enabling_auto_update_needs_elevation_but_checking_does_not() {
    let h = Harness::notify_only(PermissionTier::Configure).await;
    let standard = standard_user();
    let Ok(UpdatesResponse::Status(status)) = h
        .call(
            &request(Command::Configure(ConfigureCommand::CheckNow)),
            &standard,
        )
        .await
    else {
        panic!("check now is an ordinary Configure command");
    };
    assert!(status.latest.unwrap().update_available);

    let enable = request(Command::Configure(ConfigureCommand::SetSettings(
        UpdateSettings {
            auto_update: true,
            ..UpdateSettings::default()
        },
    )));
    assert_eq!(
        h.call(&enable, &standard).await.unwrap_err().0,
        ErrorCode::PermissionDenied
    );
    let Ok(UpdatesResponse::Settings(stored)) = h.call(&enable, &ctx(false, true, true)).await
    else {
        panic!("an elevated caller may enable auto update");
    };
    assert!(stored.auto_update);
}

#[tokio::test]
async fn status_subscribers_get_the_current_value_then_changes() {
    let h = Harness::notify_only(PermissionTier::Read).await;
    let subscribe = Subscribe {
        tier: PermissionTier::Read,
        pillar: PILLAR.into(),
        topic: FrameCodec::encode(&Topic::Status).unwrap(),
    };
    let mut events = h
        .dispatcher
        .open_subscription(&subscribe, &standard_user())
        .await
        .unwrap();
    let next = |bytes: Vec<u8>| -> Event { FrameCodec::decode(&bytes).unwrap() };
    let first = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    let Event::Status(first) = next(first);
    assert_eq!(first.latest, None);

    h.hub.check_now().await;
    let second = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    let Event::Status(second) = next(second);
    assert_eq!(second.latest.unwrap().version, "999.0.0");
}
