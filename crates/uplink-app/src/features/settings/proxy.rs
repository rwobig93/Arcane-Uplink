//! Service tab, proxy part.
//!
//! The user name and password are write-only: the service reports only whether they are stored,
//! and what was typed is dropped once a save succeeds. Testing goes through the service, which
//! alone holds the saved sign-in data.

use iced::widget::{column, row};
use iced::{Alignment, Element, Task};
use uplink_proto::agent::{
    EffectiveProxy, ProxyChange, ProxyConfig, ProxyLoginChange, ProxyMode, ProxyOrigin, ProxyTest,
    ProxyView,
};
use uplink_proto::alerts::Secret;

use super::client::{Failure, SettingsClient};
use super::form::{action, choices, error_line, field, hint, panel, text_field, Save};
use crate::kit::badge::{Badge, Tone};
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::{ButtonKind, Palette};

const SAVE_FAILED: &str = "Could not save the proxy settings";
const TEST_FAILED: &str = "Could not test the proxy";
const TEST_NEEDS_SAVE: &str = "Save your changes to test them. The test uses the saved setting.";
const LOGIN_DROPPED: &str = "Saving this address deletes the saved user name and password. \
     Enter them again for the new address.";
const CLEAR_TEXT_LOGIN: &str = "The user name and password go to an http:// proxy unencrypted, \
     so others on the network can read them.";

#[derive(Debug, Clone)]
pub enum Message {
    Load,
    Loaded(Result<ProxyView, Failure>),
    Mode(ProxyMode),
    Address(String),
    Bypass(String),
    Username(String),
    Password(Secret),
    ReplaceLogin,
    RemoveLogin,
    KeepLogin,
    Apply,
    Applied(Result<ProxyView, Failure>),
    Test,
    Tested(Result<ProxyTest, Failure>),
}

/// The unsaved change to the stored user name and password.
#[derive(Debug, Default, PartialEq)]
enum LoginEdit {
    #[default]
    Untouched,
    Typing {
        username: String,
        password: Secret,
    },
    Remove,
}

#[derive(Debug, Default)]
pub struct State {
    view: Option<ProxyView>,
    /// The service is too old to have a proxy setting.
    unsupported: bool,
    loading: bool,
    unavailable: bool,
    /// `None` follows the service's value until the user edits it.
    mode: Option<ProxyMode>,
    address: Option<String>,
    bypass: Option<String>,
    login: LoginEdit,
    save: Save,
    testing: bool,
    tested: Option<ProxyTest>,
}

/// The address in a form two spellings of one proxy share.
fn canonical(address: &str) -> String {
    let address = address.trim().trim_end_matches('/').to_ascii_lowercase();
    let (scheme, rest) = address.split_once("://").unwrap_or(("http", &address));
    let default_port = if scheme == "https" { ":443" } else { ":80" };
    let rest = rest.strip_suffix(default_port).unwrap_or(rest);
    format!("{scheme}://{rest}")
}

fn in_use(scheme: &str, proxy: Option<&EffectiveProxy>) -> String {
    let Some(proxy) = proxy else {
        return format!("{scheme} addresses: direct connection");
    };
    let origin = match &proxy.origin {
        ProxyOrigin::Setting => "this setting".to_owned(),
        ProxyOrigin::Variable(name) => format!("the {name} variable"),
    };
    match &proxy.address {
        Some(address) => {
            let signs_in = if proxy.signs_in { ", with sign-in" } else { "" };
            format!("{scheme} addresses: {address}, from {origin}{signs_in}")
        }
        None => format!(
            "{scheme} addresses: the proxy from {origin} cannot be used, so requests that need it \
             fail"
        ),
    }
}

fn test_summary(test: &ProxyTest) -> String {
    let route = if test.proxied {
        "through the proxy"
    } else {
        "without a proxy"
    };
    match &test.problem {
        None => format!("The update server was reached {route}."),
        Some(problem) => {
            let mut chars = problem.trim_end_matches('.').chars();
            let first = chars.next().into_iter().flat_map(char::to_uppercase);
            let problem: String = first.chain(chars).collect();
            if test.unsent {
                format!("The test failed. {problem}.")
            } else {
                format!("The test {route} failed. {problem}.")
            }
        }
    }
}

impl State {
    /// A save or unsaved values.
    pub fn blocks_restart(&self) -> bool {
        self.save.is_pending() || self.is_dirty()
    }

    pub fn load(&mut self, client: &SettingsClient) -> Task<Message> {
        self.loading = true;
        Task::perform(client.clone().proxy(), Message::Loaded)
    }

    fn adopt(&mut self, view: ProxyView) {
        if self.view.as_ref() != Some(&view) {
            self.tested = None;
        }
        self.view = Some(view);
        self.unsupported = false;
        self.unavailable = false;
    }

    fn stored(&self) -> ProxyConfig {
        self.view
            .as_ref()
            .map(|v| v.config.clone())
            .unwrap_or_default()
    }

    fn login_saved(&self) -> bool {
        self.view.as_ref().is_some_and(|v| v.username_set)
    }

    fn mode_value(&self) -> ProxyMode {
        self.mode.unwrap_or_else(|| self.stored().mode)
    }

    fn address_text(&self) -> String {
        self.address
            .clone()
            .unwrap_or_else(|| self.stored().address)
    }

    fn bypass_text(&self) -> String {
        self.bypass
            .clone()
            .unwrap_or_else(|| self.stored().bypass.join(", "))
    }

    /// What a save sends. Outside manual mode the fields are hidden, so the stored address and
    /// exceptions are sent back unchanged.
    fn change(&self) -> ProxyChange {
        let mode = self.mode_value();
        let manual = mode == ProxyMode::Manual;
        let mut config = self.stored();
        config.mode = mode;
        if manual {
            config.address = self.address_text().trim().to_owned();
            config.bypass = self
                .bypass_text()
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned)
                .collect();
        }
        let login = match &self.login {
            LoginEdit::Remove => ProxyLoginChange::Remove,
            LoginEdit::Typing { username, password }
                if manual && !(username.is_empty() && password.0.is_empty()) =>
            {
                ProxyLoginChange::Set {
                    username: Secret(username.clone()),
                    password: password.clone(),
                }
            }
            _ => ProxyLoginChange::Keep,
        };
        ProxyChange { config, login }
    }

    fn is_dirty(&self) -> bool {
        self.view.as_ref().is_some_and(|view| {
            let change = self.change();
            change.config != view.config || change.login != ProxyLoginChange::Keep
        })
    }

    /// Why the edited values cannot be saved.
    fn invalid(&self) -> Option<&'static str> {
        let change = self.change();
        if change.config.mode == ProxyMode::Manual && change.config.address.is_empty() {
            return Some("Enter the proxy address.");
        }
        match change.login {
            ProxyLoginChange::Set { username, .. } if username.0.is_empty() => {
                Some("Enter a user name, or clear the password.")
            }
            _ => None,
        }
    }

    fn address_changed(&self) -> bool {
        canonical(&self.change().config.address) != canonical(&self.stored().address)
    }

    /// Saving would delete the stored user name and password.
    fn drops_login(&self) -> bool {
        self.login_saved() && self.login == LoginEdit::Untouched && self.address_changed()
    }

    fn sends_login_in_clear(&self) -> bool {
        let change = self.change();
        match change.config.mode {
            ProxyMode::Off => false,
            ProxyMode::System => self.view.as_ref().is_some_and(|view| {
                [&view.http, &view.https]
                    .into_iter()
                    .flatten()
                    .any(|proxy| {
                        proxy.signs_in
                            && proxy
                                .address
                                .as_ref()
                                .is_some_and(|a| canonical(a).starts_with("http://"))
                    })
            }),
            ProxyMode::Manual => {
                let sends = match change.login {
                    ProxyLoginChange::Set { .. } => true,
                    ProxyLoginChange::Remove => false,
                    ProxyLoginChange::Keep => self.login_saved() && !self.address_changed(),
                };
                sends && canonical(&change.config.address).starts_with("http://")
            }
        }
    }

    fn edited(&mut self) {
        self.save = Save::Idle;
        self.tested = None;
    }

    fn typing(&mut self) -> (&mut String, &mut Secret) {
        if !matches!(self.login, LoginEdit::Typing { .. }) {
            self.login = LoginEdit::Typing {
                username: String::new(),
                password: Secret(String::new()),
            };
        }
        match &mut self.login {
            LoginEdit::Typing { username, password } => (username, password),
            _ => unreachable!("set above"),
        }
    }

    pub fn update(
        &mut self,
        message: Message,
        client: &SettingsClient,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        match message {
            Message::Load => return self.load(client),
            Message::Loaded(result) => {
                self.loading = false;
                match result {
                    Ok(view) => self.adopt(view),
                    // A service without the command cannot read it.
                    Err(Failure::Rejected { code, .. }) if code == "BadRequest" => {
                        *self = Self {
                            unsupported: true,
                            ..Self::default()
                        };
                    }
                    Err(failure) => self.unavailable = failure.is_unavailable(),
                }
            }
            Message::Mode(mode) => {
                self.mode = Some(mode);
                self.edited();
            }
            Message::Address(text) => {
                self.address = Some(text);
                self.edited();
            }
            Message::Bypass(text) => {
                self.bypass = Some(text);
                self.edited();
            }
            Message::Username(text) => {
                *self.typing().0 = text;
                self.edited();
            }
            Message::Password(text) => {
                *self.typing().1 = text;
                self.edited();
            }
            Message::ReplaceLogin => {
                self.typing();
                self.edited();
            }
            Message::RemoveLogin => {
                self.login = LoginEdit::Remove;
                self.edited();
            }
            Message::KeepLogin => {
                self.login = LoginEdit::Untouched;
                self.edited();
            }
            Message::Apply => {
                if self.view.is_none() || self.save.is_pending() || self.invalid().is_some() {
                    return Task::none();
                }
                self.save = Save::Pending;
                self.tested = None;
                return Task::perform(client.clone().set_proxy(self.change()), Message::Applied);
            }
            Message::Applied(result) => {
                self.save.finish(SAVE_FAILED, &result, ctx);
                if let Ok(view) = result {
                    self.mode = None;
                    self.address = None;
                    self.bypass = None;
                    self.login = LoginEdit::Untouched;
                    self.adopt(view);
                }
            }
            Message::Test => {
                if self.testing || self.save.is_pending() || self.is_dirty() {
                    return Task::none();
                }
                self.testing = true;
                self.tested = None;
                return Task::perform(client.clone().test_proxy(), Message::Tested);
            }
            Message::Tested(result) => {
                self.testing = false;
                match result {
                    // Edits made while the test ran are not what it tested.
                    Ok(test) => self.tested = (!self.is_dirty()).then_some(test),
                    Err(failure) => {
                        ctx.toast_failure(TEST_FAILED, &failure);
                    }
                }
            }
        }
        Task::none()
    }

    /// The panel; `None` for a service without proxy settings, and before the first reply.
    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        if self.unsupported || (self.view.is_none() && self.loading) {
            return None;
        }
        let p = ctx.palette;
        let mut body = column![hint(
            "The proxy the service uses for update checks and downloads, location databases, \
             notifications (not email) and HTTP checks. Changing or testing it needs \
             administrator rights.",
            p,
        )]
        .spacing(12);
        let Some(view) = self.view.as_ref().filter(|_| !self.unavailable) else {
            body = body.push(hint(
                "Connect to the Arcane Uplink service to view or change the proxy settings.",
                p,
            ));
            return Some(panel("Proxy", body, p));
        };

        if let Some(problem) = &view.problem {
            body = body.push(error_line(problem.as_str(), p));
        }
        let mode = self.mode_value();
        body = body.push(choices(
            &[
                (ProxyMode::System, "Environment variables"),
                (ProxyMode::Manual, "Manual"),
                (ProxyMode::Off, "No proxy"),
            ],
            mode,
            Message::Mode,
            p,
        ));
        match mode {
            ProxyMode::System => {
                body = body.push(hint(
                    "Uses the HTTP_PROXY, HTTPS_PROXY, ALL_PROXY and NO_PROXY variables of the \
                     service, not those of your account.",
                    p,
                ));
            }
            ProxyMode::Off => {
                body = body.push(hint(
                    "The service connects directly and ignores the proxy variables.",
                    p,
                ));
            }
            ProxyMode::Manual => {
                body = body
                    .push(field(
                        "Proxy address",
                        text_field(
                            "http://proxy.example.com:3128",
                            &self.address_text(),
                            Some(Message::Address),
                            360,
                            p,
                        ),
                        p,
                    ))
                    .push(field(
                        "Addresses that skip the proxy",
                        text_field(
                            "intranet.example.com, 203.0.113.0/24",
                            &self.bypass_text(),
                            Some(Message::Bypass),
                            360,
                            p,
                        ),
                        p,
                    ))
                    .push(hint(
                        "Host names, domains, IP addresses or ranges, separated by commas. This \
                         computer and private network addresses are always contacted directly.",
                        p,
                    ));
            }
        }
        if self.drops_login() {
            body = body.push(error_line(LOGIN_DROPPED, p));
        }
        if mode == ProxyMode::Manual || view.username_set {
            body = body.push(self.login_block(view, mode, p));
        }
        if self.sends_login_in_clear() {
            body = body.push(error_line(CLEAR_TEXT_LOGIN, p));
        }

        let invalid = self.invalid();
        let can_save = invalid.is_none() && !self.save.is_pending() && !self.testing;
        body = body.push(action(
            if self.save.is_pending() {
                "Saving..."
            } else {
                "Save"
            },
            can_save.then_some(Message::Apply),
            ButtonKind::Primary,
            p,
        ));
        if let Some(reason) = invalid {
            body = body.push(error_line(reason, p));
        }
        body = body.push(self.save.view("Saved", p));

        body = body.push(field(
            "In use now",
            column![
                hint(in_use("http://", view.http.as_ref()), p),
                hint(in_use("https://", view.https.as_ref()), p),
            ]
            .spacing(2),
            p,
        ));

        let dirty = self.is_dirty();
        let can_test = !dirty && !self.testing && !self.save.is_pending();
        body = body.push(
            row![
                action(
                    if self.testing { "Testing..." } else { "Test" },
                    can_test.then_some(Message::Test),
                    ButtonKind::Ghost,
                    p,
                ),
                hint(
                    if dirty {
                        TEST_NEEDS_SAVE
                    } else {
                        "The service requests the update address with the saved setting."
                    },
                    p,
                ),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
        if let Some(test) = &self.tested {
            let (label, tone) = match test.problem {
                None => ("Test passed", Tone::Success),
                Some(_) => ("Test failed", Tone::Danger),
            };
            body = body
                .push(Badge::new(label).tone(tone).view(p))
                .push(hint(test_summary(test), p));
        }
        Some(panel("Proxy", body, p))
    }

    fn login_block<'a>(
        &'a self,
        view: &'a ProxyView,
        mode: ProxyMode,
        p: Palette,
    ) -> Element<'a, Message> {
        let ghost = |label, message| action(label, Some(message), ButtonKind::Ghost, p);
        let control: Element<'a, Message> = match &self.login {
            LoginEdit::Remove => row![
                hint("The user name and password are removed when you save.", p),
                ghost("Keep them", Message::KeepLogin),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into(),
            LoginEdit::Untouched if view.username_set => {
                let mut line = row![hint(
                    if view.password_set {
                        "User name and password: saved"
                    } else {
                        "User name: saved, without a password"
                    },
                    p,
                )]
                .spacing(10)
                .align_y(Alignment::Center);
                if mode == ProxyMode::Manual {
                    line = line.push(ghost("Replace", Message::ReplaceLogin));
                }
                line.push(ghost("Remove", Message::RemoveLogin)).into()
            }
            // The fields are only offered in manual mode.
            _ if mode != ProxyMode::Manual => ghost("Remove", Message::RemoveLogin),
            login => {
                let (username, password) = match login {
                    LoginEdit::Typing { username, password } => {
                        (username.as_str(), password.0.as_str())
                    }
                    _ => ("", ""),
                };
                let mut line = row![
                    text_field("User name", username, Some(Message::Username), 176, p),
                    iced::widget::text_input("Password", password)
                        .secure(true)
                        .on_input(|text| Message::Password(Secret(text)))
                        .size(13)
                        .padding([6, 10])
                        .width(176)
                        .style(p.text_input()),
                ]
                .spacing(8)
                .align_y(Alignment::Center);
                if view.username_set {
                    line = line.push(ghost("Cancel", Message::KeepLogin));
                }
                line.into()
            }
        };
        field("Sign-in (optional)", control, p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tokio::runtime::Runtime, SettingsClient, AppCtx) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = AppCtx::detached(runtime.handle().clone());
        let client = SettingsClient::new(ctx.host.clone());
        (runtime, client, ctx)
    }

    fn saved(mode: ProxyMode, login: bool) -> ProxyView {
        ProxyView {
            config: ProxyConfig {
                mode,
                address: "http://proxy.example:3128".into(),
                bypass: vec!["a.example".into(), "203.0.113.0/24".into()],
            },
            username_set: login,
            password_set: login,
            ..ProxyView::default()
        }
    }

    fn loaded(view: ProxyView) -> State {
        let mut state = State::default();
        state.adopt(view);
        state
    }

    #[test]
    fn every_mode_sends_the_stored_address_and_keeps_the_sign_in_data() {
        for mode in [ProxyMode::System, ProxyMode::Manual, ProxyMode::Off] {
            let mut state = loaded(saved(ProxyMode::Manual, true));
            state.mode = Some(mode);
            let change = state.change();
            assert_eq!(change.config.mode, mode);
            assert_eq!(change.config.address, "http://proxy.example:3128");
            assert_eq!(change.config.bypass, ["a.example", "203.0.113.0/24"]);
            assert_eq!(change.login, ProxyLoginChange::Keep);
            assert_eq!(state.is_dirty(), mode != ProxyMode::Manual);
        }
    }

    #[test]
    fn manual_edits_are_sent_and_need_an_address_and_a_user_name() {
        let (rt, client, mut ctx) = fixture();
        let _guard = rt.enter();
        let mut state = loaded(saved(ProxyMode::Manual, false));
        let mut send = |state: &mut State, message| {
            let _ = state.update(message, &client, &mut ctx);
        };
        send(&mut state, Message::Address(" ".into()));
        assert!(state.invalid().is_some());
        send(&mut state, Message::Apply);
        assert_eq!(state.save, Save::Idle);
        send(&mut state, Message::Address("https://other.example".into()));
        send(&mut state, Message::Bypass("b.example,  c.example".into()));
        send(&mut state, Message::Password(Secret("hunter2".into())));
        assert!(state.invalid().is_some());
        send(&mut state, Message::Username("me".into()));
        let change = state.change();
        assert_eq!(change.config.address, "https://other.example");
        assert_eq!(change.config.bypass, ["b.example", "c.example"]);
        assert_eq!(
            change.login,
            ProxyLoginChange::Set {
                username: Secret("me".into()),
                password: Secret("hunter2".into()),
            }
        );
        send(&mut state, Message::Apply);
        assert_eq!(state.save, Save::Pending);
    }

    #[test]
    fn a_saved_password_is_never_shown_or_kept() {
        let (rt, client, mut ctx) = fixture();
        let _guard = rt.enter();
        let mut state = loaded(saved(ProxyMode::Manual, false));
        let message = Message::Password(Secret("hunter2".into()));
        assert!(!format!("{message:?}").contains("hunter2"));
        let _ = state.update(Message::Username("me".into()), &client, &mut ctx);
        let _ = state.update(message, &client, &mut ctx);
        assert!(!format!("{state:?}").contains("hunter2"));
        let reply = Message::Applied(Ok(saved(ProxyMode::Manual, true)));
        let _ = state.update(reply, &client, &mut ctx);
        assert_eq!(state.login, LoginEdit::Untouched);
        assert!(!state.is_dirty());
        let _ = state.update(Message::ReplaceLogin, &client, &mut ctx);
        assert_eq!(
            state.typing(),
            (&mut String::new(), &mut Secret(String::new()))
        );
    }

    #[test]
    fn removing_the_sign_in_data_sends_remove_in_every_mode() {
        for mode in [ProxyMode::System, ProxyMode::Manual, ProxyMode::Off] {
            let mut state = loaded(saved(mode, true));
            state.login = LoginEdit::Remove;
            assert_eq!(state.change().login, ProxyLoginChange::Remove);
            assert!(state.blocks_restart());
        }
    }

    #[test]
    fn a_new_address_warns_that_the_saved_sign_in_data_is_dropped() {
        let mut state = loaded(saved(ProxyMode::Manual, true));
        state.address = Some("HTTP://Proxy.example:3128/".into());
        assert!(!state.drops_login());
        state.address = Some("https://proxy.example:3128".into());
        assert!(state.drops_login());
        state.mode = Some(ProxyMode::Off);
        assert!(!state.drops_login());
    }

    #[test]
    fn sign_in_data_for_an_http_proxy_is_warned_about() {
        let mut state = loaded(saved(ProxyMode::Manual, true));
        assert!(state.sends_login_in_clear());
        state.address = Some("https://proxy.example:3128".into());
        assert!(!state.sends_login_in_clear());

        let mut view = saved(ProxyMode::System, false);
        view.http = Some(EffectiveProxy {
            address: Some("http://env.example:8080".into()),
            signs_in: true,
            origin: ProxyOrigin::Variable("HTTP_PROXY".into()),
        });
        assert!(loaded(view).sends_login_in_clear());
    }

    #[test]
    fn a_test_waits_for_a_save_and_reports_the_outcome() {
        let (rt, client, mut ctx) = fixture();
        let _guard = rt.enter();
        let mut state = loaded(saved(ProxyMode::Off, false));
        let _ = state.update(Message::Mode(ProxyMode::System), &client, &mut ctx);
        let _ = state.update(Message::Test, &client, &mut ctx);
        assert!(!state.testing);
        let _ = state.update(Message::Mode(ProxyMode::Off), &client, &mut ctx);
        let _ = state.update(Message::Test, &client, &mut ctx);
        assert!(state.testing);
        let busy = Failure::rejected("ResourceExhausted", "Try again in a few seconds.");
        let _ = state.update(Message::Tested(Err(busy)), &client, &mut ctx);
        assert!(!state.testing);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts[0].title.as_deref(), Some(TEST_FAILED));
        assert_eq!(toasts[0].message, "Try again in a few seconds.");

        let test = ProxyTest {
            proxied: true,
            problem: Some("the proxy could not be reached".into()),
            unsent: false,
        };
        assert_eq!(
            test_summary(&test),
            "The test through the proxy failed. The proxy could not be reached."
        );
        let _ = state.update(Message::Tested(Ok(test)), &client, &mut ctx);
        assert!(state.tested.is_some());
    }

    #[test]
    fn a_test_that_sent_nothing_names_no_route() {
        let mut test = ProxyTest {
            proxied: true,
            problem: Some("the name of the proxy could not be resolved".into()),
            unsent: true,
        };
        let expected = "The test failed. The name of the proxy could not be resolved.";
        assert_eq!(test_summary(&test), expected);
        test.proxied = false;
        assert_eq!(test_summary(&test), expected);
    }

    #[test]
    fn a_reload_drops_the_result_only_when_the_setting_changed() {
        let (rt, client, mut ctx) = fixture();
        let _guard = rt.enter();
        let view = saved(ProxyMode::Manual, false);
        let mut state = loaded(view.clone());
        let test = ProxyTest {
            proxied: true,
            ..ProxyTest::default()
        };
        let _ = state.update(Message::Tested(Ok(test)), &client, &mut ctx);
        let _ = state.update(Message::Loaded(Ok(view)), &client, &mut ctx);
        assert!(state.tested.is_some());
        let changed = saved(ProxyMode::Off, false);
        let _ = state.update(Message::Loaded(Ok(changed)), &client, &mut ctx);
        assert!(state.tested.is_none());
    }

    #[test]
    fn the_effective_proxy_names_where_it_was_set() {
        let mut proxy = EffectiveProxy {
            address: Some("http://env.example:8080".into()),
            signs_in: true,
            origin: ProxyOrigin::Variable("all_proxy".into()),
        };
        assert_eq!(
            in_use("http://", Some(&proxy)),
            "http:// addresses: http://env.example:8080, from the all_proxy variable, with sign-in"
        );
        proxy.address = None;
        assert!(in_use("https://", Some(&proxy)).contains("cannot be used"));
        assert!(in_use("https://", None).ends_with("direct connection"));
    }

    #[test]
    fn a_service_that_is_too_old_hides_the_panel() {
        let (rt, client, mut ctx) = fixture();
        let _guard = rt.enter();
        let mut state = State::default();
        let refused = Failure::rejected("BadRequest", "unknown variant");
        let _ = state.update(Message::Loaded(Err(refused)), &client, &mut ctx);
        assert!(state.view(&ViewCtx::new(&ctx)).is_none());
        let reply = Message::Loaded(Ok(saved(ProxyMode::System, false)));
        let _ = state.update(reply, &client, &mut ctx);
        assert!(state.view(&ViewCtx::new(&ctx)).is_some());
    }
}
