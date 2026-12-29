//! Settings that the app saving a page did not send because it does not know
//! them.
//!
//! A settings command replaces the stored value as a whole, so decoding it
//! would reset every field an older app has never heard of. The service
//! therefore completes the command from its stored value first
//! ([`PeerCompat::missing_settings`]). Only fields are added:
//!
//! - A field the app left out because it is at its default stays at its
//!   default. [`Request::defaulted`] names those fields.
//! - A list item or map entry the app did not send was removed and stays
//!   removed. An item that is still there gets its unknown fields back when
//!   everything the app sent of it is unchanged.
//! - An enum value is completed only from the same variant.
//!
//! Covered are the types of the commands that have a [`SettingsCommand`]
//! mapping here. A new command that replaces stored settings needs one.

use super::tree::Node;
use super::PeerCompat;
use crate::codec::FrameCodec;
use crate::envelope::Request;
use crate::events::{EventKind, WatchGuard};
use crate::handshake::PREVIOUS_PROTOCOL_VERSION;
use crate::pillar::PillarCommand;
use crate::{agent, alerts, events, installs, network, reachability, resources, updates};
use uplink_core::tier::PermissionTier;

/// Fields that the releases without [`Request::defaulted`] leave out at their
/// default. Closed: a field added later is not in it, because those releases
/// do not know that field.
const RELEASED_DEFAULTED: [(&str, u16); 4] = [
    ("exclusions", 2),
    ("exe_path", 2),
    ("excluded_mode", 3),
    ("pattern", 3),
];

/// Absence says that the settings use the scale from before the field, so a
/// stored value must not be put in its place.
const SCHEMA_VERSION: &str = "schema_version";

/// The fields `command` leaves out because they are at their default, for
/// [`Request::defaulted`].
pub(crate) fn defaulted_fields<C: PillarCommand>(command: &C) -> Option<Vec<String>> {
    if command.tier() != PermissionTier::Configure {
        return None;
    }
    let mut names = Vec::new();
    Node::of(command)
        .ok()?
        .for_each_left_out(&mut |name| names.push(name.to_string()));
    names.sort_unstable();
    names.dedup();
    (!names.is_empty()).then_some(names)
}

/// A command that replaces stored settings.
trait SettingsCommand: PillarCommand {
    /// The command that reads what this one replaces.
    fn stored_query(&self) -> Option<Self>;

    /// This command with the stored value from the reply to
    /// [`Self::stored_query`]; `None` when nothing is stored yet.
    fn with_stored(&self, reply: Self::Response) -> Option<Self>;
}

impl SettingsCommand for agent::Command {
    fn stored_query(&self) -> Option<Self> {
        use agent::{ConfigureCommand as Set, ReadCommand as Read};
        match self {
            Self::Configure(Set::SetLocalApi(_)) => Some(Self::Read(Read::LocalApi)),
            Self::Configure(Set::SetStorage(_)) => Some(Self::Read(Read::Storage)),
            Self::Configure(Set::SetProxy(_)) => Some(Self::Read(Read::Proxy)),
            _ => None,
        }
    }

    fn with_stored(&self, reply: agent::Response) -> Option<Self> {
        use agent::{ConfigureCommand as Set, Response};
        match reply {
            Response::LocalApi(view) => Some(Self::Configure(Set::SetLocalApi(view.config))),
            Response::Storage(stored) => Some(Self::Configure(Set::SetStorage(stored))),
            Response::Proxy(view) => Some(Self::Configure(Set::SetProxy(agent::ProxyChange {
                config: view.config,
                login: agent::ProxyLoginChange::Keep,
            }))),
            _ => None,
        }
    }
}

impl SettingsCommand for alerts::Command {
    fn stored_query(&self) -> Option<Self> {
        use alerts::{ConfigureCommand as Set, ReadCommand as Read};
        match self {
            Self::Configure(Set::UpsertRule(_)) => Some(Self::Read(Read::Rules)),
            Self::Configure(Set::UpsertChannel(_)) => Some(Self::Read(Read::Channels)),
            Self::Configure(Set::SetQuietHours(_)) => Some(Self::Read(Read::QuietHours)),
            _ => None,
        }
    }

    fn with_stored(&self, reply: alerts::Response) -> Option<Self> {
        use alerts::{ConfigureCommand as Set, Response};
        match (self, reply) {
            (Self::Configure(Set::UpsertRule(sent)), Response::Rules(stored)) => stored
                .into_iter()
                .find(|rule| rule.id == sent.id)
                .map(|rule| Self::Configure(Set::UpsertRule(rule))),
            // Secrets are redacted in the reply, with a flag beside each that
            // says one is stored. The flag is what a save needs to keep it.
            (Self::Configure(Set::UpsertChannel(sent)), Response::Channels(stored)) => stored
                .into_iter()
                .map(|view| view.config)
                .find(|channel| channel.id == sent.id)
                .map(|channel| Self::Configure(Set::UpsertChannel(channel))),
            (_, Response::QuietHours(stored)) => Some(Self::Configure(Set::SetQuietHours(stored))),
            _ => None,
        }
    }
}

impl SettingsCommand for events::Command {
    fn stored_query(&self) -> Option<Self> {
        use events::{ConfigureCommand as Set, ReadCommand as Read};
        match self {
            Self::Configure(Set::SetSettings(_) | Set::SetWatchPaths(_)) => {
                Some(Self::Read(Read::Settings))
            }
            _ => None,
        }
    }

    fn with_stored(&self, reply: events::Response) -> Option<Self> {
        use events::{ConfigureCommand as Set, Response};
        let Response::Settings(stored) = reply else {
            return None;
        };
        let command = match self {
            Self::Configure(Set::SetWatchPaths(sent)) => {
                // An absent part already keeps the stored one.
                let kind = EventKind::SystemFileChanged;
                Set::SetWatchPaths(WatchGuard {
                    system_files: sent
                        .system_files
                        .as_ref()
                        .map(|_| stored.system_files.clone()),
                    system_file_changed: sent.system_file_changed.map(|_| stored.effective(&kind)),
                    excluded_mode: None,
                    system_file_exclusions: sent
                        .system_file_exclusions
                        .as_ref()
                        .map(|_| stored.exclusions_for(&kind).clone()),
                })
            }
            _ => Set::SetSettings(stored),
        };
        Some(Self::Configure(command))
    }
}

impl SettingsCommand for reachability::Command {
    fn stored_query(&self) -> Option<Self> {
        use reachability::{ConfigureCommand as Set, ReadCommand as Read};
        match self {
            Self::Configure(Set::UpsertTarget(_)) => Some(Self::Read(Read::Targets)),
            _ => None,
        }
    }

    fn with_stored(&self, reply: reachability::Response) -> Option<Self> {
        use reachability::{ConfigureCommand as Set, Response};
        match (self, reply) {
            (Self::Configure(Set::UpsertTarget(sent)), Response::Targets(stored)) => stored
                .into_iter()
                .map(|status| status.target)
                .find(|target| target.id == sent.id)
                .map(|target| Self::Configure(Set::UpsertTarget(target))),
            _ => None,
        }
    }
}

/// Pillars with one settings value, read with `Settings` and replaced with
/// `SetSettings`.
macro_rules! single_settings {
    ($($pillar:ident),+) => {$(
        impl SettingsCommand for $pillar::Command {
            fn stored_query(&self) -> Option<Self> {
                match self {
                    Self::Configure($pillar::ConfigureCommand::SetSettings(_)) => {
                        Some(Self::Read($pillar::ReadCommand::Settings))
                    }
                    #[allow(unreachable_patterns)]
                    _ => None,
                }
            }

            fn with_stored(&self, reply: $pillar::Response) -> Option<Self> {
                match reply {
                    $pillar::Response::Settings(stored) => Some(Self::Configure(
                        $pillar::ConfigureCommand::SetSettings(stored),
                    )),
                    _ => None,
                }
            }
        }
    )+};
}

single_settings!(installs, network, resources, updates);

/// Decodes `body` and the reply to its query into the stored counterpart.
type StoredNode = fn(&[u8], &[u8]) -> Option<Node>;

struct Replaced {
    command: Node,
    query: Vec<u8>,
    stored: StoredNode,
}

fn replaced<C: SettingsCommand>(body: &[u8]) -> Option<Replaced> {
    let command: C = FrameCodec::decode(body).ok()?;
    Some(Replaced {
        query: FrameCodec::encode(&command.stored_query()?).ok()?,
        command: Node::of(&command).ok()?,
        stored: |body, reply| {
            let command: C = FrameCodec::decode(body).ok()?;
            let stored = command.with_stored(FrameCodec::decode(reply).ok()?)?;
            Node::of(&stored).ok()
        },
    })
}

/// A settings command with fields missing that its sender may not know.
pub struct MissingSettings<'a> {
    request: &'a Request,
    sent: Node,
    query: Vec<u8>,
    stored: StoredNode,
    version: u16,
}

impl PeerCompat {
    /// `None` when `request` replaces no settings or says everything about
    /// them, which is what an app of the same release does.
    pub fn missing_settings(self, request: &Request) -> Option<MissingSettings<'_>> {
        if request.tier != PermissionTier::Configure {
            return None;
        }
        let replaced = match request.pillar.as_str() {
            agent::PILLAR => replaced::<agent::Command>(&request.body),
            alerts::PILLAR => replaced::<alerts::Command>(&request.body),
            events::PILLAR => replaced::<events::Command>(&request.body),
            installs::PILLAR => replaced::<installs::Command>(&request.body),
            network::PILLAR => replaced::<network::Command>(&request.body),
            reachability::PILLAR => replaced::<reachability::Command>(&request.body),
            resources::PILLAR => replaced::<resources::Command>(&request.body),
            updates::PILLAR => replaced::<updates::Command>(&request.body),
            _ => None,
        }?;
        let missing = MissingSettings {
            request,
            sent: FrameCodec::decode(&request.body).ok()?,
            query: replaced.query,
            stored: replaced.stored,
            version: self.version(),
        };
        missing
            .is_incomplete(&missing.sent, &replaced.command)
            .then_some(missing)
    }
}

impl MissingSettings<'_> {
    /// The encoded command that reads the stored settings.
    pub fn query(&self) -> &[u8] {
        &self.query
    }

    /// The encoded command completed from `reply`, the encoded answer to
    /// [`Self::query`]. `None` when there is nothing to add.
    pub fn completed(mut self, reply: &[u8]) -> Option<Vec<u8>> {
        let stored = (self.stored)(&self.request.body, reply)?;
        let mut sent = std::mem::replace(&mut self.sent, Node::Nil);
        if !self.fill(&mut sent, &stored) {
            return None;
        }
        FrameCodec::encode(&sent).ok()
    }

    /// Whether the sender knows the absent field `name`, so that its absence
    /// has a meaning.
    fn is_known(&self, name: &str) -> bool {
        name == SCHEMA_VERSION
            || match &self.request.defaulted {
                Some(names) => names.iter().any(|known| known == name),
                None => RELEASED_DEFAULTED.iter().any(|(known, since)| {
                    *known == name && self.version.max(PREVIOUS_PROTOCOL_VERSION) >= *since
                }),
            }
    }

    /// Whether `sent` lacks a field that its type `typed` has.
    fn is_incomplete(&self, sent: &Node, typed: &Node) -> bool {
        match (sent, typed) {
            (Node::Map(entries), Node::Struct { fields, left_out }) => {
                fields.iter().any(|(name, value)| match get(entries, name) {
                    Some(sent) => self.is_incomplete(sent, value),
                    None => !self.is_known(name),
                }) || left_out
                    .iter()
                    .any(|name| get(entries, name).is_none() && !self.is_known(name))
            }
            (Node::Map(entries), Node::Variant(name, content)) => {
                get(entries, name).is_some_and(|sent| self.is_incomplete(sent, content))
            }
            (Node::Map(entries), Node::Map(typed)) => entries.iter().any(|(key, value)| {
                typed
                    .iter()
                    .any(|(typed_key, typed)| key == typed_key && self.is_incomplete(value, typed))
            }),
            (Node::Seq(items), Node::Seq(typed) | Node::Tuple(typed)) => items
                .iter()
                .zip(typed)
                .any(|(item, typed)| self.is_incomplete(item, typed)),
            _ => false,
        }
    }

    /// Adds the fields of `stored` that the sender of `sent` does not know.
    fn fill(&self, sent: &mut Node, stored: &Node) -> bool {
        let mut added = false;
        match (sent, stored) {
            (Node::Map(entries), Node::Struct { fields, .. }) => {
                for (name, value) in fields {
                    match get_mut(entries, name) {
                        Some(sent) => added |= self.fill(sent, value),
                        None if self.is_known(name) => {}
                        None => {
                            entries.push((Node::Str((*name).to_string()), value.clone()));
                            added = true;
                        }
                    }
                }
            }
            (Node::Map(entries), Node::Variant(name, content)) => {
                if let Some(sent) = get_mut(entries, name) {
                    added = self.fill(sent, content);
                }
            }
            (Node::Map(entries), Node::Map(stored)) => {
                for (key, value) in entries {
                    if let Some((_, stored)) = stored.iter().find(|(stored, _)| stored == key) {
                        added |= self.fill(value, stored);
                    }
                }
            }
            (Node::Seq(items), Node::Tuple(stored)) if items.len() == stored.len() => {
                for (item, stored) in items.iter_mut().zip(stored) {
                    added |= self.fill(item, stored);
                }
            }
            (Node::Seq(items), Node::Seq(stored)) => {
                let mut left: Vec<&Node> = stored.iter().collect();
                for item in items {
                    if let Some(at) = left.iter().position(|stored| self.agrees(item, stored)) {
                        added |= self.fill(item, left.remove(at));
                    }
                }
            }
            _ => {}
        }
        added
    }

    /// Whether `stored` is what the sender of `sent` would send for it.
    fn agrees(&self, sent: &Node, stored: &Node) -> bool {
        match (sent, stored) {
            (Node::Map(entries), Node::Struct { fields, left_out }) => {
                fields.iter().all(|(name, value)| match get(entries, name) {
                    Some(sent) => self.agrees(sent, value),
                    None => !self.is_known(name),
                }) && left_out.iter().all(|name| get(entries, name).is_none())
            }
            (Node::Map(entries), Node::Variant(name, content)) => {
                get(entries, name).is_some_and(|sent| self.agrees(sent, content))
            }
            (Node::Map(entries), Node::Map(stored)) => {
                entries.len() == stored.len()
                    && entries.iter().all(|(key, value)| {
                        stored.iter().any(|(stored_key, stored)| {
                            key == stored_key && self.agrees(value, stored)
                        })
                    })
            }
            (Node::Seq(items), Node::Seq(stored) | Node::Tuple(stored)) => {
                items.len() == stored.len()
                    && items
                        .iter()
                        .zip(stored)
                        .all(|(item, stored)| self.agrees(item, stored))
            }
            (sent, stored) => sent == stored,
        }
    }
}

fn is_named(key: &Node, name: &str) -> bool {
    matches!(key, Node::Str(key) if key == name)
}

fn get<'n>(entries: &'n [(Node, Node)], name: &str) -> Option<&'n Node> {
    entries
        .iter()
        .find(|(key, _)| is_named(key, name))
        .map(|(_, value)| value)
}

fn get_mut<'n>(entries: &'n mut [(Node, Node)], name: &str) -> Option<&'n mut Node> {
    entries
        .iter_mut()
        .find(|(key, _)| is_named(key, name))
        .map(|(_, value)| value)
}

#[cfg(test)]
mod tests;
