//! Caller scoping for widget windows.
//!
//! Widget windows are the least-trusted surface of the app, so the host
//! applies a policy by who is asking:
//!
//! - A [`Caller`] that is a widget only gets `Read` tier pillar commands and
//!   topics ([`Caller::allows_tier`]) and cannot manage widgets
//!   ([`Caller::require_main`]).
//! - Pillar subscriptions are opened with the caller's [`Caller::owner`], so
//!   closing a widget ends exactly its own subscriptions
//!   (`HostHandle::close_owner`).
//! - [`Caller::guard_command`] / [`Caller::guard_topic`] resolve the tier
//!   through the host router, then apply the policy.

use uplink_core::tier::PermissionTier;

use crate::ipc::HostHandle;

pub const MAIN_OWNER: &str = "main";
pub const WIDGET_OWNER_PREFIX: &str = "widget-";

pub fn owner_for(id: &str) -> String {
    format!("{WIDGET_OWNER_PREFIX}{id}")
}

pub fn is_widget_owner(owner: &str) -> bool {
    owner.starts_with(WIDGET_OWNER_PREFIX)
}

/// The window on whose behalf the host is acting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    Main,
    Widget(String),
    /// Any other window; keeps the router's own tier rules.
    Other(String),
}

impl Caller {
    /// Reads a caller from its owner string (`main`, `widget-<id>`, other).
    pub fn from_owner(owner: &str) -> Self {
        if owner == MAIN_OWNER {
            Self::Main
        } else if let Some(id) = owner.strip_prefix(WIDGET_OWNER_PREFIX) {
            Self::Widget(id.to_string())
        } else {
            Self::Other(owner.to_string())
        }
    }

    pub fn owner(&self) -> String {
        match self {
            Self::Main => MAIN_OWNER.to_string(),
            Self::Widget(id) => owner_for(id),
            Self::Other(owner) => owner.clone(),
        }
    }

    /// Widget windows are read-only consumers: `Configure` and `Act` are
    /// refused whatever route would serve them.
    pub fn allows_tier(&self, tier: PermissionTier) -> bool {
        !matches!(self, Self::Widget(_)) || tier == PermissionTier::Read
    }

    /// Widget management (add, remove, change mode, keep-open setting) is
    /// only accepted from the main window.
    pub fn require_main(&self) -> Result<(), String> {
        match self {
            Self::Main => Ok(()),
            other => Err(format!("window '{}' may not manage widgets", other.owner())),
        }
    }

    fn check(&self, tier: PermissionTier) -> Result<(), String> {
        if self.allows_tier(tier) {
            Ok(())
        } else {
            Err(format!(
                "window '{}' may only use read access (requested {tier:?})",
                self.owner()
            ))
        }
    }

    /// Resolves the tier of `command` and refuses it when this caller may not
    /// use it.
    pub fn guard_command(
        &self,
        host: &HostHandle,
        pillar: &str,
        command: &serde_json::Value,
    ) -> Result<PermissionTier, String> {
        let tier = host
            .command_tier(pillar, command)
            .map_err(|error| format!("{error:?}"))?;
        self.check(tier)?;
        Ok(tier)
    }

    /// Like [`Self::guard_command`], for a subscription topic.
    pub fn guard_topic(
        &self,
        host: &HostHandle,
        pillar: &str,
        topic: &serde_json::Value,
    ) -> Result<PermissionTier, String> {
        let tier = host
            .topic_tier(pillar, topic)
            .map_err(|error| format!("{error:?}"))?;
        self.check(tier)?;
        Ok(tier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_windows_never_get_configure_or_act() {
        let widget = Caller::Widget("abc".into());
        assert!(widget.allows_tier(PermissionTier::Read));
        assert!(!widget.allows_tier(PermissionTier::Configure));
        assert!(!widget.allows_tier(PermissionTier::Act));
        assert!(Caller::Main.allows_tier(PermissionTier::Configure));
        assert!(Caller::Other("x".into()).allows_tier(PermissionTier::Act));
    }

    #[test]
    fn only_main_manages_widgets() {
        assert!(Caller::Main.require_main().is_ok());
        assert!(Caller::Widget("abc".into()).require_main().is_err());
        assert!(Caller::Other("other".into()).require_main().is_err());
    }

    #[test]
    fn owners_round_trip_and_match_the_widget_prefix() {
        assert_eq!(owner_for("k3x"), "widget-k3x");
        assert!(is_widget_owner(&owner_for("k3x")));
        assert!(!is_widget_owner(MAIN_OWNER));
        for caller in [
            Caller::Main,
            Caller::Widget("k3x".into()),
            Caller::Other("settings".into()),
        ] {
            assert_eq!(Caller::from_owner(&caller.owner()), caller);
        }
    }

    #[test]
    fn a_refused_tier_names_the_window() {
        let error = Caller::Widget("abc".into())
            .check(PermissionTier::Configure)
            .unwrap_err();
        assert!(error.contains("widget-abc"), "{error}");
    }
}
