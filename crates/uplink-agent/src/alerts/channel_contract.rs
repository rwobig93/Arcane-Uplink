//! [`WriteOnlyChannelFields`]: the configuration fields that grant access to
//! a notification channel are write-only over IPC, the same
//! contract [`ChannelView::secret_set`](uplink_proto::alerts::ChannelView)
//! gives the keyring secret and `reachability::ServiceCheck::url_set` gives a
//! check URL.
//!
//! `ReadCommand::Channels` is `Read` tier, so every admitted client sees it.
//! Classification of each `ChannelKind` field:
//!
//! | Kind | Field | Read tier | Why |
//! | --- | --- | --- | --- |
//! | Webhook/Discord/Slack | URL | `secret_set` only | the URL is the credential; already the keyring secret |
//! | ntfy | `topic` | withheld | on a public server the topic name is the only access control |
//! | ntfy, Gotify | `server_url` | origin only | a path can be a reverse-proxy capability, userinfo a credential |
//! | ntfy, Gotify | access/application token | `secret_set` only | already the keyring secret |
//! | SMTP | `username` | withheld | half of the credential pair; an API key id on several providers |
//! | SMTP | password | `secret_set` only | already the keyring secret |
//! | SMTP | `host`, `port`, `tls`, `from`, `to`, `allow_private_networks` | shown | locate the relay and recipients, grant no access |
//!
//! Notifiers are built from the stored configuration, never from a `Read`
//! form, so they always send with the real values.

use thiserror::Error;
use uplink_core::net_guard::NetGuard;
use uplink_proto::alerts::ChannelKind;

/// An `UpsertChannel` asked to keep a value the channel does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the channel has no stored {0} to keep")]
pub struct NothingStored(pub &'static str);

/// Both directions of the write-only contract on a [`ChannelKind`].
pub trait WriteOnlyChannelFields {
    /// Rewrites the kind into its `Read`-tier form and sets each `*_set` flag
    /// to whether a value is stored.
    ///
    /// A server URL is rendered through `guard`, because only the guard can
    /// mint a [`SafeUrl`](uplink_core::net_guard::SafeUrl). A stored URL the
    /// guard refuses - embedded credentials written by an older build, say -
    /// fails closed to an empty string.
    fn redact_for_read(&mut self, guard: &NetGuard);

    /// Applies the `*_set` flags on `UpsertChannel`: each one set restores the
    /// value stored for this channel, which must be the same kind. The flags
    /// never persist.
    fn keep_stored_fields(&mut self, stored: Option<&ChannelKind>) -> Result<(), NothingStored>;
}

impl WriteOnlyChannelFields for ChannelKind {
    fn redact_for_read(&mut self, guard: &NetGuard) {
        match self {
            ChannelKind::Ntfy {
                server_url,
                server_url_set,
                topic,
                topic_set,
            } => {
                *server_url_set = Withheld::origin_only(server_url, guard);
                *topic_set = Withheld::withhold(topic);
            }
            ChannelKind::Gotify {
                server_url,
                server_url_set,
            } => *server_url_set = Withheld::origin_only(server_url, guard),
            ChannelKind::Smtp {
                username,
                username_set,
                ..
            } => *username_set = username.take().is_some_and(|name| !name.is_empty()),
            ChannelKind::DesktopToast
            | ChannelKind::Webhook
            | ChannelKind::Discord
            | ChannelKind::Slack => {}
        }
    }

    fn keep_stored_fields(&mut self, stored: Option<&ChannelKind>) -> Result<(), NothingStored> {
        match self {
            ChannelKind::Ntfy {
                server_url,
                server_url_set,
                topic,
                topic_set,
            } => {
                let (stored_url, stored_topic) = match stored {
                    Some(ChannelKind::Ntfy {
                        server_url, topic, ..
                    }) => (Some(server_url), Some(topic)),
                    _ => (None, None),
                };
                if let Some(kept) = Withheld::keep(server_url_set, stored_url, "server URL")? {
                    *server_url = kept;
                }
                if let Some(kept) = Withheld::keep(topic_set, stored_topic, "topic")? {
                    *topic = kept;
                }
            }
            ChannelKind::Gotify {
                server_url,
                server_url_set,
            } => {
                let stored_url = match stored {
                    Some(ChannelKind::Gotify { server_url, .. }) => Some(server_url),
                    _ => None,
                };
                if let Some(kept) = Withheld::keep(server_url_set, stored_url, "server URL")? {
                    *server_url = kept;
                }
            }
            ChannelKind::Smtp {
                username,
                username_set,
                ..
            } => {
                let stored_username = match stored {
                    Some(ChannelKind::Smtp { username, .. }) => username.as_ref(),
                    _ => None,
                };
                if let Some(kept) = Withheld::keep(username_set, stored_username, "username")? {
                    *username = Some(kept);
                }
            }
            ChannelKind::DesktopToast
            | ChannelKind::Webhook
            | ChannelKind::Discord
            | ChannelKind::Slack => {}
        }
        Ok(())
    }
}

/// A value withheld at `Read` tier.
struct Withheld;

impl Withheld {
    /// Clears `value`, reporting whether one was stored.
    fn withhold(value: &mut String) -> bool {
        !std::mem::take(value).is_empty()
    }

    /// Replaces a server URL with its origin (scheme, host, port), reporting
    /// whether one was stored.
    fn origin_only(value: &mut String, guard: &NetGuard) -> bool {
        let stored = std::mem::take(value);
        *value = guard
            .validate_url(&stored)
            .map(|safe| safe.origin())
            .unwrap_or_default();
        !stored.is_empty()
    }

    /// Clears `flag`; when it was set, the non-empty stored value to restore.
    fn keep(
        flag: &mut bool,
        stored: Option<&String>,
        field: &'static str,
    ) -> Result<Option<String>, NothingStored> {
        if !std::mem::take(flag) {
            return Ok(None);
        }
        stored
            .filter(|stored| !stored.is_empty())
            .cloned()
            .map(Some)
            .ok_or(NothingStored(field))
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::alerts::SmtpTls;

    use super::*;

    const SERVER_URL: &str = "https://ntfy.example.com:8443/relay/pr0xy-capability?auth=q-token";
    const TOPIC: &str = "private-t0pic";
    const USERNAME: &str = "AKIAEXAMPLEUSER";

    fn ntfy(server_url: &str, topic: &str) -> ChannelKind {
        ChannelKind::Ntfy {
            server_url: server_url.into(),
            server_url_set: false,
            topic: topic.into(),
            topic_set: false,
        }
    }

    fn smtp(username: Option<&str>) -> ChannelKind {
        ChannelKind::Smtp {
            host: "smtp.example.com".into(),
            port: 587,
            tls: SmtpTls::StartTls,
            username: username.map(Into::into),
            username_set: false,
            from: "uplink@example.com".into(),
            to: vec!["me@example.com".into()],
            allow_private_networks: false,
        }
    }

    fn read_form(kind: &ChannelKind) -> ChannelKind {
        let mut read = kind.clone();
        read.redact_for_read(&NetGuard::strict());
        read
    }

    #[test]
    fn the_read_form_keeps_the_server_origin_and_withholds_topic_and_username() {
        assert_eq!(
            read_form(&ntfy(SERVER_URL, TOPIC)),
            ChannelKind::Ntfy {
                server_url: "https://ntfy.example.com:8443".into(),
                server_url_set: true,
                topic: String::new(),
                topic_set: true,
            }
        );
        assert_eq!(
            read_form(&ChannelKind::Gotify {
                server_url: "https://gotify.example.com/pr0xy-capability".into(),
                server_url_set: false,
            }),
            ChannelKind::Gotify {
                server_url: "https://gotify.example.com".into(),
                server_url_set: true,
            }
        );
        let mut expected = smtp(None);
        if let ChannelKind::Smtp { username_set, .. } = &mut expected {
            *username_set = true;
        }
        assert_eq!(read_form(&smtp(Some(USERNAME))), expected);
    }

    /// The guard refuses userinfo, so such a URL can only come from storage
    /// written another way - and then nothing of it is rendered at all.
    #[test]
    fn a_stored_server_url_with_credentials_fails_closed_to_empty() {
        let read = read_form(&ntfy("https://user:hunter2@ntfy.example.com/relay", TOPIC));
        let ChannelKind::Ntfy {
            server_url,
            server_url_set,
            ..
        } = &read
        else {
            panic!("not ntfy: {read:?}");
        };
        assert_eq!(server_url, "");
        assert!(server_url_set, "the UI still learns a server URL is stored");
    }

    #[test]
    fn empty_fields_never_claim_a_stored_value() {
        assert_eq!(read_form(&ntfy("", "")), ntfy("", ""));
        assert_eq!(read_form(&smtp(None)), smtp(None));
        for kind in [ChannelKind::DesktopToast, ChannelKind::Webhook] {
            assert_eq!(read_form(&kind), kind);
        }
    }

    #[test]
    fn set_flags_keep_the_stored_values_exactly_and_never_persist() {
        for stored in [ntfy(SERVER_URL, TOPIC), smtp(Some(USERNAME))] {
            let mut incoming = read_form(&stored);
            incoming.keep_stored_fields(Some(&stored)).expect("kept");
            assert_eq!(incoming, stored);
        }
    }

    #[test]
    fn a_cleared_flag_replaces_the_stored_value() {
        let stored = ntfy(SERVER_URL, TOPIC);
        let mut incoming = read_form(&stored);
        if let ChannelKind::Ntfy {
            topic, topic_set, ..
        } = &mut incoming
        {
            *topic = "rotated-topic".into();
            *topic_set = false;
        }
        incoming
            .keep_stored_fields(Some(&stored))
            .expect("replaced");
        assert_eq!(incoming, ntfy(SERVER_URL, "rotated-topic"));

        let stored = smtp(Some(USERNAME));
        let mut cleared = read_form(&stored);
        if let ChannelKind::Smtp { username_set, .. } = &mut cleared {
            *username_set = false;
        }
        cleared.keep_stored_fields(Some(&stored)).expect("cleared");
        assert_eq!(cleared, smtp(None));
    }

    #[test]
    fn keeping_a_value_that_is_not_stored_is_refused() {
        let gotify = ChannelKind::Gotify {
            server_url: "https://gotify.example.com".into(),
            server_url_set: false,
        };
        for stored in [None, Some(&gotify), Some(&ntfy("", ""))] {
            let mut incoming = read_form(&ntfy(SERVER_URL, TOPIC));
            assert_eq!(
                incoming.keep_stored_fields(stored),
                Err(NothingStored("server URL"))
            );
        }
        let mut incoming = read_form(&smtp(Some(USERNAME)));
        assert_eq!(
            incoming.keep_stored_fields(Some(&smtp(None))),
            Err(NothingStored("username"))
        );
    }
}
