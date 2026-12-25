//! The alert detail dialog: everything the service recorded about one alert.

use iced::widget::{column, row, text};
use iced::{Alignment, Element};
use uplink_proto::alerts::{AlertRecord, AlertState, Rule, Severity};

use super::format::{
    acknowledger, detail_label, detail_value, format_date_time, is_alert_snoozed, severity_label,
    severity_tone, AlertStatus, RuleLabel, UNKNOWN_VALUE,
};
use super::rule_preview::spoken_duration;
use super::Message;
use crate::kit::badge::Badge;
use crate::kit::field_list::FieldList;
use crate::kit::form::{action_button, spacer};
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::panel::Section as PanelSection;
use crate::theme::{ButtonKind, Palette};

const SUPPRESSED_NOTICE: &str = "Notifications were not sent: quiet hours, acknowledged or snoozed";
pub const UNAVAILABLE_NOTICE: &str = "This alert is no longer available";

/// The list a dialog was opened from; History is read-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailOrigin {
    Active,
    History,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub label: String,
    pub value: String,
}

impl Field {
    fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: &'static str,
    pub fields: Vec<Field>,
}

/// The footer actions that change the alert; absent for a dialog opened from History.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Actions {
    /// Whether Acknowledge can be pressed; it is disabled once the alert is acknowledged.
    pub acknowledge_enabled: bool,
    /// Whether the Snooze button cancels a snooze that is in effect instead.
    pub snooze_cancels: bool,
}

/// What the dialog shows, derived from one record and the page's rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailModel {
    pub available: bool,
    pub summary: String,
    pub badges: Option<(Severity, AlertStatus)>,
    pub suppressed: bool,
    pub sections: Vec<Section>,
    /// The rule behind the alert while it still exists.
    pub edit_rule: Option<String>,
    pub actions: Option<Actions>,
}

impl DetailModel {
    pub fn unavailable() -> Self {
        Self {
            available: false,
            summary: UNAVAILABLE_NOTICE.to_owned(),
            badges: None,
            suppressed: false,
            sections: Vec::new(),
            edit_rule: None,
            actions: None,
        }
    }

    pub fn from_record(
        record: &AlertRecord,
        origin: DetailOrigin,
        rules: &[Rule],
        now_unix_ms: i64,
    ) -> Self {
        let rule = rules.iter().find(|rule| rule.id == record.rule_id);
        let firing = record.state == AlertState::Firing;

        let end = record.resolved_unix_ms.unwrap_or(now_unix_ms);
        let elapsed = spoken_duration(end.saturating_sub(record.fired_unix_ms).max(0) as u64);
        let mut timing = vec![Field::new(
            "Started",
            format_date_time(Some(record.fired_unix_ms)),
        )];
        if record.resolved_unix_ms.is_some() {
            timing.push(Field::new(
                "Cleared",
                format_date_time(record.resolved_unix_ms),
            ));
            timing.push(Field::new("Duration", elapsed));
        } else {
            timing.push(Field::new("Duration", format!("{elapsed} so far")));
        }
        let mut sections = vec![Section {
            title: "Timing",
            fields: timing,
        }];

        let mut rule_fields = vec![
            Field::new("Rule", RuleLabel::of(record, rules).text()),
            Field::new("Rule id", record.rule_id.as_str()),
            Field::new("Alert id", record.id.to_string()),
        ];
        if !record.context.dedup_key.is_empty() {
            rule_fields.push(Field::new("Dedup key", record.context.dedup_key.as_str()));
        }
        sections.push(Section {
            title: "Rule",
            fields: rule_fields,
        });

        if let Some(at) = record.acknowledged_at_unix_ms {
            let mut fields = vec![
                Field::new("Acknowledged by", acknowledger(record)),
                Field::new("Acknowledged at", format_date_time(Some(at))),
            ];
            if let (Some(_), Some(account_id)) =
                (&record.acknowledged_by_name, &record.acknowledged_by)
            {
                fields.insert(1, Field::new("Account id", account_id.as_str()));
            }
            sections.push(Section {
                title: "Acknowledgement",
                fields,
            });
        }
        if is_alert_snoozed(record, now_unix_ms) {
            sections.push(Section {
                title: "Snooze",
                fields: vec![Field::new(
                    "Snoozed until",
                    format_date_time(record.snoozed_until_unix_ms),
                )],
            });
        }
        if !record.context.details.is_empty() {
            sections.push(Section {
                title: "Details",
                fields: record
                    .context
                    .details
                    .iter()
                    .map(|(key, value)| Field::new(detail_label(key), detail_value(key, value)))
                    .collect(),
            });
        }

        let actions = (origin == DetailOrigin::Active && firing).then(|| Actions {
            acknowledge_enabled: record.acknowledged_at_unix_ms.is_none(),
            snooze_cancels: is_alert_snoozed(record, now_unix_ms),
        });
        Self {
            available: true,
            summary: record.context.summary.clone(),
            badges: Some((record.severity, AlertStatus::of(record, now_unix_ms))),
            suppressed: record.notifications_suppressed,
            sections,
            edit_rule: rule.map(|rule| rule.id.clone()),
            actions,
        }
    }

    /// Plain text of the whole dialog for the clipboard.
    pub fn copy_text(&self) -> String {
        let mut lines = vec![self.summary.clone()];
        if let Some((severity, status)) = self.badges {
            lines.push(format!("{} - {}", severity_label(severity), status.label()));
        }
        if self.suppressed {
            lines.push(SUPPRESSED_NOTICE.to_owned());
        }
        for section in &self.sections {
            lines.push(String::new());
            lines.push(section.title.to_owned());
            for field in &section.fields {
                let value = if field.value.is_empty() {
                    UNKNOWN_VALUE
                } else {
                    &field.value
                };
                lines.push(format!("{}: {value}", field.label));
            }
        }
        lines.join("\n")
    }
}

/// The dialog layered over `base`.
pub fn view<'a>(
    base: Element<'a, Message>,
    model: &DetailModel,
    busy: bool,
    p: Palette,
) -> Element<'a, Message> {
    let mut body = column![].spacing(14);
    if let Some((severity, status)) = model.badges {
        body = body.push(
            row![
                Badge::new(severity_label(severity))
                    .tone(severity_tone(severity))
                    .view(p),
                Badge::new(status.label()).tone(status.tone()).view(p),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }
    body = body.push(
        text(model.summary.clone())
            .size(14)
            .color(p.text)
            .wrapping(text::Wrapping::WordOrGlyph),
    );
    if model.suppressed {
        body = body.push(text(SUPPRESSED_NOTICE).size(12).color(p.text_muted));
    }
    for section in section_views(model, p) {
        body = body.push(section);
    }

    Modal::new(base, modal::body(p, body), Message::CloseDetail)
        .title("Alert details")
        .size(ModalSize::Standard)
        .footer(footer(model, busy, p))
        .view(p)
}

/// One bordered block per model section.
fn section_views<'a>(model: &DetailModel, p: Palette) -> Vec<Element<'a, Message>> {
    model
        .sections
        .iter()
        .map(|section| {
            let rows = FieldList::new(
                section
                    .fields
                    .iter()
                    .map(|field| (field.label.as_str(), field.value.as_str())),
            );
            PanelSection::new(section.title, rows.view(p)).view(p)
        })
        .collect()
}

fn footer<'a>(model: &DetailModel, busy: bool, p: Palette) -> Element<'a, Message> {
    let mut actions = row![].spacing(8).align_y(Alignment::Center);
    if model.available {
        actions = actions.push(action_button(
            p,
            "Copy",
            ButtonKind::Ghost,
            Some(Message::CopyDetail),
        ));
        if let Some(rule_id) = &model.edit_rule {
            actions = actions.push(action_button(
                p,
                "Edit rule",
                ButtonKind::Ghost,
                Some(Message::EditRule(rule_id.clone())),
            ));
        }
    }
    actions = actions.push(spacer());
    if let Some(change) = model.actions {
        let snooze = if change.snooze_cancels {
            "Cancel snooze"
        } else {
            "Snooze"
        };
        actions = actions
            .push(action_button(
                p,
                "Acknowledge",
                ButtonKind::Ghost,
                (!busy && change.acknowledge_enabled).then_some(Message::DetailAcknowledge),
            ))
            .push(action_button(
                p,
                snooze,
                ButtonKind::Ghost,
                (!busy).then_some(Message::DetailSnooze),
            ));
    }
    actions
        .push(action_button(
            p,
            "Close",
            ButtonKind::Primary,
            Some(Message::CloseDetail),
        ))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_proto::alerts::{AlertContext, RuleKind};

    fn rule(id: &str, name: &str) -> Rule {
        Rule {
            id: id.into(),
            name: name.into(),
            enabled: true,
            severity: Severity::Warning,
            kind: RuleKind::Reachability {
                target_id: None,
                kinds: vec![],
            },
            channels: vec![],
            cooldown_secs: 0,
        }
    }

    fn record() -> AlertRecord {
        AlertRecord {
            id: 7,
            rule_id: "r1".into(),
            severity: Severity::Critical,
            state: AlertState::Firing,
            fired_unix_ms: 1_000,
            resolved_unix_ms: None,
            context: AlertContext {
                summary: "Gateway down".into(),
                ..Default::default()
            },
            notifications_suppressed: false,
            acknowledged_at_unix_ms: None,
            acknowledged_by: None,
            snoozed_until_unix_ms: None,
            acknowledged_by_name: None,
        }
    }

    fn model(record: &AlertRecord, origin: DetailOrigin, now: i64) -> DetailModel {
        DetailModel::from_record(record, origin, &[rule("r1", "Gateway")], now)
    }

    fn value<'a>(model: &'a DetailModel, label: &str) -> Option<&'a str> {
        model
            .sections
            .iter()
            .flat_map(|s| &s.fields)
            .find(|f| f.label == label)
            .map(|f| f.value.as_str())
    }

    fn has_section(model: &DetailModel, title: &str) -> bool {
        model.sections.iter().any(|s| s.title == title)
    }

    #[test]
    fn the_rule_name_is_resolved_with_titles_for_builtin_and_deleted_rules() {
        let alert = record();
        let known = model(&alert, DetailOrigin::Active, 5_000);
        assert_eq!(value(&known, "Rule"), Some("Gateway"));
        assert_eq!(known.edit_rule.as_deref(), Some("r1"));

        let gone = DetailModel::from_record(&alert, DetailOrigin::Active, &[], 5_000);
        assert_eq!(value(&gone, "Rule"), Some("Deleted rule"));
        assert_eq!(value(&gone, "Rule id"), Some("r1"));
        assert_eq!(gone.edit_rule, None);

        let mut builtin = alert.clone();
        builtin.rule_id = "builtin:events:install_failed".into();
        let builtin = DetailModel::from_record(&builtin, DetailOrigin::Active, &[], 5_000);
        assert_eq!(value(&builtin, "Rule"), Some("Install failed"));
    }

    #[test]
    fn the_duration_runs_to_the_clear_time_or_to_now() {
        let mut alert = record();
        let firing = model(&alert, DetailOrigin::Active, 126_000);
        assert_eq!(
            value(&firing, "Duration"),
            Some("2 minutes 5 seconds so far")
        );
        assert_eq!(value(&firing, "Cleared"), None);

        alert.state = AlertState::Resolved;
        alert.resolved_unix_ms = Some(61_000);
        let cleared = model(&alert, DetailOrigin::History, 999_999);
        assert_eq!(value(&cleared, "Duration"), Some("1 minute"));
        assert!(value(&cleared, "Cleared").is_some());
    }

    #[test]
    fn details_are_humanised_with_unknown_keys_shown_raw() {
        let mut alert = record();
        let details = &mut alert.context.details;
        details.insert("down_for_ms".into(), "125000".into());
        details.insert("target".into(), "router".into());
        details.insert("mystery_key".into(), "42".into());
        let m = model(&alert, DetailOrigin::Active, 5_000);
        assert_eq!(value(&m, "Down for"), Some("2 minutes 5 seconds"));
        assert_eq!(value(&m, "Target"), Some("router"));
        assert_eq!(value(&m, "mystery_key"), Some("42"));
        assert_eq!(value(&m, "down_for_ms"), None);
    }

    #[test]
    fn the_suppressed_notice_follows_the_flag() {
        let mut alert = record();
        assert!(!model(&alert, DetailOrigin::Active, 0).suppressed);
        alert.notifications_suppressed = true;
        let m = model(&alert, DetailOrigin::Active, 0);
        assert!(m.suppressed);
        assert!(m.copy_text().contains(SUPPRESSED_NOTICE));
    }

    #[test]
    fn the_acknowledger_shows_the_name_with_the_account_id_else_the_raw_id_else_unknown() {
        let mut alert = record();
        alert.acknowledged_at_unix_ms = Some(2_000);
        alert.acknowledged_by = Some("S-1-5-21-9".into());
        alert.acknowledged_by_name = Some("HOST\\alice".into());
        let named = model(&alert, DetailOrigin::Active, 5_000);
        assert_eq!(value(&named, "Acknowledged by"), Some("HOST\\alice"));
        assert_eq!(value(&named, "Account id"), Some("S-1-5-21-9"));

        alert.acknowledged_by_name = None;
        let raw = model(&alert, DetailOrigin::Active, 5_000);
        assert_eq!(value(&raw, "Acknowledged by"), Some("S-1-5-21-9"));
        assert_eq!(value(&raw, "Account id"), None);

        alert.acknowledged_by = None;
        let unknown = model(&alert, DetailOrigin::Active, 5_000);
        assert_eq!(value(&unknown, "Acknowledged by"), Some("Unknown user"));
    }

    #[test]
    fn acknowledgement_and_snooze_sections_appear_only_when_they_apply() {
        let mut alert = record();
        let plain = model(&alert, DetailOrigin::Active, 5_000);
        assert!(!has_section(&plain, "Acknowledgement"));
        assert!(!has_section(&plain, "Snooze"));

        alert.acknowledged_at_unix_ms = Some(2_000);
        alert.acknowledged_by = Some("Alice".into());
        alert.snoozed_until_unix_ms = Some(9_000);
        let m = model(&alert, DetailOrigin::Active, 5_000);
        assert_eq!(value(&m, "Acknowledged by"), Some("Alice"));
        assert!(has_section(&m, "Snooze"));

        let expired = model(&alert, DetailOrigin::Active, 9_000);
        assert!(!has_section(&expired, "Snooze"));
    }

    #[test]
    fn actions_exist_only_for_a_firing_alert_opened_from_active() {
        let mut alert = record();
        let active = model(&alert, DetailOrigin::Active, 5_000);
        assert_eq!(
            active.actions,
            Some(Actions {
                acknowledge_enabled: true,
                snooze_cancels: false
            })
        );
        assert_eq!(model(&alert, DetailOrigin::History, 5_000).actions, None);

        alert.acknowledged_at_unix_ms = Some(2_000);
        alert.snoozed_until_unix_ms = Some(9_000);
        assert_eq!(
            model(&alert, DetailOrigin::Active, 5_000).actions,
            Some(Actions {
                acknowledge_enabled: false,
                snooze_cancels: true
            })
        );

        alert.state = AlertState::Resolved;
        assert_eq!(model(&alert, DetailOrigin::Active, 5_000).actions, None);
    }

    #[test]
    fn a_vanished_alert_yields_the_unavailable_model() {
        let m = DetailModel::unavailable();
        assert!(!m.available);
        assert_eq!(m.summary, UNAVAILABLE_NOTICE);
        assert!(m.sections.is_empty() && m.actions.is_none() && m.edit_rule.is_none());
    }

    #[test]
    fn the_view_has_one_block_per_section() {
        let mut alert = record();
        alert.acknowledged_at_unix_ms = Some(2_000);
        let m = model(&alert, DetailOrigin::Active, 5_000);
        assert_eq!(m.sections.len(), 3);
        assert_eq!(section_views(&m, Palette::default()).len(), 3);
    }

    #[test]
    fn the_badge_reflects_acknowledgement_and_snooze() {
        let mut alert = record();
        assert_eq!(
            model(&alert, DetailOrigin::Active, 5_000).badges,
            Some((Severity::Critical, AlertStatus::Active))
        );

        alert.snoozed_until_unix_ms = Some(9_000);
        assert_eq!(
            model(&alert, DetailOrigin::Active, 5_000).badges,
            Some((Severity::Critical, AlertStatus::Snoozed))
        );

        alert.acknowledged_at_unix_ms = Some(2_000);
        assert_eq!(
            model(&alert, DetailOrigin::Active, 5_000).badges,
            Some((Severity::Critical, AlertStatus::Acknowledged))
        );

        alert.state = AlertState::Resolved;
        assert_eq!(
            model(&alert, DetailOrigin::History, 5_000).badges,
            Some((Severity::Critical, AlertStatus::Cleared))
        );
    }

    #[test]
    fn the_copy_text_lists_every_section() {
        let text = model(&record(), DetailOrigin::Active, 5_000).copy_text();
        assert!(text.starts_with("Gateway down\nCritical - Active"));
        assert!(text.contains("Rule: Gateway"));
    }
}
