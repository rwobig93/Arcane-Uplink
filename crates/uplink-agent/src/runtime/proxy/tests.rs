use std::collections::BTreeMap;
use std::io::Write;

use base64::Engine;
use uplink_collectors::error::PersistError;
use uplink_collectors::service::MemorySettingsStore;
use uplink_core::collector::{CollectorRegistry, PrivilegeMode};
use uplink_proto::agent::{Command, ConfigureCommand, ReadCommand, Response as Reply};
use uplink_proto::alerts::Secret;
use uplink_proto::codec::FrameCodec;
use uplink_proto::transport::{PeerCredentials, WindowsPeer};

use super::*;
use crate::agent_pillar::{AgentPillarService, AgentState, NoLogControl};
use crate::alerts::secrets::SecretStoreError;
use crate::dispatch::{PillarService, RequestContext};
use crate::test_proxy::{Names, RecordingProxy};

const USERNAME: &str = "svc-XXUSERXX";
const PASSWORD: &str = "XXPASSWORDXX";
const UPDATES: &str = "http://updates.example.com";
const REQUEST: &str = "GET http://updates.example.com/latest.json";

#[derive(Default)]
struct Secrets {
    entries: parking_lot::Mutex<BTreeMap<String, String>>,
    broken: parking_lot::Mutex<bool>,
}

impl Secrets {
    fn entry(&self) -> Option<String> {
        self.entries.lock().get(LOGIN_KEY).cloned()
    }

    fn check(&self) -> Result<(), SecretStoreError> {
        match *self.broken.lock() {
            true => Err(SecretStoreError::MissingEnv("TEST")),
            false => Ok(()),
        }
    }
}

impl SecretStore for Secrets {
    fn set(&self, id: &str, value: &str) -> Result<(), SecretStoreError> {
        self.check()?;
        self.entries.lock().insert(id.into(), value.into());
        Ok(())
    }

    fn get(&self, id: &str) -> Result<Option<String>, SecretStoreError> {
        self.check()?;
        Ok(self.entries.lock().get(id).cloned())
    }

    fn delete(&self, id: &str) -> Result<(), SecretStoreError> {
        self.check()?;
        self.entries.lock().remove(id);
        Ok(())
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Saving {
    #[default]
    Works,
    Fails,
    /// Never returns, like a service that is killed at this point.
    Hangs,
}

#[derive(Default)]
struct Settings {
    rows: MemorySettingsStore,
    saving: parking_lot::Mutex<Saving>,
}

#[async_trait]
impl SettingsStore for Settings {
    async fn load(&self, key: &str) -> Result<Option<Vec<u8>>, PersistError> {
        self.rows.load(key).await
    }

    async fn save(&self, key: &str, value: Vec<u8>) -> Result<(), PersistError> {
        let saving = *self.saving.lock();
        match saving {
            Saving::Works => self.rows.save(key, value).await,
            Saving::Fails => Err(PersistError("disk full".into())),
            Saving::Hangs => std::future::pending().await,
        }
    }
}

/// What a restart of the service keeps.
#[derive(Default)]
struct Machine {
    settings: Arc<Settings>,
    secrets: Arc<Secrets>,
}

impl Machine {
    async fn start(&self) -> Arc<ProxyService> {
        ProxyService::load(
            self.settings.clone(),
            self.secrets.clone(),
            HttpClients::system().with_resolver(Names::unknown()),
            ReleaseEndpoints {
                manifest_url: format!("{UPDATES}/latest.json"),
                ..ReleaseEndpoints::custom(UPDATES)
            },
        )
        .await
    }

    async fn row(&self) -> Option<Vec<u8>> {
        let key = ProxyService::settings_key();
        self.settings.load(&key).await.unwrap()
    }
}

fn manual(address: &str) -> ProxyConfig {
    ProxyConfig {
        mode: ProxyMode::Manual,
        address: address.into(),
        bypass: Vec::new(),
    }
}

fn change(address: &str, login: ProxyLoginChange) -> ProxyChange {
    ProxyChange {
        config: manual(address),
        login,
    }
}

fn login() -> ProxyLoginChange {
    ProxyLoginChange::Set {
        username: Secret(USERNAME.into()),
        password: Secret(PASSWORD.into()),
    }
}

/// The value of `Proxy-Authorization` for [`login`].
fn basic() -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("{USERNAME}:{PASSWORD}"))
}

fn assert_no_secret(place: &str, text: &str) {
    for secret in [USERNAME, PASSWORD, &basic()] {
        assert!(!text.contains(secret), "{place}: {text}");
    }
}

fn answering() -> RecordingProxy {
    RecordingProxy::start(|_| RecordingProxy::response("200 OK", "", b"{}"))
}

fn signed_in(proxy: &RecordingProxy) -> bool {
    let heads = proxy.heads();
    let last = heads.last().expect("a request");
    last.contains(&format!("Basic {}", basic()))
}

#[tokio::test]
async fn the_setting_and_the_login_survive_a_restart() {
    let machine = Machine::default();
    let proxy = answering();
    let mut change = change(&proxy.url(), login());
    change.config.bypass = vec![" example.net ".into(), String::new(), "10.0.0.0/8".into()];
    let set = machine.start().await.set(change).await.unwrap();
    assert_eq!(set.config.bypass, ["example.net", "10.0.0.0/8"]);
    assert!(set.username_set && set.password_set);
    assert_eq!(set.problem, None);
    let used = set.https.clone().expect("a proxy is in use");
    assert_eq!(used.address, Some(proxy.url()));
    assert!(used.signs_in);
    assert_eq!(used.origin, agent::ProxyOrigin::Setting);

    let restarted = machine.start().await;
    assert_eq!(restarted.view().await.unwrap(), set);
    let test = restarted.test().await.unwrap();
    assert_eq!(
        test,
        ProxyTest {
            proxied: true,
            problem: None,
            unsent: false
        }
    );
    assert_eq!(proxy.requests(), [REQUEST]);
    assert!(signed_in(&proxy));
}

#[tokio::test]
async fn another_address_never_gets_the_old_password() {
    let machine = Machine::default();
    let service = machine.start().await;
    let (old, new) = (answering(), answering());
    service.set(change(&old.url(), login())).await.unwrap();

    let view = service
        .set(change(&new.url(), ProxyLoginChange::Keep))
        .await
        .unwrap();
    assert!(!view.username_set && !view.password_set);
    assert!(!view.https.expect("a proxy is in use").signs_in);
    assert_eq!(machine.secrets.entry(), None);
    service.test().await.unwrap();
    assert_eq!(new.requests(), [REQUEST]);
    assert!(!new.heads()[0]
        .to_ascii_lowercase()
        .contains("proxy-authorization"));

    // Nor does it come back with the old address.
    let view = service
        .set(change(&old.url(), ProxyLoginChange::Keep))
        .await
        .unwrap();
    assert!(!view.username_set);
}

#[tokio::test]
async fn the_login_belongs_to_scheme_host_and_port() {
    const ADDRESS: &str = "https://proxy.example.com:3128";
    for (address, kept) in [
        (ADDRESS, true),
        (" HTTPS://Proxy.Example.com:3128/ ", true),
        ("http://proxy.example.com:3128", false),
        ("proxy.example.com:3128", false),
        ("https://proxy.example.com:3129", false),
        ("https://proxy.example.com", false),
        ("https://proxy2.example.com:3128", false),
    ] {
        let machine = Machine::default();
        let service = machine.start().await;
        service.set(change(ADDRESS, login())).await.unwrap();
        let view = service
            .set(change(address, ProxyLoginChange::Keep))
            .await
            .unwrap();
        assert_eq!(view.username_set, kept, "{address}");
        assert_eq!(view.https.unwrap().signs_in, kept, "{address}");
        assert_eq!(machine.secrets.entry().is_some(), kept, "{address}");
    }
}

#[tokio::test]
async fn another_mode_keeps_the_login_and_removing_deletes_it() {
    let machine = Machine::default();
    let service = machine.start().await;
    const ADDRESS: &str = "http://proxy.example.com:3128";
    service.set(change(ADDRESS, login())).await.unwrap();
    let off = ProxyChange {
        config: ProxyConfig {
            mode: ProxyMode::Off,
            ..manual(ADDRESS)
        },
        login: ProxyLoginChange::Keep,
    };
    let view = service.set(off).await.unwrap();
    assert!(view.username_set);
    assert_eq!((view.http, view.https), (None, None));

    let view = service
        .set(change(ADDRESS, ProxyLoginChange::Remove))
        .await
        .unwrap();
    assert!(!view.username_set && !view.password_set);
    assert_eq!(machine.secrets.entry(), None);

    let no_password = ProxyLoginChange::Set {
        username: Secret(USERNAME.into()),
        password: Secret(String::new()),
    };
    let view = service.set(change(ADDRESS, no_password)).await.unwrap();
    assert!(view.username_set && !view.password_set);
}

/// Stops the service at each of the two writes of a change.
#[tokio::test]
async fn an_interrupted_change_never_pairs_the_old_password_with_the_new_address() {
    let (old, new) = (answering(), answering());
    let stored = |proxy: &str| {
        serde_json::to_string(&StoredLogin {
            proxy: proxy.into(),
            username: USERNAME.into(),
            password: PASSWORD.into(),
        })
        .unwrap()
    };

    // The setting was written, the login was not.
    let machine = Machine::default();
    machine.secrets.set(LOGIN_KEY, &stored(&old.url())).unwrap();
    let settings: Arc<dyn SettingsStore> = machine.settings.clone();
    settings
        .save_typed(&ProxyService::settings_key(), &manual(&new.url()))
        .await
        .unwrap();
    let service = machine.start().await;
    assert!(!service.view().await.unwrap().username_set);
    service.test().await.unwrap();
    assert!(!signed_in(&new));
    assert_eq!(machine.secrets.entry(), None);

    // The login was written, the setting was not.
    let machine = Machine::default();
    let service = machine.start().await;
    service
        .set(change(&old.url(), ProxyLoginChange::Remove))
        .await
        .unwrap();
    *machine.settings.saving.lock() = Saving::Hangs;
    let interrupted = service.set(change(&new.url(), login()));
    tokio::time::timeout(Duration::from_millis(50), interrupted)
        .await
        .expect_err("interrupted while saving");
    assert!(machine
        .secrets
        .entry()
        .is_some_and(|entry| entry.contains(&new.url())));
    let service = machine.start().await;
    let view = service.view().await.unwrap();
    assert_eq!(view.config.address, old.url());
    assert!(!view.username_set);
    service.test().await.unwrap();
    assert!(!signed_in(&old));
}

#[tokio::test]
async fn a_change_that_cannot_be_stored_changes_nothing() {
    let machine = Machine::default();
    let service = machine.start().await;
    const ADDRESS: &str = "http://proxy.example.com:3128";
    let before = service.set(change(ADDRESS, login())).await.unwrap();
    let entry = machine.secrets.entry();

    *machine.settings.saving.lock() = Saving::Fails;
    for login in [ProxyLoginChange::Keep, ProxyLoginChange::Remove, login()] {
        let err = service
            .set(change("http://other.example.com", login))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Internal);
        assert_no_secret("error", &format!("{err:?}"));
        assert_eq!(service.view().await.unwrap(), before);
        assert_eq!(machine.secrets.entry(), entry);
    }

    *machine.settings.saving.lock() = Saving::Works;
    *machine.secrets.broken.lock() = true;
    service
        .set(change("http://other.example.com", ProxyLoginChange::Keep))
        .await
        .unwrap_err();
    assert_eq!(service.view().await.unwrap(), before);
    *machine.secrets.broken.lock() = false;
    assert_eq!(machine.start().await.view().await.unwrap(), before);
}

#[tokio::test]
async fn an_unusable_setting_is_refused_with_a_reason() {
    let machine = Machine::default();
    let service = machine.start().await;
    let with_bypass = |entry: &str| ProxyChange {
        config: ProxyConfig {
            bypass: vec![entry.into()],
            ..manual("http://proxy.example.com")
        },
        ..ProxyChange::default()
    };
    let keep = ProxyLoginChange::Keep;
    let long = "a".repeat(agent::MAX_PROXY_ADDRESS_BYTES + 1);
    for (change, reason) in [
        (change("", keep.clone()), "enter it like"),
        (change("two words", keep.clone()), "enter it like"),
        (
            change("socks5://proxy.example.com", keep.clone()),
            "only http:// and https://",
        ),
        (
            change("http://169.254.169.254", keep.clone()),
            "link-local address",
        ),
        (
            change(&format!("http://{USERNAME}:{PASSWORD}@proxy"), keep.clone()),
            "in their own fields",
        ),
        (change(&long, keep), "longer than 300"),
        (with_bypass("10.0.0.0/99"), "'10.0.0.0/99' is not"),
        (with_bypass(&long), "longer than 255"),
        (
            change(
                "http://proxy.example.com",
                ProxyLoginChange::Set {
                    username: Secret(format!("{USERNAME}:")),
                    password: Secret(PASSWORD.into()),
                },
            ),
            "user name must not",
        ),
    ] {
        let err = service.set(change).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest);
        assert!(err.message.contains(reason), "{reason}: {}", err.message);
        assert_no_secret("error", &err.message);
    }
    assert_eq!(machine.row().await, None);
    assert_eq!(machine.secrets.entry(), None);
}

/// The longest login has to fit into one Windows credential.
#[test]
fn the_longest_login_fits_the_credential_manager() {
    let longest = StoredLogin {
        proxy: "a".repeat(agent::MAX_PROXY_ADDRESS_BYTES),
        // Escaped to two characters each.
        username: "\"".repeat(agent::MAX_PROXY_USERNAME_BYTES),
        password: "\\".repeat(agent::MAX_PROXY_PASSWORD_BYTES),
    };
    let entry = serde_json::to_string(&longest).unwrap();
    assert!(entry.encode_utf16().count() * 2 <= 2560, "{}", entry.len());
}

#[tokio::test]
async fn an_unreadable_setting_is_reported_and_can_be_replaced() {
    let machine = Machine::default();
    let key = ProxyService::settings_key();
    machine
        .settings
        .save(&key, b"\xc1damaged".to_vec())
        .await
        .unwrap();
    let service = machine.start().await;
    let view = service.view().await.unwrap();
    assert!(view.problem.is_some());
    assert_eq!(view.https.expect("not a direct connection").address, None);
    let test = service.test().await.unwrap();
    assert!(test.problem.is_some_and(|text| text.contains("read")));

    let view = service.set(ProxyChange::default()).await.unwrap();
    assert_eq!(view.problem, None);
}

#[tokio::test]
async fn an_unreadable_login_is_reported_and_not_sent() {
    let machine = Machine::default();
    let proxy = answering();
    let change = |login| change(&proxy.url(), login);
    machine.start().await.set(change(login())).await.unwrap();
    let entry = machine.secrets.entry();

    *machine.secrets.broken.lock() = true;
    let service = machine.start().await;
    let view = service.view().await.unwrap();
    assert!(view.problem.is_some() && !view.username_set);
    service.test().await.unwrap();
    assert!(!signed_in(&proxy));
    // A change that leaves it alone needs no access to it.
    service.set(change(ProxyLoginChange::Keep)).await.unwrap();
    *machine.secrets.broken.lock() = false;
    assert_eq!(machine.secrets.entry(), entry);
    assert!(machine.start().await.view().await.unwrap().username_set);
}

#[tokio::test]
async fn a_test_requests_only_the_update_address_and_is_rate_limited() {
    let machine = Machine::default();
    let service = machine.start().await;
    let proxy = RecordingProxy::start(|_| {
        RecordingProxy::response("403 XXREASONXX", "X-Leak: XXHEADERXX\r\n", b"XXBODYXX")
    });
    service.set(change(&proxy.url(), login())).await.unwrap();

    let (first, second) = tokio::join!(service.test(), service.test());
    let test = first.unwrap();
    assert!(test.proxied);
    assert_eq!(
        test.problem.as_deref(),
        Some("The update server answered with HTTP 403.")
    );
    assert_eq!(second.unwrap_err().code, ErrorCode::ResourceExhausted);
    let err = service.test().await.unwrap_err();
    assert_eq!(err.code, ErrorCode::ResourceExhausted);
    assert_eq!(proxy.requests(), [REQUEST]);

    tokio::time::pause();
    tokio::time::advance(MIN_TEST_SPACING).await;
    tokio::time::resume();
    service.test().await.unwrap();
    assert_eq!(proxy.requests(), [REQUEST, REQUEST]);
}

#[tokio::test]
async fn a_failed_test_says_whether_anything_was_sent() {
    let machine = Machine::default();
    machine
        .settings
        .save(&ProxyService::settings_key(), b"\xc1damaged".to_vec())
        .await
        .unwrap();
    let test = machine.start().await.test().await.unwrap();
    assert!(test.unsent, "{test:?}");

    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let service = Machine::default().start().await;
    service.set(change(&url, login())).await.unwrap();
    let test = service.test().await.unwrap();
    assert!(test.proxied && !test.unsent, "{test:?}");
    assert!(test.problem.is_some());
}

#[tokio::test]
async fn a_failed_test_quotes_nothing_from_the_other_side() {
    for (status, headers, reason) in [
        ("407 XXREASONXX", "", "HTTP 407"),
        (
            "302 Found",
            "Location: xxschemexx://XXHOSTXX/\r\n",
            "redirected",
        ),
        (
            "302 Found",
            "Location: http://10.0.0.5/XXPATHXX\r\n",
            "redirected",
        ),
    ] {
        let machine = Machine::default();
        let service = machine.start().await;
        let proxy = RecordingProxy::start(move |_| RecordingProxy::response(status, headers, b""));
        service.set(change(&proxy.url(), login())).await.unwrap();
        let test = service.test().await.unwrap();
        assert!(test.proxied);
        let problem = test.problem.expect("a problem");
        assert!(problem.contains(reason), "{problem}");
        assert!(!problem.to_lowercase().contains("xx"), "{problem}");
        assert_no_secret("test result", &problem);
        assert_eq!(proxy.requests(), [REQUEST]);
    }

    let service = Machine::default().start().await;
    let off = ProxyConfig {
        mode: ProxyMode::Off,
        ..ProxyConfig::default()
    };
    service
        .set(ProxyChange {
            config: off,
            login: ProxyLoginChange::Keep,
        })
        .await
        .unwrap();
    let test = service.test().await.unwrap();
    assert!(!test.proxied);
    assert!(test.problem.is_some_and(|text| text.contains("resolved")));
}

/// Everything logged on this thread.
#[derive(Clone, Default)]
struct Log(Arc<parking_lot::Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn context(elevated: bool) -> RequestContext {
    RequestContext {
        peer: PeerCredentials::Windows(WindowsPeer {
            pid: 42,
            user_sid: "S-1-5-21-1-2-3-1001".into(),
            is_local_system: false,
            is_elevated_admin: elevated,
            is_interactive: true,
        }),
        protocol_version: uplink_proto::handshake::PROTOCOL_VERSION,
    }
}

#[tokio::test]
async fn only_an_elevated_caller_changes_or_tests_the_proxy_and_nothing_reveals_the_login() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let machine = Machine::default();
    let proxy = answering();
    let state = AgentState::new(Arc::new(CollectorRegistry::new()), PrivilegeMode::Degraded);
    let pillar = AgentPillarService::new(Arc::new(state), Arc::new(NoLogControl))
        .with_proxy(machine.start().await);
    let set = |address: &str, login| {
        Command::Configure(ConfigureCommand::SetProxy(change(address, login)))
    };
    let test = Command::Configure(ConfigureCommand::TestProxy);

    for command in [set(&proxy.url(), login()), test.clone()] {
        let err = pillar.handle(command, &context(false)).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert_no_secret("refusal", &format!("{err:?}"));
    }
    assert_eq!(machine.row().await, None);
    assert_eq!(machine.secrets.entry(), None);
    assert_eq!(proxy.requests(), Vec::<String>::new());

    let mut replies = Vec::new();
    for (command, elevated) in [
        (set(&proxy.url(), login()), true),
        (test, true),
        (Command::Read(ReadCommand::Proxy), false),
    ] {
        replies.push(pillar.handle(command, &context(elevated)).await.unwrap());
    }
    assert!(matches!(&replies[2], Reply::Proxy(view) if view.password_set));
    let refused = set(&format!("http://{USERNAME}:{PASSWORD}@proxy"), login());
    pillar.handle(refused, &context(true)).await.unwrap_err();
    *machine.settings.saving.lock() = Saving::Fails;
    let failed = set("http://other.example.com", login());
    pillar.handle(failed, &context(true)).await.unwrap_err();

    assert!(signed_in(&proxy));
    for reply in &replies {
        assert_no_secret("reply", &format!("{reply:?}"));
        let frame = FrameCodec::encode(reply).unwrap();
        assert_no_secret("frame", &String::from_utf8_lossy(&frame));
    }
    let row = machine.row().await.expect("stored");
    assert_no_secret("settings row", &String::from_utf8_lossy(&row));
    assert!(machine
        .secrets
        .entry()
        .is_some_and(|entry| entry.contains(PASSWORD)));
    let logged = String::from_utf8_lossy(&log.0.lock()).into_owned();
    assert!(logged.contains("proxy setting changed over ipc"));
    assert!(logged.contains("proxy tested over ipc"));
    assert_no_secret("log", &logged);
}
