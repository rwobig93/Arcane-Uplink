//! Target create/edit form with per-kind service check fields and inline validation.
//!
//! Errors show for fields the user has edited, and for every field once a save is attempted;
//! a form with errors never reaches the agent. An empty check URL keeps the stored one.

use std::collections::HashSet;
use std::fmt;

use iced::widget::{column, container, pick_list, row, text_editor};
use iced::{Alignment, Background, Border, Element, Length, Theme};
use uplink_proto::reachability::{DnsRecordType, HttpMethod, ProbeModes, Target};

use super::client::Failure;
use super::model::check_form::{
    dns_record_label, http_method_label, CheckField, CheckKindId, DNS_RECORD_TYPES, HTTP_METHODS,
};
use super::model::field_errors::FieldErrors;
use super::model::limits::ProbeBounds;
use super::model::target_form::{ProtocolKind, TargetField, TargetFormValues};
use crate::kit::form::{
    action_button, caption, error_slot, error_text, field, input, muted_text, switch, warning_text,
};
use crate::kit::form_draft::FormDraft;
use crate::kit::modal;
use crate::kit::panel::Section;
use crate::theme::color::with_alpha;
use crate::theme::{ButtonKind, Palette};

const ENABLED_LABEL: &str = "Enabled";

/// A numeric form field with its explanation and the default a new target starts with.
struct NumberField<'a> {
    label: &'static str,
    help: &'static str,
    field: TargetField,
    default: &'a str,
    unit: &'static str,
}

impl NumberField<'_> {
    fn default_note(&self) -> String {
        match (self.default.is_empty(), self.unit.is_empty()) {
            (true, _) => "Default: no limit".to_owned(),
            (false, true) => format!("Default: {}", self.default),
            (false, false) => format!("Default: {} {}", self.default, self.unit),
        }
    }
}

#[derive(Debug, Clone)]
pub enum TargetEdit {
    Name(String),
    Host(String),
    Protocol(ProtocolChoice),
    Port(String),
    Ipv4(bool),
    Ipv6(bool),
    PingInterval(String),
    TraceInterval(String),
    PingCount(String),
    Timeout(String),
    MaxHops(String),
    ConsecutiveFailures(String),
    LatencyMs(String),
    LossPct(String),
    Enabled(bool),
    CheckKind(CheckKindId),
    CheckUrl(String),
    CheckMethod(MethodChoice),
    CheckPort(String),
    CheckRecord(RecordChoice),
    Conditions(text_editor::Action),
    AllowPrivateNetworks(bool),
    AllowPlaintextHttp(bool),
}

/// A protocol option, labelled when the active probe modes cannot run it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolChoice {
    pub kind: ProtocolKind,
    pub available: bool,
}

impl fmt::Display for ProtocolChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.available {
            f.write_str(self.kind.label())
        } else {
            write!(f, "{} (unavailable - ICMP only)", self.kind.label())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodChoice(pub HttpMethod);

impl fmt::Display for MethodChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(http_method_label(self.0))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordChoice(pub DnsRecordType);

impl fmt::Display for RecordChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(dns_record_label(self.0))
    }
}

pub struct TargetEditor {
    form: FormDraft<TargetFormValues, Failure>,
    conditions: text_editor::Content,
    touched: HashSet<TargetField>,
    check_touched: HashSet<CheckField>,
    show_all: bool,
}

impl fmt::Debug for TargetEditor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TargetEditor")
            .field("values", self.form.draft())
            .field("saving", &self.form.is_saving())
            .field("error", &self.form.error())
            .finish_non_exhaustive()
    }
}

impl TargetEditor {
    pub fn blank() -> Self {
        Self::from_values(TargetFormValues::empty())
    }

    pub fn edit(target: &Target) -> Self {
        Self::from_values(TargetFormValues::from_target(target))
    }

    fn from_values(values: TargetFormValues) -> Self {
        Self {
            conditions: text_editor::Content::with_text(&values.check.conditions),
            form: FormDraft::new(values),
            touched: HashSet::new(),
            check_touched: HashSet::new(),
            show_all: false,
        }
    }

    pub fn error(&self) -> Option<&Failure> {
        self.form.error()
    }

    pub fn is_saving(&self) -> bool {
        self.form.is_saving()
    }

    /// Ends the in-flight save and keeps the draft so the user can retry.
    pub fn on_failed(&mut self, failure: Failure) {
        self.form.on_failed(failure);
    }

    pub fn is_new(&self) -> bool {
        self.form.draft().is_new()
    }

    pub fn apply(&mut self, edit: TargetEdit) {
        let v = self.form.draft_mut();
        let touched = match edit {
            TargetEdit::Name(s) => {
                v.name = s;
                Some(TargetField::Name)
            }
            TargetEdit::Host(s) => {
                v.host = s;
                Some(TargetField::Host)
            }
            TargetEdit::Protocol(choice) => {
                v.protocol = choice.kind;
                Some(TargetField::Protocol)
            }
            TargetEdit::Port(s) => {
                v.port = s;
                Some(TargetField::Port)
            }
            TargetEdit::Ipv4(b) => {
                v.ipv4 = b;
                Some(TargetField::Ipv4)
            }
            TargetEdit::Ipv6(b) => {
                v.ipv6 = b;
                Some(TargetField::Ipv4)
            }
            TargetEdit::PingInterval(s) => {
                v.ping_interval_secs = s;
                Some(TargetField::PingIntervalSecs)
            }
            TargetEdit::TraceInterval(s) => {
                v.trace_interval_secs = s;
                Some(TargetField::TraceIntervalSecs)
            }
            TargetEdit::PingCount(s) => {
                v.ping_count = s;
                Some(TargetField::PingCount)
            }
            TargetEdit::Timeout(s) => {
                v.timeout_ms = s;
                Some(TargetField::TimeoutMs)
            }
            TargetEdit::MaxHops(s) => {
                v.max_hops = s;
                Some(TargetField::MaxHops)
            }
            TargetEdit::ConsecutiveFailures(s) => {
                v.consecutive_failures = s;
                Some(TargetField::ConsecutiveFailures)
            }
            TargetEdit::LatencyMs(s) => {
                v.latency_ms = s;
                Some(TargetField::LatencyMs)
            }
            TargetEdit::LossPct(s) => {
                v.loss_pct = s;
                Some(TargetField::LossPct)
            }
            TargetEdit::Enabled(b) => {
                v.enabled = b;
                None
            }
            TargetEdit::CheckKind(kind) => {
                v.check.select_kind(kind);
                self.conditions = text_editor::Content::with_text(&v.check.conditions);
                None
            }
            TargetEdit::CheckUrl(s) => {
                v.check.edit_url(s);
                self.check_touched.insert(CheckField::Url);
                None
            }
            TargetEdit::CheckMethod(choice) => {
                v.check.method = choice.0;
                None
            }
            TargetEdit::CheckPort(s) => {
                v.check.port = s;
                self.check_touched.insert(CheckField::Port);
                None
            }
            TargetEdit::CheckRecord(choice) => {
                v.check.record = choice.0;
                None
            }
            TargetEdit::Conditions(action) => {
                let edits = action.is_edit();
                self.conditions.perform(action);
                if edits {
                    v.check.conditions = self.conditions.text();
                    self.check_touched.insert(CheckField::Conditions);
                }
                None
            }
            TargetEdit::AllowPrivateNetworks(b) => {
                v.check.allow_private_networks = b;
                None
            }
            TargetEdit::AllowPlaintextHttp(b) => {
                v.check.allow_plaintext_http = b;
                self.check_touched.insert(CheckField::Url);
                None
            }
        };
        if let Some(field) = touched {
            self.touched.insert(field);
        }
        self.form.clear_error();
    }

    /// Form-level refusal that no single field owns.
    pub fn capacity_error(&self, configured: usize) -> Option<String> {
        ProbeBounds::DEFAULT.capacity_error(configured, self.is_new())
    }

    /// The target to save, or `None` with every error revealed.
    pub fn submit(&mut self, modes: Option<&ProbeModes>, configured: usize) -> Option<Target> {
        if self.form.is_saving() {
            return None;
        }
        let errors = self.form.draft().validate(modes);
        if !errors.is_empty() || self.capacity_error(configured).is_some() {
            self.show_all = true;
            return None;
        }
        Some(self.form.begin_save().to_target())
    }

    /// Reason a save was refused, for the anchored footer so it stays visible while the form
    /// scrolls: the agent's rejection, the capacity limit, or a prompt to fix the marked fields.
    pub fn footer_message(&self, modes: Option<&ProbeModes>, configured: usize) -> Option<String> {
        if let Some(failure) = self
            .form
            .error()
            .filter(|f| matches!(f, Failure::Rejected { .. }))
        {
            return Some(failure.message());
        }
        if !self.show_all {
            return None;
        }
        self.capacity_error(configured).or_else(|| {
            (!self.form.draft().validate(modes).is_empty())
                .then(|| "Fix the highlighted fields to save".to_owned())
        })
    }

    fn shown(&self, errors: &FieldErrors<TargetField>, field: TargetField) -> Option<String> {
        (self.show_all || self.touched.contains(&field))
            .then(|| errors.get(field).map(str::to_owned))
            .flatten()
    }

    fn shown_check(&self, errors: &FieldErrors<CheckField>, field: CheckField) -> Option<String> {
        (self.show_all || self.check_touched.contains(&field))
            .then(|| errors.get(field).map(str::to_owned))
            .flatten()
    }

    pub fn view<'a>(
        &'a self,
        p: Palette,
        modes: Option<&ProbeModes>,
        degraded_reason: Option<&str>,
    ) -> Element<'a, TargetEdit> {
        let v = self.form.draft();
        let errors = v.validate(modes);
        let probe_fields = v.check.kind.uses_probe_fields();
        let mut body = column![].spacing(12).width(Length::Fill);

        if let Some(reason) = degraded_reason {
            body = body.push(warning_text(p, reason.to_owned()));
        }
        if !probe_fields {
            body = body.push(self.check_section(p));
        }

        let mut target = column![
            with_error(
                p,
                field(
                    p,
                    "Name",
                    None,
                    input(p, "Example", &v.name, TargetEdit::Name),
                ),
                self.shown(&errors, TargetField::Name),
            ),
            with_error(
                p,
                field(
                    p,
                    "Host",
                    Some("Hostname or IP address to probe"),
                    input(p, "example.com or 1.1.1.1", &v.host, TargetEdit::Host),
                ),
                self.shown(&errors, TargetField::Host),
            ),
        ]
        .spacing(12);
        if probe_fields {
            target = target.push(with_error(
                p,
                column![
                    caption(
                        p,
                        "Internet protocol versions",
                        Some("Choose the versions to probe over. Default: IPv4 only."),
                    ),
                    row![
                        switch(p, "IPv4", v.ipv4, TargetEdit::Ipv4),
                        switch(p, "IPv6", v.ipv6, TargetEdit::Ipv6)
                    ]
                    .spacing(24),
                ]
                .spacing(6),
                self.shown(&errors, TargetField::Ipv4),
            ));
        }
        body = body.push(Section::new("Target", target).view(p));

        let defaults = TargetFormValues::empty();
        let mut probing = Vec::new();
        probing.push(self.number(
            p,
            &errors,
            NumberField {
                label: "Check every (seconds)",
                help: "How often the target is pinged to measure speed and packet loss.",
                field: TargetField::PingIntervalSecs,
                default: &defaults.ping_interval_secs,
                unit: "seconds",
            },
            &v.ping_interval_secs,
            TargetEdit::PingInterval,
        ));
        if probe_fields {
            probing.push(self.number(
                p,
                &errors,
                NumberField {
                    label: "Route check every (seconds)",
                    help: "How often the route to the target is traced hop by hop.",
                    field: TargetField::TraceIntervalSecs,
                    default: &defaults.trace_interval_secs,
                    unit: "seconds",
                },
                &v.trace_interval_secs,
                TargetEdit::TraceInterval,
            ));
            probing.push(self.number(
                p,
                &errors,
                NumberField {
                    label: "Pings per check",
                    help: "How many pings each check sends. More pings give steadier averages.",
                    field: TargetField::PingCount,
                    default: &defaults.ping_count,
                    unit: "",
                },
                &v.ping_count,
                TargetEdit::PingCount,
            ));
        }
        probing.push(self.number(
            p,
            &errors,
            NumberField {
                label: "Wait for a reply (ms)",
                help: "How long to wait for a reply before counting a ping as lost.",
                field: TargetField::TimeoutMs,
                default: &defaults.timeout_ms,
                unit: "ms",
            },
            &v.timeout_ms,
            TargetEdit::Timeout,
        ));
        if probe_fields {
            probing.push(self.number(
                p,
                &errors,
                NumberField {
                    label: "Maximum hops",
                    help: "How many network hops a route check follows before it stops.",
                    field: TargetField::MaxHops,
                    default: &defaults.max_hops,
                    unit: "",
                },
                &v.max_hops,
                TargetEdit::MaxHops,
            ));
        }
        body = body.push(Section::new("Probe", pairs(probing)).view(p));
        let mut alerting = column![].spacing(12);
        alerting = alerting.push(self.number(
            p,
            &errors,
            NumberField {
                label: "Alert after this many failed checks",
                help: "The target counts as down after this many failed checks in a row.",
                field: TargetField::ConsecutiveFailures,
                default: &defaults.consecutive_failures,
                unit: "",
            },
            &v.consecutive_failures,
            TargetEdit::ConsecutiveFailures,
        ));
        alerting = alerting.push(pair(
            self.number(
                p,
                &errors,
                NumberField {
                    label: "Alert if latency is above (ms, optional)",
                    help: "Raises an incident when the average round-trip time is higher than this. Leave blank for no limit.",
                    field: TargetField::LatencyMs,
                    default: &defaults.latency_ms,
                    unit: "ms",
                },
                &v.latency_ms,
                TargetEdit::LatencyMs,
            ),
            self.number(
                p,
                &errors,
                NumberField {
                    label: "Alert if packet loss is above (%, optional)",
                    help: "Raises an incident when more than this share of pings is lost. Leave blank for no limit.",
                    field: TargetField::LossPct,
                    default: &defaults.loss_pct,
                    unit: "%",
                },
                &v.loss_pct,
                TargetEdit::LossPct,
            ),
        ));
        body = body.push(Section::new("Alerts", alerting).view(p));

        modal::body(p, body)
    }

    fn number<'a>(
        &'a self,
        p: Palette,
        errors: &FieldErrors<TargetField>,
        spec: NumberField<'_>,
        value: &'a str,
        on_input: fn(String) -> TargetEdit,
    ) -> Element<'a, TargetEdit> {
        with_error(
            p,
            column![
                field(
                    p,
                    spec.label,
                    Some(spec.help),
                    input(p, "", value, on_input)
                ),
                muted_text(p, spec.default_note()),
            ]
            .spacing(4),
            self.shown(errors, spec.field),
        )
    }

    fn check_section<'a>(&'a self, p: Palette) -> Element<'a, TargetEdit> {
        let check = &self.form.draft().check;
        let errors = check.validate();
        let mut section = column![].spacing(10);

        if check.kind == CheckKindId::Http {
            let placeholder = if check.stored_url.is_some() {
                "Leave blank to keep the saved address"
            } else {
                "https://example.com/health"
            };
            let mut url = column![field(
                p,
                "Address",
                None,
                input(p, placeholder, &check.url, TargetEdit::CheckUrl)
            )]
            .spacing(4);
            if let Some(stored) = &check.stored_url {
                let shown = if stored.is_empty() {
                    "set"
                } else {
                    stored.as_str()
                };
                let note = if check.url_set {
                    format!("Using the saved address ({shown}). Type a new one to replace it.")
                } else {
                    format!("The new address replaces the saved one ({shown}). Clear the field to keep the saved address.")
                };
                url = url.push(muted_text(p, note));
                url = url.push(muted_text(
                    p,
                    "Passwords and parameters in the address are saved securely and are not shown.",
                ));
            }
            section = section.push(with_error(
                p,
                url,
                self.shown_check(&errors, CheckField::Url),
            ));
            let methods: Vec<MethodChoice> = HTTP_METHODS.into_iter().map(MethodChoice).collect();
            section = section.push(field(
                p,
                "Method",
                None,
                pick_list(
                    methods,
                    Some(MethodChoice(check.method)),
                    TargetEdit::CheckMethod,
                )
                .text_size(13)
                .padding([6, 10])
                .style(p.pick_list())
                .menu_style(p.menu())
                .width(Length::Fill),
            ));
        }
        if check.kind == CheckKindId::Dns {
            let records: Vec<RecordChoice> =
                DNS_RECORD_TYPES.into_iter().map(RecordChoice).collect();
            section = section.push(field(
                p,
                "Record type",
                None,
                pick_list(
                    records,
                    Some(RecordChoice(check.record)),
                    TargetEdit::CheckRecord,
                )
                .text_size(13)
                .padding([6, 10])
                .style(p.pick_list())
                .menu_style(p.menu())
                .width(Length::Fill),
            ));
        }
        if check.kind.needs_port() {
            let hint = if check.kind == CheckKindId::Tls {
                "443"
            } else {
                "5432"
            };
            section = section.push(with_error(
                p,
                field(
                    p,
                    "Port",
                    None,
                    input(p, hint, &check.port, TargetEdit::CheckPort),
                ),
                self.shown_check(&errors, CheckField::Port),
            ));
        }

        let editor = text_editor(&self.conditions)
            .on_action(TargetEdit::Conditions)
            .size(13)
            .padding([6, 10])
            .height(Length::Fixed(96.0))
            .style(editor_style(p));
        section = section.push(with_error(
            p,
            column![
                caption(
                    p,
                    "Conditions",
                    Some("One condition per line, up to 16. Example: [STATUS] == 200"),
                ),
                editor,
                muted_text(
                    p,
                    format!("Available: {}", check.kind.placeholders().join(" "))
                ),
            ]
            .spacing(4),
            self.shown_check(&errors, CheckField::Conditions),
        ));
        section = section.push(switch(
            p,
            "Allow addresses inside my network (192.168.x.x, 10.x.x.x and similar)",
            check.allow_private_networks,
            TargetEdit::AllowPrivateNetworks,
        ));
        section = section.push(muted_text(
            p,
            "Checks run from the Arcane Uplink service, which has wider network access. Only allow this for addresses you trust.",
        ));
        if check.kind == CheckKindId::Http {
            section = section.push(switch(
                p,
                "Allow unencrypted http:// addresses",
                check.allow_plaintext_http,
                TargetEdit::AllowPlaintextHttp,
            ));
            section = section.push(muted_text(
                p,
                "Unencrypted addresses can be read by anyone on the network path. Default: off.",
            ));
        }
        Section::new(check.kind.label(), section).view(p)
    }

    /// Enabled switch, check type and, for a plain probe, protocol and port. The dialog keeps
    /// this bar fixed under the title.
    pub fn top_bar<'a>(
        &'a self,
        p: Palette,
        modes: Option<&ProbeModes>,
    ) -> Element<'a, TargetEdit> {
        let v = self.form.draft();
        let errors = v.validate(modes);
        let kinds = pick_list(CheckKindId::ALL, Some(v.check.kind), TargetEdit::CheckKind)
            .text_size(13)
            .padding([6, 10])
            .style(p.pick_list())
            .menu_style(p.menu())
            .width(Length::Fill);
        let mut bar = row![
            switch(p, ENABLED_LABEL, v.enabled, TargetEdit::Enabled),
            field(p, "Check type", None, kinds),
        ]
        .spacing(16)
        .align_y(Alignment::End);

        if v.check.kind.uses_probe_fields() {
            let choices: Vec<ProtocolChoice> = ProtocolKind::ALL
                .into_iter()
                .map(|kind| ProtocolChoice {
                    kind,
                    available: kind.is_available(modes),
                })
                .collect();
            let selected = choices.iter().copied().find(|c| c.kind == v.protocol);
            let protocol = pick_list(choices, selected, TargetEdit::Protocol)
                .text_size(13)
                .padding([6, 10])
                .style(p.pick_list())
                .menu_style(p.menu())
                .width(Length::Fill);
            bar = bar.push(with_error(
                p,
                field(p, "Protocol", None, protocol),
                self.shown(&errors, TargetField::Protocol),
            ));
            if v.protocol != ProtocolKind::Icmp {
                bar = bar.push(with_error(
                    p,
                    field(p, "Port", None, input(p, "443", &v.port, TargetEdit::Port)),
                    self.shown(&errors, TargetField::Port),
                ));
            }
        }
        bar.into()
    }

    pub fn footer<'a, M: Clone + 'a>(
        &self,
        p: Palette,
        message: Option<String>,
        save: M,
        cancel: M,
    ) -> Element<'a, M> {
        let label = if self.form.is_saving() {
            "Saving..."
        } else {
            "Save"
        };
        let summary: Element<'a, M> = match message {
            Some(message) => container(error_text(p, message)).width(Length::Fill).into(),
            None => iced::widget::space().width(Length::Fill).into(),
        };
        row![
            summary,
            action_button(
                p,
                "Cancel",
                ButtonKind::Ghost,
                (!self.form.is_saving()).then_some(cancel)
            ),
            action_button(
                p,
                label,
                ButtonKind::Primary,
                (!self.form.is_saving()).then_some(save)
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
    }
}

fn with_error<'a>(
    p: Palette,
    content: impl Into<Element<'a, TargetEdit>>,
    error: Option<String>,
) -> Element<'a, TargetEdit> {
    column![content.into(), error_slot(p, error)]
        .width(Length::Fill)
        .into()
}

fn pair<'a>(a: Element<'a, TargetEdit>, b: Element<'a, TargetEdit>) -> Element<'a, TargetEdit> {
    row![a, b].spacing(12).into()
}

/// Lays fields out two to a row; a last odd field gets an empty cell so widths stay equal.
fn pairs<'a>(fields: Vec<Element<'a, TargetEdit>>) -> Element<'a, TargetEdit> {
    let mut rows = column![].spacing(12);
    let mut fields = fields.into_iter();
    while let Some(first) = fields.next() {
        let second = fields
            .next()
            .unwrap_or_else(|| iced::widget::space().width(Length::Fill).into());
        rows = rows.push(pair(first, second));
    }
    rows.into()
}

fn editor_style(p: Palette) -> impl Fn(&Theme, text_editor::Status) -> text_editor::Style {
    move |_, status| {
        let edge = match status {
            text_editor::Status::Active => with_alpha(p.accent, 0.4),
            text_editor::Status::Hovered => with_alpha(p.accent, 0.75),
            text_editor::Status::Focused { .. } => p.focus_ring,
            text_editor::Status::Disabled => with_alpha(p.text_secondary, 0.3),
        };
        text_editor::Style {
            background: Background::Color(p.base),
            border: Border {
                color: edge,
                width: 1.0,
                radius: 6.0.into(),
            },
            placeholder: with_alpha(p.text_secondary, 0.7),
            value: p.text,
            selection: with_alpha(p.accent, 0.4),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_show_only_for_edited_fields_until_a_save_is_attempted() {
        let mut editor = TargetEditor::blank();
        let errors = editor.form.draft().validate(None);
        assert!(errors.get(TargetField::Name).is_some());
        assert!(editor.shown(&errors, TargetField::Name).is_none());

        editor.apply(TargetEdit::Host("bad host!".into()));
        let errors = editor.form.draft().validate(None);
        assert!(editor.shown(&errors, TargetField::Host).is_some());

        assert!(editor.submit(None, 0).is_none());
        assert!(!editor.is_saving());
        assert!(editor.shown(&errors, TargetField::Name).is_some());
    }

    #[test]
    fn the_footer_message_appears_only_after_a_refused_save() {
        let mut editor = TargetEditor::blank();
        assert_eq!(editor.footer_message(None, 0), None);
        assert!(editor.submit(None, 0).is_none());
        assert_eq!(
            editor.footer_message(None, 0).as_deref(),
            Some("Fix the highlighted fields to save")
        );
    }

    #[test]
    fn the_footer_message_reports_the_capacity_limit() {
        let mut editor = TargetEditor::blank();
        editor.apply(TargetEdit::Name("a".into()));
        editor.apply(TargetEdit::Host("example.com".into()));
        let cap = ProbeBounds::DEFAULT.max_targets;
        assert!(editor.submit(None, cap).is_none());
        assert_eq!(editor.footer_message(None, cap), editor.capacity_error(cap));
        assert!(editor.footer_message(None, cap).is_some());
    }

    #[test]
    fn an_error_does_not_change_the_shape_around_the_control() {
        let p = Palette::default();
        let shape = |error: Option<String>| {
            let wrapped = with_error(
                p,
                field(p, "Host", None, input(p, "", "", TargetEdit::Host)),
                error,
            );
            let children = wrapped.as_widget().children().len();
            let field_children = wrapped.as_widget().children()[0].children.len();
            (children, field_children)
        };
        assert_eq!(shape(None), shape(Some("Enter a host".into())));
    }

    #[test]
    fn the_editor_dialog_builds_at_small_and_large_windows() {
        use crate::kit::modal::{Modal, ModalSize};

        let p = Palette::default();
        for kind in CheckKindId::ALL {
            let mut editor = TargetEditor::blank();
            editor.apply(TargetEdit::CheckKind(kind));
            for width in [600.0, 1600.0] {
                let body = editor.view(p, None, Some("ICMP only"));
                let dialog = Modal::new(iced::widget::space(), body, TargetEdit::Enabled(false))
                    .size(ModalSize::Wide)
                    .window_width(width)
                    .anchored(true)
                    .top_bar(editor.top_bar(p, None))
                    .view(p);
                assert!(!dialog.as_widget().children().is_empty());
            }
        }
    }

    #[test]
    fn the_top_bar_offers_the_protocol_only_for_a_plain_probe() {
        let p = Palette::default();
        let cells = |kind| {
            let mut editor = TargetEditor::blank();
            editor.apply(TargetEdit::CheckKind(kind));
            let bar = editor.top_bar(p, None);
            let count = bar.as_widget().children().len();
            count
        };
        let plain = cells(CheckKindId::None);
        for kind in CheckKindId::ALL
            .into_iter()
            .filter(|k| *k != CheckKindId::None)
        {
            assert_eq!(cells(kind), plain - 1, "{kind:?}");
        }
    }

    #[test]
    fn the_enabled_switch_is_labelled_enabled_and_toggles_the_draft() {
        assert_eq!(ENABLED_LABEL, "Enabled");
        let mut editor = TargetEditor::blank();
        assert!(editor.form.draft().enabled);
        editor.apply(TargetEdit::Enabled(false));
        assert!(!editor.form.draft().enabled);
    }

    #[test]
    fn a_valid_form_submits_once() {
        let mut editor = TargetEditor::blank();
        editor.apply(TargetEdit::Name("Cloudflare".into()));
        editor.apply(TargetEdit::Host("1.1.1.1".into()));
        let target = editor.submit(None, 0).expect("valid");
        assert_eq!(target.host, "1.1.1.1");
        assert!(editor.is_saving());
        assert!(editor.submit(None, 0).is_none(), "no double submit");
    }

    #[test]
    fn a_new_target_is_refused_at_the_cap_but_an_edit_is_not() {
        let mut editor = TargetEditor::blank();
        editor.apply(TargetEdit::Name("a".into()));
        editor.apply(TargetEdit::Host("a.example".into()));
        let cap = ProbeBounds::DEFAULT.max_targets;
        assert!(editor.submit(None, cap).is_none());

        let existing = editor.form.draft().to_target();
        let mut edit = TargetEditor::edit(&existing);
        assert!(edit.submit(None, cap).is_some());
    }

    #[test]
    fn choosing_a_check_kind_seeds_the_conditions_editor() {
        let mut editor = TargetEditor::blank();
        editor.apply(TargetEdit::CheckKind(CheckKindId::TcpPort));
        assert_eq!(editor.conditions.text(), "[CONNECTED] == true");
        assert_eq!(editor.form.draft().check.conditions, "[CONNECTED] == true");
    }
}
