//! IPC permission tiers. Every request the UI (or any client) sends to the
//! agent is authorised against one of these tiers before it is handled.

/// Permission tier required to invoke an IPC operation.
///
/// - [`PermissionTier::Read`]: subscribe to / read collector data and alerts.
/// - [`PermissionTier::Configure`]: change settings, thresholds, notification
///   channels, retention policy, and request an install of the latest signed
///   release (`updates` `Install` - the agent pins what it installs,
///   so the caller only chooses *when*).
/// - [`PermissionTier::Act`]: privileged entity actions (end a process,
///   control a service, delete, inspect what the caller cannot read), only
///   in the `actions` pillar. Requires SYSTEM or an elevated administrator on
///   Windows and a polkit action on Linux; the agent refuses `Act` for every
///   other pillar.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum PermissionTier {
    Read,
    Configure,
    Act,
}

impl PermissionTier {
    /// Whether `self` satisfies a requirement of `required` (tiers are
    /// ordered `Read < Configure < Act`, and a higher tier satisfies any
    /// lower requirement).
    pub fn satisfies(self, required: PermissionTier) -> bool {
        self >= required
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn act_satisfies_every_lower_tier() {
        assert!(PermissionTier::Act.satisfies(PermissionTier::Read));
        assert!(PermissionTier::Act.satisfies(PermissionTier::Configure));
        assert!(PermissionTier::Act.satisfies(PermissionTier::Act));
    }

    #[test]
    fn read_does_not_satisfy_configure() {
        assert!(!PermissionTier::Read.satisfies(PermissionTier::Configure));
    }
}
