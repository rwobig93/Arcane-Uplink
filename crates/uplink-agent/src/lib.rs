//! Privileged agent: hosts collectors and serves the IPC protocol
//! (`uplink-proto`) to the unprivileged UI.
//!
//! - [`host::AgentHost`] - builder wiring collectors (`uplink_core`
//!   `Collector`/`CollectorRegistry`), pillar services and authorisation.
//! - [`dispatch`] - [`dispatch::PillarService`] trait and the per-command
//!   authorisation middleware.
//! - [`actions`] - the `actions` pillar: privileged entity actions (the
//!   only `Act`-tier surface), their jobs, policy and audit.
//! - [`act_helper`] - `act-helper`, the Linux root helper the agent reaches
//!   through `arcane-uplink-act.socket` to perform those actions.
//! - [`smart_helper`] - `smart-helper`, the Linux root helper that reads
//!   disk health for the agent through `arcane-uplink-smart.socket`.
//! - [`disk_setup`] - installs and repairs what disk health needs through
//!   `arcane-uplink-disk-setup.service`, the Linux root helper
//!   `disk-setup-helper`.
//! - [`authz`] - peer identity -> permission tier (Windows token groups,
//!   Linux socket group + polkit).
//! - [`session`] / [`server`] - handshake and envelope loop per connection.
//! - [`runtime::Runtime`] - store, settings, enrichment, alerts and every
//!   pillar, shared by all hosts.
//! - [`local_api`] - optional loopback-only, token-authenticated, read-only
//!   REST API, off by default (see
//!   `docs/security/local-api-threat-model.md`).
//! - [`updates`] - release checks, update settings and verified install.
//! - [`elevated`] - `elevated-action`, the short-lived helper the Windows app
//!   starts through a UAC prompt to submit one approved action.
//! - Hosts: console mode ([`run::console`]), Windows service
//!   (`service_windows`), systemd daemon (`systemd`). Each also stops when
//!   the agent requests it through [`shutdown::ShutdownSignal`].

pub mod act_helper;
pub mod actions;
pub mod agent_pillar;
pub mod alerts;
pub mod authz;
pub mod cli;
pub mod connection_loss;
pub mod disk_setup;
pub mod dispatch;
pub mod elevated;
pub mod elevation;
pub mod events;
pub mod fatal_log;
pub mod host;
pub mod http_clients;
mod instance_lock;
pub mod local_api;
pub mod local_clock;
pub mod logging;
pub mod panic_hook;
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
pub mod shutdown;
pub mod smart_helper;
#[cfg(target_os = "linux")]
mod systemd;
#[cfg(test)]
mod test_proxy;
pub mod updates;
