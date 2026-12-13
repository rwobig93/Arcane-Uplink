//! IPC protocol exchanged between `uplink-agent` and the `uplink-ui` app over the
//! local named pipe (Windows) / Unix socket (Linux) transport.
//!
//! Protocol machinery:
//! - [`codec`] - `u32` LE length-prefixed MessagePack frames ([`codec::FrameCodec`]).
//! - [`handshake`] - magic + protocol version negotiation before any envelope.
//! - [`envelope`] - versioned [`envelope::Envelope`] with request / response /
//!   subscribe / unsubscribe / event kinds, permission-tier field and
//!   pillar-tagged bodies.
//! - [`pillar`] - [`pillar::PillarCommand`] / [`pillar::PillarTopic`] traits
//!   every pillar module implements.
//! - [`transport`] - [`transport::Transport`] abstraction, named pipe and Unix
//!   socket backends with their OS access controls.
//! - [`client`] - typed [`client::Connection`] and
//!   [`client::ReconnectingClient`] used by the UI.
//!
//! Each pillar owns one module file (e.g. `resources.rs`, `installs.rs`,
//! `network.rs`, `reachability.rs`, `alerts.rs`) shaped like [`agent`]. To
//! avoid merge conflicts between parallel work items, only ever APPEND one
//! `pub mod <pillar>;` line at the end of this file - never edit another
//! pillar's line or module file.

pub mod client;
pub mod codec;
pub mod compat;
pub mod envelope;
pub mod error;
pub mod handshake;
pub mod pillar;
pub mod transport;

// Pillar modules (append-only, one line per pillar).
pub mod actions;
pub mod agent;
pub mod alerts;
pub mod elevated;
pub mod events;
pub mod host_changes;
pub mod installs;
pub mod network;
pub mod query;
pub mod reachability;
pub mod resources;
pub mod schedule;
pub mod updates;
