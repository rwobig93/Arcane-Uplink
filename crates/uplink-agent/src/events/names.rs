//! Replaces the ids in reachability drafts with the names the user
//! gave the target, and adds the target's address. Adapters only know ids,
//! so the hub resolves names before a draft is filtered and stored.

use std::sync::Arc;

use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::events::{field, EventKind};
use uplink_proto::reachability::Target;

use super::adapters::{target_down_summary, target_down_title};
use super::EventDraft;

const REACHABILITY_TARGETS: &str = "targets";

/// Looks names up in the persisted reachability targets.
pub struct EventNames {
    settings: Arc<dyn SettingsStore>,
}

impl EventNames {
    pub fn new(settings: Arc<dyn SettingsStore>) -> Self {
        Self { settings }
    }

    /// `draft` with its title and summary naming the target and a
    /// [`field::REMOTE_HOST`] holding its address, which the target's
    /// exclusions match; drafts of other kinds, and ids with no stored
    /// target, come back unchanged.
    pub async fn resolve(&self, mut draft: EventDraft) -> EventDraft {
        if draft.kind != EventKind::ReachabilityIncident {
            return draft;
        }
        let Some(target) = self.target_of(&draft).await else {
            return draft;
        };
        if let Some(name) = Self::name(&target) {
            draft.title = target_down_title(name);
            draft.summary = target_down_summary(name);
        }
        if !target.host.trim().is_empty() {
            draft = draft.with_field(field::REMOTE_HOST, target.host.trim());
        }
        draft
    }

    async fn target_of(&self, draft: &EventDraft) -> Option<Target> {
        self.stored_target(Self::field(draft, field::TARGET)?).await
    }

    /// The name stored for reachability target `id`; `None` once the target
    /// is gone or has no name.
    pub async fn target_name_of(&self, id: &str) -> Option<String> {
        let target = self.stored_target(id).await?;
        Self::name(&target).map(str::to_owned)
    }

    async fn stored_target(&self, id: &str) -> Option<Target> {
        let targets: Vec<Target> = self
            .settings
            .load_or_default(&settings_key(
                uplink_proto::reachability::PILLAR,
                REACHABILITY_TARGETS,
            ))
            .await
            .ok()?;
        targets.into_iter().find(|target| target.id == id)
    }

    fn name(target: &Target) -> Option<&str> {
        Some(target.name.as_str()).filter(|name| !name.trim().is_empty())
    }

    fn field<'a>(draft: &'a EventDraft, key: &str) -> Option<&'a str> {
        draft
            .fields
            .iter()
            .find(|field| field.key == key)
            .map(|field| field.value.as_str())
    }
}

#[cfg(test)]
mod tests {
    use uplink_collectors::service::MemorySettingsStore;

    use super::*;
    use crate::events::adapters::from_alert_input;

    fn names() -> (EventNames, Arc<dyn SettingsStore>) {
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        (EventNames::new(settings.clone()), settings)
    }

    fn incident(target_id: &str) -> EventDraft {
        from_alert_input(&uplink_proto::alerts::AlertInput::Reachability(
            uplink_proto::reachability::ReachabilityEvent::EndpointDown {
                target_id: target_id.into(),
                consecutive_failures: 3,
                blamed_hop: None,
                ts_unix_ms: 1,
            },
        ))
        .expect("draft")
    }

    #[tokio::test]
    async fn an_unknown_target_keeps_the_id() {
        let (names, _) = names();
        let draft = names.resolve(incident("t-9")).await;
        assert_eq!(draft.title, "Target down: t-9");
        assert_eq!(draft.summary, "t-9 stopped responding");
        assert_eq!(draft.dedup_key.as_deref(), Some("reach:t-9"));
    }

    #[tokio::test]
    async fn a_target_name_is_looked_up_by_id() {
        let (names, settings) = names();
        assert_eq!(names.target_name_of("t-9").await, None);
        let mut target = Target::new("t-9", "192.168.1.1");
        target.name = "Home router".into();
        settings
            .save_typed(
                &settings_key(uplink_proto::reachability::PILLAR, REACHABILITY_TARGETS),
                &vec![target],
            )
            .await
            .expect("saved");
        assert_eq!(
            names.target_name_of("t-9").await.as_deref(),
            Some("Home router")
        );
    }

    #[tokio::test]
    async fn a_stored_target_name_replaces_the_id() {
        let (names, settings) = names();
        let mut target = Target::new("t-9", "192.168.1.1");
        target.name = "Home router".into();
        settings
            .save_typed(
                &settings_key(uplink_proto::reachability::PILLAR, REACHABILITY_TARGETS),
                &vec![target],
            )
            .await
            .expect("saved");
        let draft = names.resolve(incident("t-9")).await;
        assert_eq!(draft.title, "Target down: Home router");
        assert_eq!(draft.summary, "Home router stopped responding");
        assert_eq!(draft.dedup_key.as_deref(), Some("reach:t-9"));
        assert_eq!(host(&draft), Some("192.168.1.1"));
    }

    #[tokio::test]
    async fn a_stored_target_adds_its_address_even_without_a_name() {
        let (names, settings) = names();
        let mut target = Target::new("t-9", "gateway.example");
        target.name = " ".into();
        settings
            .save_typed(
                &settings_key(uplink_proto::reachability::PILLAR, REACHABILITY_TARGETS),
                &vec![target],
            )
            .await
            .expect("saved");
        let draft = names.resolve(incident("t-9")).await;
        assert_eq!(draft.title, "Target down: t-9");
        assert_eq!(host(&draft), Some("gateway.example"));
        assert_eq!(host(&names.resolve(incident("t-1")).await), None);
    }

    fn host(draft: &EventDraft) -> Option<&str> {
        EventNames::field(draft, field::REMOTE_HOST)
    }
}
