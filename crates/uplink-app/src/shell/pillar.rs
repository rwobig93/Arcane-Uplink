//! The event of one pillar subscription, as the shell hands it to the feature that owns it.
//!
//! Features open subscriptions through `ctx.host.subscribe(OWNER, ..)` and remember the returned
//! id. The shell resolves the owner of each host event and delivers it straight to that feature's
//! update, which still matches the id.
//!
//! A consumer that lost messages is told through a [`PillarEvent::resync`] event, which carries no
//! real subscription id, so it can reload what it would have missed.

use serde_json::Value;

/// One serialised `PillarMessage` of a subscription.
#[derive(Debug, Clone, PartialEq)]
pub struct PillarEvent {
    pub subscription: u64,
    pub data: Value,
}

/// Subscription id of the synthetic event sent after a lag; the host never issues it.
const RESYNC_SUBSCRIPTION: u64 = u64::MAX;

impl PillarEvent {
    /// Reports that messages of the owner's subscriptions were lost.
    pub fn resync() -> Self {
        Self {
            subscription: RESYNC_SUBSCRIPTION,
            data: Value::Null,
        }
    }

    pub fn is_resync(&self) -> bool {
        self.subscription == RESYNC_SUBSCRIPTION
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resync_is_distinct_from_host_events() {
        let event = PillarEvent {
            subscription: 3,
            data: Value::Null,
        };
        assert!(PillarEvent::resync().is_resync());
        assert!(!event.is_resync());
    }
}
