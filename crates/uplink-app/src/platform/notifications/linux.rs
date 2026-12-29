//! Linux notifications over D-Bus (`org.freedesktop.Notifications`). One connection sends them
//! and listens for their signals: the desktop sends a click's activation token only to the
//! connection that sent the notification.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use iced::futures::StreamExt;
use tokio::sync::Mutex;
use uplink_core::flatpak::Flatpak;
use uplink_host::hostlog::HostLog;
use zbus::message::Type;
use zbus::{Connection, MatchRule, Message, MessageStream, Variant};

use super::bridge::{Activation, Bridge};
use super::toast::Toast;
use crate::features::Route;
use crate::platform::wayland_activation::ActivationToken;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const APP_NAME: &str = "uplink-ui";
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds what is kept for a server that never reports a notification closed.
const MAX_TRACKED: usize = 64;

static SERVER: Mutex<Server> = Mutex::const_new(Server::new());

/// Notification servers render a markup subset in the summary and body.
fn escape_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// `sandbox_id` is the Flatpak app id; its desktop file gives the notification the app's name
/// and icon.
fn hints(sandbox_id: Option<&str>) -> HashMap<&str, Variant<'_>> {
    sandbox_id
        .map(|id| ("desktop-entry", Variant::from(id)))
        .into_iter()
        .collect()
}

/// A signal about one notification, named by the id the server gave it. Every client's
/// notifications are numbered from the same sequence.
#[derive(Debug)]
enum Signal {
    Token(u32, String),
    Action(u32),
    Closed(u32),
}

impl Signal {
    fn parse(message: &Message) -> Option<Self> {
        let header = message.header();
        let body = message.body();
        match header.member()?.as_str() {
            "ActivationToken" => {
                let (id, token) = body.deserialize().ok()?;
                Some(Self::Token(id, token))
            }
            "ActionInvoked" => {
                let (id, _) = body.deserialize::<(u32, String)>().ok()?;
                Some(Self::Action(id))
            }
            "NotificationClosed" => {
                let (id, _) = body.deserialize::<(u32, u32)>().ok()?;
                Some(Self::Closed(id))
            }
            _ => None,
        }
    }
}

struct Sent {
    id: u32,
    target: Option<Route>,
    token: Option<ActivationToken>,
}

/// The notifications of this app that can still be clicked.
struct Shown(VecDeque<Sent>);

impl Shown {
    fn add(&mut self, id: u32, target: Option<Route>) {
        self.0.retain(|sent| sent.id != id);
        if self.0.len() == MAX_TRACKED {
            self.0.pop_front();
        }
        self.0.push_back(Sent {
            id,
            target,
            token: None,
        });
    }

    /// The click `signal` completes, if it is one on a notification of this app. A token
    /// arrives before its click and is kept until then.
    fn on_signal(&mut self, signal: Signal) -> Option<Activation> {
        let (Signal::Token(id, _) | Signal::Action(id) | Signal::Closed(id)) = signal;
        let index = self.0.iter().position(|sent| sent.id == id)?;
        match signal {
            Signal::Token(_, token) => {
                self.0[index].token = ActivationToken::new(token);
                None
            }
            Signal::Action(_) => self.0.remove(index).map(|sent| Activation {
                target: sent.target,
                token: sent.token,
            }),
            Signal::Closed(_) => {
                self.0.remove(index);
                None
            }
        }
    }
}

struct Server {
    connection: Option<Connection>,
    shown: Shown,
}

impl Server {
    const fn new() -> Self {
        Self {
            connection: None,
            shown: Shown(VecDeque::new()),
        }
    }

    async fn notify(&mut self, toast: &Toast, sandbox_id: Option<&str>) -> zbus::Result<()> {
        let connection = match &self.connection {
            Some(connection) => connection.clone(),
            None => self.connection.insert(Self::connect().await?).clone(),
        };
        let actions: &[&str] = &["default", "Open Arcane Uplink"];
        let reply = connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(SERVICE),
                "Notify",
                &(
                    APP_NAME,
                    0_u32,
                    "",
                    escape_markup(&toast.title),
                    escape_markup(&toast.body),
                    actions,
                    hints(sandbox_id),
                    -1_i32,
                ),
            )
            .await?;
        self.shown.add(reply.body().deserialize()?, toast.target);
        Ok(())
    }

    /// Connects and starts listening, so that no signal of a later notification is missed.
    async fn connect() -> zbus::Result<Connection> {
        let connection = Connection::session().await?;
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(SERVICE)
            .interface(SERVICE)
            .path(PATH)
            .build()?;
        // One stream for all three signals keeps a token ahead of its click.
        let signals = MessageStream::for_match_rule(rule, &connection, None).await?;
        tokio::spawn(listen(signals));
        Ok(connection)
    }
}

async fn listen(mut signals: MessageStream) {
    while let Some(message) = signals.next().await {
        let Some(signal) = message.ok().and_then(|message| Signal::parse(&message)) else {
            continue;
        };
        // Held by `show` until the id of a new notification is known.
        let click = SERVER.lock().await.shown.on_signal(signal);
        if let Some(activation) = click {
            if activation.token.is_some() {
                HostLog::record(format_args!(
                    "notifications: click came with an activation token"
                ));
            }
            Bridge::send(activation);
        }
    }
    // The connection is gone, and with it every signal still expected.
    *SERVER.lock().await = Server::new();
}

/// Must be called from a blocking worker of the app's Tokio runtime, which drives the
/// connection and its listener.
pub fn show(toast: &Toast) -> Result<(), String> {
    let runtime = tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?;
    let sandbox_id = Flatpak::current().and_then(Flatpak::app_id);
    runtime.block_on(async {
        let mut server = SERVER.lock().await;
        tokio::time::timeout(CALL_TIMEOUT, server.notify(toast, sandbox_id))
            .await
            .map_err(|_| "the notification server did not answer".to_owned())?
            .map_err(|e| e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(text: &str) -> Option<ActivationToken> {
        ActivationToken::new(text.to_owned())
    }

    #[test]
    fn a_click_carries_the_token_sent_for_its_notification() {
        let mut shown = Shown(VecDeque::new());
        shown.add(7, Some(Route::Alerts));
        shown.add(8, None);
        assert_eq!(shown.on_signal(Signal::Token(8, "eight".into())), None);
        assert_eq!(shown.on_signal(Signal::Token(7, "seven".into())), None);
        assert_eq!(shown.on_signal(Signal::Token(9, "other app".into())), None);
        assert_eq!(shown.on_signal(Signal::Action(9)), None);
        assert_eq!(
            shown.on_signal(Signal::Action(7)),
            Some(Activation {
                target: Some(Route::Alerts),
                token: token("seven"),
            })
        );
        assert_eq!(
            shown.on_signal(Signal::Action(8)),
            Some(Activation {
                target: None,
                token: token("eight"),
            })
        );
    }

    #[test]
    fn a_click_without_a_token_still_counts() {
        let mut shown = Shown(VecDeque::new());
        shown.add(1, None);
        assert_eq!(
            shown.on_signal(Signal::Action(1)),
            Some(Activation {
                target: None,
                token: None,
            })
        );
    }

    #[test]
    fn nothing_is_kept_for_a_finished_notification() {
        let mut shown = Shown(VecDeque::new());
        shown.add(1, None);
        shown.add(2, None);
        assert_eq!(shown.on_signal(Signal::Closed(1)), None);
        assert_eq!(shown.on_signal(Signal::Action(1)), None);
        assert!(shown.on_signal(Signal::Action(2)).is_some());
        assert!(shown.0.is_empty());
    }

    #[test]
    fn unclosed_notifications_do_not_pile_up() {
        let mut shown = Shown(VecDeque::new());
        let last = u32::try_from(MAX_TRACKED).unwrap() + 1;
        for id in 1..=last {
            shown.add(id, None);
        }
        assert_eq!(shown.0.len(), MAX_TRACKED);
        assert_eq!(shown.on_signal(Signal::Action(1)), None);
        assert!(shown.on_signal(Signal::Action(last)).is_some());
    }

    #[test]
    fn only_a_sandbox_names_its_desktop_file() {
        assert!(hints(None).is_empty());
        assert_eq!(
            hints(Some("dev.arcaneuplink.app")).get("desktop-entry"),
            Some(&Variant::from("dev.arcaneuplink.app"))
        );
    }

    #[test]
    fn markup_characters_are_escaped() {
        assert_eq!(
            escape_markup("<b>a & b</b>"),
            "&lt;b&gt;a &amp; b&lt;/b&gt;"
        );
    }
}
