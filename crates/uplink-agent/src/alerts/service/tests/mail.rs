//! Mail channels: who may be sent a password without encryption, which
//! address is connected to, and what a refused channel looks like.

use std::net::{IpAddr, SocketAddr};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use uplink_core::net_guard::{GuardError, HostResolver, NetGuard};

use super::*;

pub(super) const PASSWORD: &str = "hunter2";
pub(super) const PUBLIC: &str = "8.8.8.8";

/// Answers every lookup with the same addresses.
struct Resolves(Vec<IpAddr>);

#[async_trait]
impl HostResolver for Resolves {
    async fn lookup(&self, _host: &str, _port: u16) -> Result<Vec<IpAddr>, GuardError> {
        match self.0.is_empty() {
            true => Err(GuardError::ResolutionFailed),
            false => Ok(self.0.clone()),
        }
    }
}

/// A mail server that takes every message, or refuses each session with
/// `refusal`, and keeps the commands it was sent.
pub(super) struct FakeMailServer {
    pub(super) address: SocketAddr,
    pub(super) commands: Arc<parking_lot::Mutex<Vec<String>>>,
}

impl FakeMailServer {
    pub(super) async fn start(ip: &str) -> Self {
        Self::answering(ip, None).await
    }

    async fn answering(ip: &str, refusal: Option<&'static str>) -> Self {
        let listener = TcpListener::bind((ip, 0)).await.expect("bind");
        let address = listener.local_addr().expect("address");
        let commands = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let seen = commands.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(Self::session(stream, refusal, seen.clone()));
            }
        });
        Self { address, commands }
    }

    async fn session(
        stream: tokio::net::TcpStream,
        refusal: Option<&'static str>,
        seen: Arc<parking_lot::Mutex<Vec<String>>>,
    ) -> std::io::Result<()> {
        let mut stream = BufReader::new(stream);
        let greeting = refusal.unwrap_or("220 fake");
        stream
            .write_all(format!("{greeting}\r\n").as_bytes())
            .await?;
        let mut in_message = false;
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            let line = line.trim_end().to_string();
            seen.lock().push(line.clone());
            let reply = match line.split(' ').next().unwrap_or_default() {
                "." if in_message => {
                    in_message = false;
                    "250 taken"
                }
                _ if in_message => continue,
                "EHLO" => "250-fake\r\n250 AUTH PLAIN LOGIN",
                "AUTH" => "235 welcome",
                "DATA" => {
                    in_message = true;
                    "354 go on"
                }
                "QUIT" => "221 bye",
                _ => "250 ok",
            };
            stream.write_all(format!("{reply}\r\n").as_bytes()).await?;
        }
    }

    pub(super) fn saw(&self, start: &str) -> bool {
        self.commands
            .lock()
            .iter()
            .any(|line| line.starts_with(start))
    }
}

/// A channel with a user name, so its password is used once one is stored.
pub(super) fn mail(host: &str, port: u16, tls: SmtpTls) -> ChannelConfig {
    ChannelConfig {
        id: "mail".into(),
        name: "Mail".into(),
        enabled: true,
        kind: ChannelKind::Smtp {
            host: host.into(),
            port,
            tls,
            username: Some("me".into()),
            username_set: false,
            from: "uplink@example.com".into(),
            to: vec!["me@example.com".into()],
            allow_private_networks: false,
        },
    }
}

/// The same channel with the local network allowed.
fn on_local_network(mut config: ChannelConfig) -> ChannelConfig {
    if let ChannelKind::Smtp {
        allow_private_networks,
        ..
    } = &mut config.kind
    {
        *allow_private_networks = true;
    }
    config
}

/// A hub under the policy the agent ships with, where every name resolves to
/// `answer`.
pub(super) async fn strict_hub(
    temp: &TempStore,
    settings: Arc<dyn SettingsStore>,
    answer: &[&str],
) -> Arc<AlertsHub> {
    let answer = answer.iter().map(|ip| ip.parse().expect("ip")).collect();
    let guard = NetGuard::strict().with_resolver(Arc::new(Resolves(answer)));
    let sender = HttpSender::with_guard(guard).expect("sender");
    AlertsHub::load_with_sender(deps(temp, settings), sender)
        .await
        .expect("hub")
}

/// A hub that finds `config` and its password already stored, as an earlier
/// version left them.
pub(super) async fn hub_with_stored(
    temp: &TempStore,
    config: ChannelConfig,
    answer: &[&str],
) -> Arc<AlertsHub> {
    let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
    settings
        .save_typed(&AlertsHub::key(CHANNELS), &vec![config])
        .await
        .expect("stored");
    deps(temp, settings.clone())
        .secrets
        .set("mail", PASSWORD)
        .expect("password stored");
    strict_hub(temp, settings, answer).await
}

pub(super) async fn save(hub: &AlertsHub, config: ChannelConfig) -> Result<(), RemoteError> {
    hub.configure(ConfigureCommand::UpsertChannel(config), None)
        .await
}

pub(super) async fn save_password(hub: &AlertsHub) -> Result<(), RemoteError> {
    let command = ConfigureCommand::SetChannelSecret {
        channel_id: "mail".into(),
        secret: Secret(PASSWORD.into()),
    };
    hub.configure(command, None).await
}

pub(super) async fn test_send(hub: &AlertsHub) -> Result<(), RemoteError> {
    let command = ConfigureCommand::TestChannel {
        channel_id: "mail".into(),
    };
    hub.configure(command, None).await
}

fn problem(hub: &AlertsHub) -> Option<String> {
    hub.channel_views().remove(0).problem
}

#[tokio::test]
async fn a_password_without_encryption_is_refused_on_save() {
    let temp = TempStore::open().await;
    let hub = strict_hub(&temp, Arc::new(MemorySettingsStore::default()), &[]).await;
    save(&hub, mail(PUBLIC, 25, SmtpTls::None))
        .await
        .expect("no password is stored yet");

    let err = save_password(&hub).await.expect_err("password refused");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert!(err.message.contains("STARTTLS"), "{}", err.message);
    assert!(!hub.channel_views()[0].secret_set, "it was not stored");

    save(&hub, mail(PUBLIC, 587, SmtpTls::StartTls))
        .await
        .expect("encryption on");
    save_password(&hub).await.expect("password stored");
    let err = save(&hub, mail(PUBLIC, 25, SmtpTls::None))
        .await
        .expect_err("encryption cannot be turned off again");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert!(err.message.contains("STARTTLS"), "{}", err.message);
}

/// The name says "this computer" while the checked address is a public one:
/// the address decides, and nothing is sent.
#[tokio::test]
async fn a_stored_channel_like_that_fails_with_the_reason_until_encryption_is_on() {
    use crate::alerts::fan_in::AlertFanIn;
    use uplink_core::collector::{Collector, CollectorHealth, PrivilegeMode};

    let server = FakeMailServer::start("127.0.0.1").await;
    let temp = TempStore::open().await;
    let stored = mail("localhost", server.address.port(), SmtpTls::None);
    let hub = hub_with_stored(&temp, stored, &[PUBLIC]).await;

    let shown = problem(&hub).expect("shown as failing before anything is sent");
    assert!(shown.contains("STARTTLS"), "{shown}");
    let (fan_in, _sink) = AlertFanIn::new(hub.clone(), PrivilegeMode::Degraded, 1);
    fan_in.start().await.expect("started");
    let health = fan_in.health();
    fan_in.stop().await.expect("stopped");
    assert!(
        matches!(&health, CollectorHealth::Degraded { reason } if reason.contains("channel 'mail'")),
        "{health:?}"
    );

    let err = test_send(&hub).await.expect_err("refused");
    assert_eq!(err.message, shown);
    assert!(server.commands.lock().is_empty(), "nothing was sent");

    // The form sends the stored user name back as "keep it".
    let mut edited = hub.channel_views().remove(0).config;
    if let ChannelKind::Smtp { tls, .. } = &mut edited.kind {
        *tls = SmtpTls::StartTls;
    }
    save(&hub, edited)
        .await
        .expect("encryption can be turned on");
    assert_eq!(problem(&hub), None);
}

#[tokio::test]
async fn a_stored_channel_like_that_can_be_turned_off() {
    let temp = TempStore::open().await;
    let stored = mail(PUBLIC, 25, SmtpTls::None);
    let hub = hub_with_stored(&temp, stored.clone(), &[]).await;
    assert!(problem(&hub).is_some());

    save(
        &hub,
        ChannelConfig {
            enabled: false,
            ..stored.clone()
        },
    )
    .await
    .expect("turned off");
    assert_eq!(problem(&hub), None, "a channel that is off is not failing");
    save(&hub, stored).await.expect_err("not on again as it is");
}

/// The service can start before the network is up.
#[tokio::test]
async fn a_stored_channel_survives_a_start_without_name_resolution() {
    let temp = TempStore::open().await;
    let encrypted = mail("mail.example.com", 587, SmtpTls::StartTls);
    let hub = hub_with_stored(&temp, encrypted, &[]).await;
    assert_eq!(problem(&hub), None);
    let err = test_send(&hub).await.expect_err("the name is unknown");
    assert!(err.message.contains("could not be resolved"), "{err:?}");

    let temp = TempStore::open().await;
    let plain = mail("mail.example.com", 25, SmtpTls::None);
    let hub = hub_with_stored(&temp, plain, &[]).await;
    assert!(problem(&hub).is_some_and(|shown| shown.contains("STARTTLS")));
}

#[tokio::test]
async fn a_mail_server_on_this_computer_gets_the_password_without_encryption() {
    let server = FakeMailServer::start("127.0.0.1").await;
    let temp = TempStore::open().await;
    let hub = strict_hub(&temp, Arc::new(MemorySettingsStore::default()), &[]).await;
    let config = mail("127.0.0.1", server.address.port(), SmtpTls::None);
    save(&hub, config).await.expect("saved");
    save_password(&hub).await.expect("password stored");
    test_send(&hub).await.expect("sent");

    assert_eq!(problem(&hub), None);
    assert!(server.saw("AUTH PLAIN"), "{:?}", server.commands.lock());
    assert!(server.saw("DATA"), "{:?}", server.commands.lock());
}

/// Name lookup says 127.0.0.2; a second lookup by the mail library would say
/// 127.0.0.1.
#[tokio::test]
async fn the_connection_goes_to_the_address_that_was_checked() {
    let server = FakeMailServer::start("127.0.0.2").await;
    let temp = TempStore::open().await;
    let stored = mail("localhost", server.address.port(), SmtpTls::None);
    let hub = hub_with_stored(&temp, stored, &["127.0.0.2"]).await;
    test_send(&hub).await.expect("sent to the checked address");
    assert!(server.saw("DATA"), "{:?}", server.commands.lock());
}

#[tokio::test]
async fn the_host_name_is_kept_for_the_encrypted_connection() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    let hello = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("connection");
        let mut hello = vec![0u8; 4096];
        let read = stream.read(&mut hello).await.expect("hello");
        hello.truncate(read);
        hello
    });
    let temp = TempStore::open().await;
    let stored = mail("mail.example.com", port, SmtpTls::Implicit);
    let hub = hub_with_stored(&temp, stored, &["127.0.0.1"]).await;
    test_send(&hub).await.expect_err("the server hangs up");

    let hello = tokio::time::timeout(Duration::from_secs(10), hello)
        .await
        .expect("connected")
        .expect("hello");
    let name = b"mail.example.com";
    assert!(hello.windows(name.len()).any(|part| part == name));
}

/// Half of the addresses would get the password in the clear.
#[tokio::test]
async fn one_address_elsewhere_is_enough_to_refuse_the_password() {
    let temp = TempStore::open().await;
    let stored = mail("mail.example.com", 25, SmtpTls::None);
    let hub = hub_with_stored(&temp, stored, &["127.0.0.1", PUBLIC]).await;
    assert!(problem(&hub).is_some_and(|shown| shown.contains("STARTTLS")));
}

#[tokio::test]
async fn a_mail_server_on_the_local_network_needs_the_choice() {
    let temp = TempStore::open().await;
    let hub = strict_hub(&temp, Arc::new(MemorySettingsStore::default()), &[]).await;
    let config = mail("192.168.1.9", 587, SmtpTls::StartTls);
    let err = save(&hub, config.clone()).await.expect_err("not allowed");
    assert_eq!(err.code, ErrorCode::BadRequest);
    assert!(err.message.contains("local network"), "{}", err.message);
    assert!(!err.message.contains("192.168"), "{}", err.message);

    save(&hub, on_local_network(config)).await.expect("allowed");
    save_password(&hub).await.expect("encrypted");

    // The choice opens the network, not the password rule.
    let plain = on_local_network(mail("192.168.1.9", 25, SmtpTls::None));
    let err = save(&hub, plain).await.expect_err("password refused");
    assert!(err.message.contains("STARTTLS"), "{}", err.message);

    // And no address that is never a mail server.
    for host in ["0.0.0.0", "224.0.0.1", "2002:c0a8:101::1"] {
        let config = on_local_network(mail(host, 587, SmtpTls::StartTls));
        let err = save(&hub, config).await.expect_err("never allowed");
        assert_eq!(err.code, ErrorCode::BadRequest, "{host}");
    }
}

/// The same words whether nothing listens or something answers, so the test
/// button tells nothing about other services.
#[tokio::test]
async fn a_failure_on_this_computer_or_the_local_network_has_one_fixed_text() {
    let banner = "554 router-9000 firmware 1.2";
    let server = FakeMailServer::answering("127.0.0.1", Some(banner)).await;
    let closed = {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        listener.local_addr().expect("address").port()
    };
    let mut texts = Vec::new();
    for port in [server.address.port(), closed] {
        let temp = TempStore::open().await;
        let stored = on_local_network(mail("mail.example.lan", port, SmtpTls::None));
        let hub = hub_with_stored(&temp, stored, &["127.0.0.1"]).await;
        texts.push(test_send(&hub).await.expect_err("not taken").message);
    }
    assert!(!texts[0].contains("router-9000"), "{texts:?}");
    assert_eq!(texts[0], texts[1]);
}
