//! Automatic source selection and health reporting.
//!
//! - `PrivilegeMode::Degraded` (UI without agent) always uses the connection
//!   tables. It never starts ETW: ferrisetw stops any existing session with
//!   the same name on start, which would kill a running agent's session.
//! - `PrivilegeMode::Privileged` probes by starting the ETW session; if that
//!   fails (access denied, provider error) it falls back to the tables and
//!   carries the failure as the degraded reason.

use uplink_core::collector::{CollectorHealth, PrivilegeMode};
use uplink_proto::network::{CollectionMode, NetworkCapabilities};

use super::etw::SESSION_NAME;
use crate::error::SourceError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// ETW Kernel-Network + DNS-Client real-time session.
    Etw,
    /// `GetExtendedTcpTable`/`GetExtendedUdpTable` snapshots.
    ConnectionTable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub kind: SourceKind,
    pub degraded_reason: Option<String>,
}

/// Decides which flow source to run and why.
#[derive(Debug, Clone, Copy, Default)]
pub struct SourceSelector;

impl SourceSelector {
    pub const UNPRIVILEGED_REASON: &'static str =
        "connections only: running without the privileged agent (no byte counts)";

    /// First choice for a privilege mode, before any probe.
    pub fn initial(&self, mode: PrivilegeMode) -> Selection {
        match mode {
            PrivilegeMode::Privileged => Selection {
                kind: SourceKind::Etw,
                degraded_reason: None,
            },
            PrivilegeMode::Degraded => Selection {
                kind: SourceKind::ConnectionTable,
                degraded_reason: Some(Self::UNPRIVILEGED_REASON.to_string()),
            },
        }
    }

    /// Fallback after the ETW probe (session start) failed.
    pub fn after_etw_failure(&self, err: &SourceError) -> Selection {
        Selection {
            kind: SourceKind::ConnectionTable,
            degraded_reason: Some(format!(
                "connections only: ETW session '{SESSION_NAME}' unavailable ({err})"
            )),
        }
    }

    /// Collector health derived from capabilities. `EventsLost` is surfaced
    /// in the reason, not just counted.
    pub fn health(&self, caps: &NetworkCapabilities, extra: Option<&str>) -> CollectorHealth {
        let mut reasons: Vec<String> = Vec::new();
        if let Some(reason) = &caps.degraded_reason {
            reasons.push(reason.clone());
        }
        if caps.events_lost > 0 {
            reasons.push(format!("ETW events lost: {}", caps.events_lost));
        }
        if let Some(extra) = extra {
            reasons.push(extra.to_string());
        }
        match caps.mode {
            CollectionMode::Unavailable => CollectorHealth::Unavailable {
                reason: reasons.join("; "),
            },
            _ if reasons.is_empty() => CollectorHealth::Healthy,
            _ => CollectorHealth::Degraded {
                reason: reasons.join("; "),
            },
        }
    }
}
