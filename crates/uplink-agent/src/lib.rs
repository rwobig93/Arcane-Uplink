//! Privileged agent: hosts collectors and serves the IPC protocol
//! (`uplink-proto`) to the unprivileged UI.
//!
//! - [`host::AgentHost`] - builder wiring collectors (`uplink_core`
//!   `Collector`/`CollectorRegistry`), pillar services and authorisation.
//! - [`dispatch`] - [`dispatch::PillarService`] trait and the per-command
//!   authorisation middleware.
//! - [`authz`] - peer identity -> permission tier (Windows token groups,
//!   Linux socket group + polkit).
//! - [`session`] / [`server`] - handshake and envelope loop per connection.
//! - [`runtime::Runtime`] - store, settings, enrichment, alerts and every
//!   pillar, shared by all hosts.
//! - [`local_api`] - optional loopback-only, token-authenticated, read-only
//!   REST API, off by default (item 5-2; see
//!   `docs/security/local-api-threat-model.md`).
//! - [`updates`] - release checks, update settings and verified install
//!   (items 12-1/12-2).
//! - [`consent`] - Windows in-the-moment elevation consent (item 19-8): the
//!   short-lived elevated helper behind `uplink-agent elevated-consent` and
//!   the allow-list that is its entire security surface.
//! - Hosts: console mode ([`run::console`]), Windows service
//!   (`service_windows`), systemd daemon (`systemd`).

pub mod agent_pillar;
pub mod alerts;
pub mod authz;
pub mod cli;
pub mod consent;
pub mod dispatch;
pub mod elevation;
pub mod events;
pub mod host;
pub mod http_clients;
pub mod local_api;
pub mod local_clock;
pub mod logging;
#[cfg(target_os = "linux")]
pub mod polkit;
pub mod run;
pub mod runtime;
#[cfg(windows)]
pub mod secure_dir;
pub mod server;
#[cfg(windows)]
pub mod service_windows;
pub mod session;
#[cfg(target_os = "linux")]
mod systemd;
pub mod updates;
