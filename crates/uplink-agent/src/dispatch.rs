//! Pillar service registry and the per-command authorisation middleware.
//!
//! Adding a pillar to the agent:
//!
//! ```ignore
//! struct NetworkService { /* collectors, store handles */ }
//!
//! #[async_trait::async_trait]
//! impl PillarService for NetworkService {
//!     type Command = uplink_proto::network::Command;
//!     type Topic = uplink_proto::network::Topic; // or uplink_proto::pillar::NoTopic
//!     async fn handle(&self, command: Self::Command, ctx: &RequestContext)
//!         -> Result<uplink_proto::network::Response, RemoteError> { /* ... */ }
//!     async fn subscribe(&self, topic: Self::Topic, ctx: &RequestContext)
//!         -> Result<mpsc::Receiver<uplink_proto::network::Event>, RemoteError> { /* ... */ }
//! }
//!
//! AgentHost::builder().pillar(NetworkService { .. });
//! ```
//!
//! Services never see a request that has not passed [`Dispatcher`]'s checks.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;
use uplink_core::tier::PermissionTier;
use uplink_proto::codec::FrameCodec;
use uplink_proto::compat::PeerCompat;
use uplink_proto::envelope::{Request, Response, Subscribe};
use uplink_proto::error::{ErrorCode, PolkitDenial, RemoteError};
use uplink_proto::pillar::{PillarCommand, PillarTopic, NO_TOPIC_PILLAR};
use uplink_proto::transport::PeerCredentials;

use crate::authz::{ActClassifier, Authorizer, AuthzDecision, ConsentPolicy};

/// The pillars that may carry an `Act`-tier command. An `Act` request for any
/// other pillar is refused before lookup.
pub const ACT_PILLARS: &[&str] = &[uplink_proto::actions::PILLAR];

/// Per-connection context handed to services.
#[derive(Debug, Clone)]
pub struct RequestContext {
    pub peer: PeerCredentials,
    pub protocol_version: u16,
}

/// Typed implementation of one pillar inside the agent.
#[async_trait]
pub trait PillarService: Send + Sync + 'static {
    type Command: PillarCommand;
    type Topic: PillarTopic;

    async fn handle(
        &self,
        command: Self::Command,
        ctx: &RequestContext,
    ) -> Result<<Self::Command as PillarCommand>::Response, RemoteError>;

    /// Returns the event stream for `topic`. The stream ends when the
    /// returned receiver is dropped (unsubscribe/disconnect), so producers
    /// should stop when `send` fails.
    async fn subscribe(
        &self,
        topic: Self::Topic,
        ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<<Self::Topic as PillarTopic>::Event>, RemoteError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RegistrationError {
    #[error("pillar '{0}' is already registered")]
    Duplicate(&'static str),
    #[error("pillar '{command}' declares topic type of pillar '{topic}'")]
    TopicPillarMismatch {
        command: &'static str,
        topic: &'static str,
    },
}

#[async_trait]
trait ErasedPillar: Send + Sync {
    fn command_tier(&self, body: &[u8]) -> Result<PermissionTier, RemoteError>;
    fn topic_tier(&self, topic: &[u8]) -> Result<PermissionTier, RemoteError>;
    async fn handle(&self, request: &Request, ctx: &RequestContext)
        -> Result<Vec<u8>, RemoteError>;
    async fn subscribe(
        &self,
        topic: &[u8],
        ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<Vec<u8>>, RemoteError>;
}

struct Erased<S>(S);

impl<S: PillarService> Erased<S> {
    async fn run(&self, body: &[u8], ctx: &RequestContext) -> Result<Vec<u8>, RemoteError> {
        let command =
            FrameCodec::decode::<S::Command>(body).map_err(|err| bad_request("command", err))?;
        let response = self.0.handle(command, ctx).await?;
        FrameCodec::encode(&response).map_err(|err| {
            RemoteError::new(
                ErrorCode::Internal,
                format!("failed to encode response: {err}"),
            )
        })
    }
}

fn bad_request(what: &str, err: impl std::fmt::Display) -> RemoteError {
    tracing::debug!(%err, what, "request could not be decoded");
    RemoteError::new(
        ErrorCode::BadRequest,
        "The request was not understood. Make sure Arcane Uplink and its service are the same version, then try again.",
    )
}

#[async_trait]
impl<S: PillarService> ErasedPillar for Erased<S> {
    fn command_tier(&self, body: &[u8]) -> Result<PermissionTier, RemoteError> {
        FrameCodec::decode::<S::Command>(body)
            .map(|command| command.tier())
            .map_err(|err| bad_request("command", err))
    }

    fn topic_tier(&self, topic: &[u8]) -> Result<PermissionTier, RemoteError> {
        FrameCodec::decode::<S::Topic>(topic)
            .map(|topic| topic.tier())
            .map_err(|err| bad_request("topic", err))
    }

    async fn handle(
        &self,
        request: &Request,
        ctx: &RequestContext,
    ) -> Result<Vec<u8>, RemoteError> {
        let peer = PeerCompat::new(ctx.protocol_version);
        let completed = match peer.missing_settings(request) {
            // Without the stored value the save would reset it, so a failed
            // read refuses the save.
            Some(missing) => {
                let stored = self.run(missing.query(), ctx).await?;
                missing.completed(&stored)
            }
            None => None,
        };
        self.run(completed.as_deref().unwrap_or(&request.body), ctx)
            .await
    }

    async fn subscribe(
        &self,
        topic: &[u8],
        ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<Vec<u8>>, RemoteError> {
        let topic =
            FrameCodec::decode::<S::Topic>(topic).map_err(|err| bad_request("topic", err))?;
        let mut typed = self.0.subscribe(topic, ctx).await?;
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            loop {
                // A quiet topic never fails a send, so watch for the
                // subscriber leaving as well.
                let event = tokio::select! {
                    event = typed.recv() => event,
                    () = tx.closed() => break,
                };
                let Some(event) = event else { break };
                match FrameCodec::encode(&event) {
                    Ok(bytes) => {
                        if tx.send(bytes).await.is_err() {
                            break;
                        }
                    }
                    Err(err) => tracing::error!(%err, "failed to encode event; dropping it"),
                }
            }
        });
        Ok(rx)
    }
}

/// Owns the registered pillars and applies authorisation before dispatch.
pub struct Dispatcher {
    pillars: HashMap<&'static str, Arc<dyn ErasedPillar>>,
    authorizer: Arc<dyn Authorizer>,
}

enum BodyKind {
    Command,
    Topic,
}

impl Dispatcher {
    pub fn new(authorizer: Arc<dyn Authorizer>) -> Self {
        Self {
            pillars: HashMap::new(),
            authorizer,
        }
    }

    pub fn register<S: PillarService>(&mut self, service: S) -> Result<(), RegistrationError> {
        let pillar = <S::Command as PillarCommand>::PILLAR;
        let topic_pillar = <S::Topic as PillarTopic>::PILLAR;
        if topic_pillar != pillar && topic_pillar != NO_TOPIC_PILLAR {
            return Err(RegistrationError::TopicPillarMismatch {
                command: pillar,
                topic: topic_pillar,
            });
        }
        if self.pillars.contains_key(pillar) {
            return Err(RegistrationError::Duplicate(pillar));
        }
        self.pillars.insert(pillar, Arc::new(Erased(service)));
        Ok(())
    }

    pub fn authorizer(&self) -> &Arc<dyn Authorizer> {
        &self.authorizer
    }

    pub fn pillar_names(&self) -> Vec<&'static str> {
        let mut names: Vec<_> = self.pillars.keys().copied().collect();
        names.sort_unstable();
        names
    }

    /// Authorises and handles one request, always producing a response.
    pub async fn handle_request(&self, request: &Request, ctx: &RequestContext) -> Response {
        let result = async {
            let pillar = self
                .authorize(
                    request.tier,
                    &request.pillar,
                    &request.body,
                    BodyKind::Command,
                    ctx,
                )
                .await?;
            pillar.handle(request, ctx).await
        }
        .await;
        match result {
            Ok(body) => Response::Ok { body },
            Err(err) => Response::Error(err),
        }
    }

    /// Authorises a subscription and returns its encoded event stream.
    pub async fn open_subscription(
        &self,
        subscribe: &Subscribe,
        ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<Vec<u8>>, RemoteError> {
        let pillar = self
            .authorize(
                subscribe.tier,
                &subscribe.pillar,
                &subscribe.topic,
                BodyKind::Topic,
                ctx,
            )
            .await?;
        pillar.subscribe(&subscribe.topic, ctx).await
    }

    /// The authorisation middleware. Order matters:
    ///
    /// 1. `Act` declared for a pillar not in [`ACT_PILLARS`], or for any
    ///    subscription: authorise the caller for `Act`, then refuse as
    ///    `Unimplemented` (or `PermissionDenied` if not authorised) - before
    ///    any pillar lookup or body decoding, so no default-allow path exists.
    /// 2. Unknown pillar -> `UnknownPillar`.
    /// 3. Derive the tier from the decoded body; it must equal the declared
    ///    tier (`TierMismatch`), so a client cannot smuggle a `Configure`
    ///    command under a `Read` label.
    /// 4. Derived `Act`: outside [`ACT_PILLARS`] -> step 1; inside, the
    ///    authorizer checks `Act` for the command's
    ///    [`ActClass`](uplink_proto::actions::ActClass)
    ///    ([`Authorizer::authorize_act`]), which picks the polkit action on
    ///    Linux.
    /// 5. Authorizer check for the derived tier -> `PermissionDenied`. A
    ///    `Configure` command also passes its [`ConsentClass`](crate::authz::ConsentClass)
    ///    ([`ConsentPolicy::request_class`]), which picks the polkit action on
    ///    Linux; topics and `Read` commands are checked by tier alone.
    ///
    /// Only the `actions` pillar has an `Act` namespace; it is the single
    /// entry in [`ACT_PILLARS`], so every other pillar stays fail-closed with
    /// no per-pillar exception to audit.
    async fn authorize(
        &self,
        declared: PermissionTier,
        pillar_name: &str,
        body: &[u8],
        kind: BodyKind,
        ctx: &RequestContext,
    ) -> Result<Arc<dyn ErasedPillar>, RemoteError> {
        let act_pillar = ACT_PILLARS.contains(&pillar_name);
        if declared == PermissionTier::Act && (!act_pillar || matches!(kind, BodyKind::Topic)) {
            return Err(self.refuse_act(pillar_name, ctx).await);
        }
        let pillar = self.pillars.get(pillar_name).cloned().ok_or_else(|| {
            RemoteError::new(
                ErrorCode::UnknownPillar,
                format!("no pillar named '{pillar_name}'"),
            )
        })?;
        let derived = match kind {
            BodyKind::Command => pillar.command_tier(body)?,
            BodyKind::Topic => pillar.topic_tier(body)?,
        };
        if derived != declared {
            tracing::warn!(peer = %ctx.peer, pillar = pillar_name, ?declared, ?derived, "tier mismatch");
            return Err(RemoteError::new(
                ErrorCode::TierMismatch,
                format!("declared tier {declared:?} but the body belongs to {derived:?}"),
            ));
        }
        if derived == PermissionTier::Act {
            if !act_pillar || !matches!(kind, BodyKind::Command) {
                return Err(self.refuse_act(pillar_name, ctx).await);
            }
            let class = ActClassifier::request_class(pillar_name, body);
            return match self.authorizer.authorize_act(&ctx.peer, class).await {
                AuthzDecision::Allow => Ok(pillar),
                AuthzDecision::Deny { reason } => {
                    tracing::warn!(peer = %ctx.peer, pillar = pillar_name, ?class, %reason, "Act-tier request denied");
                    Err(Self::denied(&reason))
                }
            };
        }
        let (decision, class) = match kind {
            BodyKind::Command if derived == PermissionTier::Configure => {
                let class = ConsentPolicy::request_class(pillar_name, body);
                let decision = self
                    .authorizer
                    .authorize_command(&ctx.peer, derived, class)
                    .await;
                (decision, Some(class))
            }
            _ => (self.authorizer.authorize(&ctx.peer, derived).await, None),
        };
        match decision {
            AuthzDecision::Allow => Ok(pillar),
            AuthzDecision::Deny { reason } => {
                tracing::warn!(peer = %ctx.peer, pillar = pillar_name, tier = ?derived, ?class, %reason, "request denied");
                Err(Self::denied(&reason))
            }
        }
    }

    async fn refuse_act(&self, pillar_name: &str, ctx: &RequestContext) -> RemoteError {
        match self
            .authorizer
            .authorize(&ctx.peer, PermissionTier::Act)
            .await
        {
            AuthzDecision::Deny { reason } => {
                tracing::warn!(peer = %ctx.peer, pillar = pillar_name, %reason, "Act-tier request denied");
                Self::denied(&reason)
            }
            AuthzDecision::Allow => {
                tracing::info!(peer = %ctx.peer, pillar = pillar_name, "Act-tier request refused: not implemented");
                RemoteError::new(
                    ErrorCode::Unimplemented,
                    "no Act-tier commands are implemented",
                )
            }
        }
    }

    /// The `PermissionDenied` reply for an authorizer's denial. The Linux authorizer's polkit
    /// denials carry the system error text; only the stable [`PolkitDenial`] reason leaves the
    /// agent, and the full text stays in the log.
    fn denied(reason: &str) -> RemoteError {
        let sent = match Self::polkit_denial(reason) {
            Some(denial) => denial.reason(),
            None => reason.to_owned(),
        };
        RemoteError::new(ErrorCode::PermissionDenied, sent)
    }

    /// Recognises the polkit denial texts of the Linux authorizer.
    fn polkit_denial(reason: &str) -> Option<PolkitDenial> {
        if let Some(action) = reason.strip_prefix("polkit denied ") {
            return Some(PolkitDenial::Refused {
                action: action.to_owned(),
            });
        }
        if reason.starts_with("polkit check for ") {
            return Some(PolkitDenial::CheckFailed);
        }
        (reason == "peer process cannot be identified for polkit")
            .then_some(PolkitDenial::UnidentifiedCaller)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::agent;
    use uplink_proto::pillar::NoTopic;
    use uplink_proto::transport::WindowsPeer;

    struct FixedTier(PermissionTier);

    #[async_trait]
    impl Authorizer for FixedTier {
        async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
            AuthzDecision::Allow
        }
        async fn authorize(
            &self,
            _peer: &PeerCredentials,
            required: PermissionTier,
        ) -> AuthzDecision {
            if self.0.satisfies(required) {
                AuthzDecision::Allow
            } else {
                AuthzDecision::deny("insufficient tier")
            }
        }
    }

    struct EchoAgent;

    #[async_trait]
    impl PillarService for EchoAgent {
        type Command = agent::Command;
        type Topic = NoTopic;

        async fn handle(
            &self,
            _command: agent::Command,
            _ctx: &RequestContext,
        ) -> Result<agent::Response, RemoteError> {
            Ok(agent::Response::Ack)
        }

        async fn subscribe(
            &self,
            topic: NoTopic,
            _ctx: &RequestContext,
        ) -> Result<mpsc::Receiver<NoTopic>, RemoteError> {
            match topic {}
        }
    }

    fn ctx() -> RequestContext {
        RequestContext {
            peer: PeerCredentials::Windows(WindowsPeer {
                pid: 1,
                user_sid: "S-1-5-21-1".into(),
                is_local_system: false,
                is_elevated_admin: false,
                is_interactive: true,
            }),
            protocol_version: 1,
        }
    }

    fn dispatcher(tier: PermissionTier) -> Dispatcher {
        let mut dispatcher = Dispatcher::new(Arc::new(FixedTier(tier)));
        dispatcher.register(EchoAgent).unwrap();
        dispatcher
    }

    fn read_request() -> Request {
        Request::from_command(&agent::Command::Read(agent::ReadCommand::Status)).unwrap()
    }

    fn configure_request() -> Request {
        Request::from_command(&agent::Command::Configure(
            agent::ConfigureCommand::SetLogLevel {
                level: agent::LogLevel::Info,
            },
        ))
        .unwrap()
    }

    fn error_code(response: Response) -> Option<ErrorCode> {
        match response {
            Response::Error(err) => Some(err.code),
            _ => None,
        }
    }

    #[tokio::test]
    async fn allowed_requests_reach_the_service() {
        let d = dispatcher(PermissionTier::Configure);
        assert!(matches!(
            d.handle_request(&read_request(), &ctx()).await,
            Response::Ok { .. }
        ));
        assert!(matches!(
            d.handle_request(&configure_request(), &ctx()).await,
            Response::Ok { .. }
        ));
    }

    /// Admits only `LocalSetting`/`Egress` Configure commands, the shape of a
    /// Linux socket-group member who cannot pass `auth_admin`, and records
    /// which entry point each check used.
    #[derive(Default)]
    struct ClassRecorder {
        calls: std::sync::Mutex<Vec<(PermissionTier, Option<crate::authz::ConsentClass>)>>,
    }

    #[async_trait]
    impl Authorizer for ClassRecorder {
        async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
            AuthzDecision::Allow
        }
        async fn authorize(
            &self,
            _peer: &PeerCredentials,
            required: PermissionTier,
        ) -> AuthzDecision {
            self.calls.lock().unwrap().push((required, None));
            if required == PermissionTier::Read {
                AuthzDecision::Allow
            } else {
                AuthzDecision::deny("auth_admin")
            }
        }
        async fn authorize_command(
            &self,
            _peer: &PeerCredentials,
            required: PermissionTier,
            class: crate::authz::ConsentClass,
        ) -> AuthzDecision {
            self.calls.lock().unwrap().push((required, Some(class)));
            match class {
                crate::authz::ConsentClass::Privileged => AuthzDecision::deny("auth_admin"),
                _ => AuthzDecision::Allow,
            }
        }
    }

    #[tokio::test]
    async fn configure_commands_carry_their_consent_class_to_the_authorizer() {
        use crate::authz::ConsentClass;

        let recorder = Arc::new(ClassRecorder::default());
        let mut d = Dispatcher::new(Arc::clone(&recorder) as Arc<dyn Authorizer>);
        d.register(EchoAgent).unwrap();

        assert!(matches!(
            d.handle_request(&read_request(), &ctx()).await,
            Response::Ok { .. }
        ));
        assert!(matches!(
            d.handle_request(&configure_request(), &ctx()).await,
            Response::Ok { .. }
        ));
        let privileged = Request::from_command(&agent::Command::Configure(
            agent::ConfigureCommand::RotateLocalApiToken,
        ))
        .unwrap();
        assert_eq!(
            error_code(d.handle_request(&privileged, &ctx()).await),
            Some(ErrorCode::PermissionDenied)
        );
        assert_eq!(
            *recorder.calls.lock().unwrap(),
            vec![
                (PermissionTier::Read, None),
                (PermissionTier::Configure, Some(ConsentClass::LocalSetting)),
                (PermissionTier::Configure, Some(ConsentClass::Privileged)),
            ]
        );
    }

    #[tokio::test]
    async fn insufficient_tier_is_denied() {
        let d = dispatcher(PermissionTier::Read);
        assert_eq!(
            error_code(d.handle_request(&configure_request(), &ctx()).await),
            Some(ErrorCode::PermissionDenied)
        );
    }

    /// Denies every non-read request with a fixed authorizer reason.
    struct DenyWith(&'static str);

    #[async_trait]
    impl Authorizer for DenyWith {
        async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
            AuthzDecision::Allow
        }
        async fn authorize(
            &self,
            _peer: &PeerCredentials,
            required: PermissionTier,
        ) -> AuthzDecision {
            if required == PermissionTier::Read {
                AuthzDecision::Allow
            } else {
                AuthzDecision::deny(self.0)
            }
        }
    }

    async fn denial_message(raw: &'static str) -> String {
        let mut d = Dispatcher::new(Arc::new(DenyWith(raw)));
        d.register(EchoAgent).unwrap();
        match d.handle_request(&configure_request(), &ctx()).await {
            Response::Error(err) => {
                assert_eq!(err.code, ErrorCode::PermissionDenied);
                err.message
            }
            other => panic!("expected a denial, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn polkit_denials_reach_the_client_as_stable_reasons() {
        assert_eq!(
            denial_message("polkit denied dev.arcaneuplink.configure-egress").await,
            "polkit refused dev.arcaneuplink.configure-egress"
        );
        let failed = denial_message(
            "polkit check for dev.arcaneuplink.configure-egress failed: \
             org.freedesktop.DBus.Error.ServiceUnknown: /run/user/1001/bus",
        )
        .await;
        assert_eq!(failed, "polkit check failed");
        assert_eq!(
            denial_message("peer process cannot be identified for polkit").await,
            "could not identify the calling process"
        );
        assert_eq!(
            denial_message("insufficient tier").await,
            "insufficient tier"
        );
    }

    #[tokio::test]
    async fn act_tier_is_denied_or_unimplemented_never_dispatched() {
        let mut request = read_request();
        request.tier = PermissionTier::Act;
        for (tier, expected) in [
            (PermissionTier::Read, ErrorCode::PermissionDenied),
            (PermissionTier::Configure, ErrorCode::PermissionDenied),
            (PermissionTier::Act, ErrorCode::Unimplemented),
        ] {
            let d = dispatcher(tier);
            assert_eq!(
                error_code(d.handle_request(&request, &ctx()).await),
                Some(expected)
            );
        }

        // Unknown pillar and garbage body under Act still end in the Act path.
        let garbage = Request {
            tier: PermissionTier::Act,
            pillar: "does-not-exist".into(),
            body: vec![0xC1],
            defaulted: None,
        };
        assert_eq!(
            error_code(
                dispatcher(PermissionTier::Act)
                    .handle_request(&garbage, &ctx())
                    .await
            ),
            Some(ErrorCode::Unimplemented)
        );

        let subscribe = Subscribe {
            tier: PermissionTier::Act,
            pillar: "agent".into(),
            topic: vec![],
        };
        let err = dispatcher(PermissionTier::Read)
            .open_subscription(&subscribe, &ctx())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);
    }

    #[tokio::test]
    async fn declared_tier_must_match_the_body() {
        let d = dispatcher(PermissionTier::Configure);
        let mut smuggled = configure_request();
        smuggled.tier = PermissionTier::Read;
        assert_eq!(
            error_code(d.handle_request(&smuggled, &ctx()).await),
            Some(ErrorCode::TierMismatch)
        );
    }

    #[tokio::test]
    async fn unknown_pillars_and_bad_bodies_are_rejected() {
        let d = dispatcher(PermissionTier::Configure);
        let mut unknown = read_request();
        unknown.pillar = "nope".into();
        assert_eq!(
            error_code(d.handle_request(&unknown, &ctx()).await),
            Some(ErrorCode::UnknownPillar)
        );

        let mut bad = read_request();
        bad.body = vec![0xC1];
        assert_eq!(
            error_code(d.handle_request(&bad, &ctx()).await),
            Some(ErrorCode::BadRequest)
        );

        let no_topics = Subscribe {
            tier: PermissionTier::Read,
            pillar: "agent".into(),
            topic: FrameCodec::encode(&agent::Topic::Status { interval_ms: 1000 }).unwrap(),
        };
        assert_eq!(
            d.open_subscription(&no_topics, &ctx())
                .await
                .unwrap_err()
                .code,
            ErrorCode::BadRequest
        );
    }

    /// A status topic that never publishes.
    #[derive(Default)]
    struct QuietAgent(std::sync::Mutex<Vec<mpsc::Sender<agent::Event>>>);

    #[async_trait]
    impl PillarService for QuietAgent {
        type Command = agent::Command;
        type Topic = agent::Topic;

        async fn handle(
            &self,
            _command: agent::Command,
            _ctx: &RequestContext,
        ) -> Result<agent::Response, RemoteError> {
            Ok(agent::Response::Ack)
        }

        async fn subscribe(
            &self,
            _topic: agent::Topic,
            _ctx: &RequestContext,
        ) -> Result<mpsc::Receiver<agent::Event>, RemoteError> {
            let (tx, rx) = mpsc::channel(1);
            self.0.lock().unwrap().push(tx);
            Ok(rx)
        }
    }

    #[tokio::test]
    async fn unsubscribing_from_a_quiet_topic_leaves_no_tasks() {
        let mut d = Dispatcher::new(Arc::new(FixedTier(PermissionTier::Read)));
        d.register(QuietAgent::default()).unwrap();
        let subscribe = Subscribe {
            tier: PermissionTier::Read,
            pillar: "agent".into(),
            topic: FrameCodec::encode(&agent::Topic::Status { interval_ms: 1000 }).unwrap(),
        };
        for _ in 0..1000 {
            drop(d.open_subscription(&subscribe, &ctx()).await.unwrap());
        }

        let metrics = tokio::runtime::Handle::current().metrics();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while metrics.num_alive_tasks() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("every forwarder ends");
    }

    #[test]
    fn duplicate_registration_is_refused() {
        let mut d = dispatcher(PermissionTier::Read);
        assert!(matches!(
            d.register(EchoAgent),
            Err(RegistrationError::Duplicate("agent"))
        ));
    }
}
