//! `actions` pillar: privileged entity actions, the only `Act`-tier surface.
//!
//! - [`service`] - [`ActionsService`], the pillar over IPC: validation,
//!   policy, job admission, audit and events.
//! - [`jobs`] - [`jobs::JobRegistry`]: caller-owned jobs, limits and
//!   watch-token bindings.
//! - [`policy`] - [`ActionPolicy`] and [`TargetGuard`]: the entity safety
//!   policy applied to requests (here and in the Windows UAC helper) and to
//!   what an executor resolves.
//! - [`executor`] - the [`EntityExecutor`] seam each OS implements, and
//!   [`NullExecutor`] for builds that cannot act.
//! - [`audit`] - `actions_log` rows and the caller facts they record.
//! - [`linux`] - the Linux executor, which forwards every action to the
//!   root action helper (`crate::act_helper`).
//!
//! Entity actions are not [`uplink_core::action::Action`] variants: they are
//! started by a caller, owned by that caller and long-running, and must never
//! be reachable from an alert rule.

pub mod audit;
pub mod executor;
pub mod jobs;
pub mod linux;
pub mod osops_errors;
pub mod policy;
mod profile;
pub mod service;
#[cfg(test)]
mod tests;
#[cfg(windows)]
pub mod windows;

pub use executor::{
    Account, CallerIdentity, CancelToken, EntityExecutor, ExecRequest, NullExecutor, ProgressSink,
};
pub use policy::{ActionPolicy, TargetGuard};
pub use service::{ActionsHandle, ActionsService};
