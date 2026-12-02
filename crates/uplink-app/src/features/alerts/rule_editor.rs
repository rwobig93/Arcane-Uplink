//! Rule editor: draft state, edits and rendering.

use std::fmt;

use iced::widget::{column, container, pick_list, row, scrollable, text};
use iced::{Alignment, Element, Length};
use uplink_proto::alerts::{ChannelView, Comparison, ExclusionField, Rule, RuleKind, Severity};
use uplink_proto::installs::{InstallChangeKind, PackageSourceKind};
use uplink_proto::network::ActivityKind;
use uplink_proto::reachability::ReachabilityEventKind;

use super::channel_form::error_block;
use super::field_help;
use super::format::new_id;
use super::options::{Lookups, PickOption};
use super::rule_kinds::{
    default_exclusion_pattern, default_rule_kind, kind_name, looks_like_valid_pattern,
    ms_from_seconds_text, named_package_sources, package_source_name, seconds_from_ms, toggle,
    Choice, RuleKindTag, ACTIVITY_KINDS, COMPARISONS, INSTALL_CHANGE_KINDS,
    INSTALL_EXCLUSION_FIELDS, NETWORK_EXCLUSION_FIELDS, REACHABILITY_EVENT_KINDS, SEVERITIES,
};
use super::rule_preview::describe_rule;
use super::rule_validation::{
    validate_rule, RuleValidationErrors, COOLDOWN_INVALID, DURATION_INVALID,
};
use super::{client::Failure, Message};
use crate::kit::combobox::{Combobox, ComboboxMessage, ComboboxState};
use crate::kit::form::{
    action_button, caption, chip, error_text, field, input, muted_text, small_button, switch,
    warning_text,
};
use crate::kit::panel::Panel;
use crate::theme::{ButtonKind, Palette};

const DEFAULT_COOLDOWN_SECS: u64 = 300;

/// Actions a rule can take. Only notification exists today; the rest are reserved.
const RESERVED_ACTIONS: &[&str] = &[
    "Block app (not yet available)",
    "Kill process (not yet available)",
    "Throttle (not yet available)",
    "Run script (not yet available)",
];

/// A package source choice; `None` means any source.
#[derive(Debug, Clone)]
struct SourceChoice {
    value: Option<PackageSourceKind>,
    label: String,
}

impl SourceChoice {
    fn new(value: Option<PackageSourceKind>) -> Self {
        let label = match &value {
            Some(source) => package_source_name(source),
            None => "Any source".to_owned(),
        };
        Self { value, label }
    }
}

impl fmt::Display for SourceChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

impl PartialEq for SourceChoice {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

#[derive(Debug, Clone)]
pub enum RuleEdit {
    Name(String),
    Enabled(bool),
    Severity(Severity),
    Cooldown(String),
    Kind(RuleKindTag),
    ToggleChannel(String),
    Series(String),
    SeriesPicker(ComboboxMessage<PickOption>),
    Comparison(Comparison),
    Threshold(String),
    Hysteresis(String),
    ForSeconds(String),
    Target(ComboboxMessage<PickOption>),
    App(ComboboxMessage<PickOption>),
    ToggleReachability(ReachabilityEventKind),
    ToggleActivity(ActivityKind),
    ToggleInstall(InstallChangeKind),
    InstallSource(Option<PackageSourceKind>),
    AddExclusion,
    RemoveExclusion(usize),
    ExclusionField(usize, ExclusionField),
    ExclusionPattern(usize, String),
}

pub struct RuleEditor {
    rule: Rule,
    is_new: bool,
    cooldown_text: String,
    threshold_text: String,
    hysteresis_text: String,
    for_seconds_text: String,
    input_errors: RuleValidationErrors,
    series_picker: ComboboxState<PickOption>,
    target_picker: ComboboxState<PickOption>,
    app_picker: ComboboxState<PickOption>,
    pub saving: bool,
    pub error: Option<Failure>,
}

impl fmt::Debug for RuleEditor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuleEditor")
            .field("rule", &self.rule)
            .field("is_new", &self.is_new)
            .finish_non_exhaustive()
    }
}

/// Options for a scope picker: "any", every known entry, and the current value when the agent
/// does not list it, so a stored selection still displays.
fn scope_picker(
    any_label: &str,
    known: Option<&Vec<PickOption>>,
    current: Option<&str>,
) -> ComboboxState<PickOption> {
    let any = PickOption::new("", any_label);
    let mut options = vec![any.clone()];
    options.extend(known.cloned().unwrap_or_default());
    let selected = match current.filter(|id| !id.is_empty()) {
        None => any,
        Some(id) => match options.iter().find(|option| option.value == id) {
            Some(found) => found.clone(),
            None => {
                let unknown = PickOption::new(id, id);
                options.push(unknown.clone());
                unknown
            }
        },
    };
    ComboboxState::with_selection(options, Some(selected)).allow_custom_value(true)
}

/// Turns a committed custom value into a pick of an unlisted option; other messages pass through.
fn resolve_custom(
    picker: &ComboboxState<PickOption>,
    message: ComboboxMessage<PickOption>,
) -> ComboboxMessage<PickOption> {
    match picker.custom_value(&message) {
        Some(text) => ComboboxMessage::Selected(PickOption::new(text.clone(), text)),
        None => message,
    }
}

impl RuleEditor {
    pub fn blank(lookups: &Lookups) -> Self {
        let rule = Rule {
            id: new_id("rule"),
            name: String::new(),
            enabled: true,
            severity: Severity::Warning,
            kind: default_rule_kind(RuleKindTag::MetricThreshold),
            channels: Vec::new(),
            cooldown_secs: DEFAULT_COOLDOWN_SECS,
        };
        Self::seed(rule, true, lookups)
    }

    pub fn edit(rule: &Rule, lookups: &Lookups) -> Self {
        Self::seed(rule.clone(), false, lookups)
    }

    fn seed(rule: Rule, is_new: bool, lookups: &Lookups) -> Self {
        let mut editor = Self {
            cooldown_text: rule.cooldown_secs.to_string(),
            threshold_text: String::new(),
            hysteresis_text: String::new(),
            for_seconds_text: String::new(),
            input_errors: RuleValidationErrors::default(),
            series_picker: ComboboxState::new(Vec::new()),
            target_picker: ComboboxState::new(Vec::new()),
            app_picker: ComboboxState::new(Vec::new()),
            saving: false,
            error: None,
            rule,
            is_new,
        };
        editor.reset_kind_texts();
        editor.sync_lookups(lookups);
        editor
    }

    pub fn is_new(&self) -> bool {
        self.is_new
    }

    pub fn rule(&self) -> &Rule {
        &self.rule
    }

    fn reset_kind_texts(&mut self) {
        if let RuleKind::MetricThreshold {
            threshold,
            hysteresis,
            for_ms,
            ..
        } = &self.rule.kind
        {
            self.threshold_text = threshold.to_string();
            self.hysteresis_text = hysteresis.to_string();
            self.for_seconds_text = seconds_from_ms(*for_ms).to_string();
        } else {
            self.threshold_text.clear();
            self.hysteresis_text.clear();
            self.for_seconds_text.clear();
        }
        self.input_errors.for_ms = None;
    }

    /// Picker over `options`, with the current value selected (and listed when the agent does
    /// not report it) so a stored or typed value still displays.
    fn series_picker_for(lookups: &Lookups, current: &str) -> ComboboxState<PickOption> {
        let mut options = lookups.series.clone().unwrap_or_default();
        let current = current.trim();
        let selected = (!current.is_empty()).then(|| {
            options
                .iter()
                .find(|option| option.value == current)
                .cloned()
                .unwrap_or_else(|| {
                    let unknown = PickOption::new(current, current);
                    options.push(unknown.clone());
                    unknown
                })
        });
        ComboboxState::with_selection(options, selected).allow_custom_value(true)
    }

    fn current_series(&self) -> &str {
        match &self.rule.kind {
            RuleKind::MetricThreshold { series, .. } => series,
            _ => "",
        }
    }

    /// Enter pressed in the editor: commits typed text in whichever picker holds some.
    pub fn submit(&mut self, lookups: &Lookups) {
        for edit in [
            RuleEdit::SeriesPicker(ComboboxMessage::Submit),
            RuleEdit::Target(ComboboxMessage::Submit),
            RuleEdit::App(ComboboxMessage::Submit),
        ] {
            self.apply(edit, lookups);
        }
    }

    /// Rebuilds the pickers after the lookup lists change; selections are kept.
    pub fn sync_lookups(&mut self, lookups: &Lookups) {
        let series = self.current_series().to_owned();
        self.series_picker = Self::series_picker_for(lookups, &series);
        let target = match &self.rule.kind {
            RuleKind::Reachability { target_id, .. } => target_id.clone(),
            _ => None,
        };
        let app = match &self.rule.kind {
            RuleKind::NetworkActivity {
                app_identity_id, ..
            } => app_identity_id.clone(),
            _ => None,
        };
        self.target_picker =
            scope_picker("Any target", lookups.targets.as_ref(), target.as_deref());
        self.app_picker = scope_picker("Any app", lookups.apps.as_ref(), app.as_deref());
    }

    /// Validation of the draft, including the typed numbers that did not parse.
    pub fn errors(&self) -> RuleValidationErrors {
        let mut errors = validate_rule(&self.rule);
        errors.cooldown_secs = self.input_errors.cooldown_secs;
        errors.for_ms = self.input_errors.for_ms;
        errors
    }

    /// The rule to save, or `None` while the draft is invalid.
    pub fn to_rule(&self) -> Option<Rule> {
        self.errors().is_empty().then(|| self.rule.clone())
    }

    pub fn apply(&mut self, edit: RuleEdit, lookups: &Lookups) {
        match edit {
            RuleEdit::Name(name) => self.rule.name = name,
            RuleEdit::Enabled(enabled) => self.rule.enabled = enabled,
            RuleEdit::Severity(severity) => self.rule.severity = severity,
            RuleEdit::Cooldown(value) => {
                match value.trim().parse::<u64>() {
                    Ok(seconds) => {
                        self.rule.cooldown_secs = seconds;
                        self.input_errors.cooldown_secs = None;
                    }
                    Err(_) => self.input_errors.cooldown_secs = Some(COOLDOWN_INVALID),
                }
                self.cooldown_text = value;
            }
            RuleEdit::Kind(tag) => {
                if RuleKindTag::of(&self.rule.kind) != tag {
                    self.rule.kind = default_rule_kind(tag);
                    self.reset_kind_texts();
                    self.sync_lookups(lookups);
                }
            }
            RuleEdit::ToggleChannel(id) => toggle(&mut self.rule.channels, &id),
            RuleEdit::Series(value) => {
                self.apply_kind_edit(RuleEdit::Series(value));
                let series = self.current_series().to_owned();
                self.series_picker = Self::series_picker_for(lookups, &series);
            }
            RuleEdit::SeriesPicker(message) => {
                let message = resolve_custom(&self.series_picker, message);
                if let ComboboxMessage::Selected(option) = &message {
                    self.apply_kind(|kind| {
                        if let RuleKind::MetricThreshold { series, .. } = kind {
                            series.clone_from(&option.value);
                        }
                    });
                }
                self.series_picker.update(message);
            }
            RuleEdit::Target(message) => {
                let message = resolve_custom(&self.target_picker, message);
                if let ComboboxMessage::Selected(option) = &message {
                    let value = Some(option.value.clone()).filter(|id| !id.is_empty());
                    self.apply_kind(|kind| {
                        if let RuleKind::Reachability { target_id, .. } = kind {
                            *target_id = value;
                        }
                    });
                }
                self.target_picker.update(message);
            }
            RuleEdit::App(message) => {
                let message = resolve_custom(&self.app_picker, message);
                if let ComboboxMessage::Selected(option) = &message {
                    let value = Some(option.value.clone()).filter(|id| !id.is_empty());
                    self.apply_kind(|kind| {
                        if let RuleKind::NetworkActivity {
                            app_identity_id, ..
                        } = kind
                        {
                            *app_identity_id = value;
                        }
                    });
                }
                self.app_picker.update(message);
            }
            RuleEdit::Threshold(value) => {
                let parsed = value.trim().parse::<f64>().unwrap_or(f64::NAN);
                self.apply_kind(|kind| {
                    if let RuleKind::MetricThreshold { threshold, .. } = kind {
                        *threshold = parsed;
                    }
                });
                self.threshold_text = value;
            }
            RuleEdit::Hysteresis(value) => {
                let parsed = value.trim().parse::<f64>().unwrap_or(f64::NAN);
                self.apply_kind(|kind| {
                    if let RuleKind::MetricThreshold { hysteresis, .. } = kind {
                        *hysteresis = parsed;
                    }
                });
                self.hysteresis_text = value;
            }
            RuleEdit::ForSeconds(value) => {
                match ms_from_seconds_text(&value) {
                    Some(ms) => {
                        self.apply_kind(|kind| {
                            if let RuleKind::MetricThreshold { for_ms, .. } = kind {
                                *for_ms = ms;
                            }
                        });
                        self.input_errors.for_ms = None;
                    }
                    None => self.input_errors.for_ms = Some(DURATION_INVALID),
                }
                self.for_seconds_text = value;
            }
            other => self.apply_kind_edit(other),
        }
    }

    fn apply_kind(&mut self, change: impl FnOnce(&mut RuleKind)) {
        change(&mut self.rule.kind);
    }

    fn apply_kind_edit(&mut self, edit: RuleEdit) {
        match (&mut self.rule.kind, edit) {
            (RuleKind::MetricThreshold { series, .. }, RuleEdit::Series(value)) => *series = value,
            (RuleKind::MetricThreshold { comparison, .. }, RuleEdit::Comparison(value)) => {
                *comparison = value;
            }
            (RuleKind::Reachability { kinds, .. }, RuleEdit::ToggleReachability(kind)) => {
                toggle(kinds, &kind);
            }
            (RuleKind::NetworkActivity { kinds, .. }, RuleEdit::ToggleActivity(kind)) => {
                toggle(kinds, &kind);
            }
            (RuleKind::InstallChange { kinds, .. }, RuleEdit::ToggleInstall(kind)) => {
                toggle(kinds, &kind);
            }
            (RuleKind::InstallChange { source, .. }, RuleEdit::InstallSource(value)) => {
                *source = value;
            }
            (kind, RuleEdit::AddExclusion) => match kind {
                RuleKind::NetworkActivity { exclude, .. } => {
                    exclude.push(default_exclusion_pattern(NETWORK_EXCLUSION_FIELDS));
                }
                RuleKind::InstallChange { exclude, .. } => {
                    exclude.push(default_exclusion_pattern(INSTALL_EXCLUSION_FIELDS));
                }
                _ => {}
            },
            (kind, RuleEdit::RemoveExclusion(index)) => {
                if let Some(exclude) = exclusions_mut(kind) {
                    if index < exclude.len() {
                        exclude.remove(index);
                    }
                }
            }
            (kind, RuleEdit::ExclusionField(index, field)) => {
                if let Some(row) = exclusions_mut(kind).and_then(|e| e.get_mut(index)) {
                    row.field = field;
                }
            }
            (kind, RuleEdit::ExclusionPattern(index, pattern)) => {
                if let Some(row) = exclusions_mut(kind).and_then(|e| e.get_mut(index)) {
                    row.pattern = pattern;
                }
            }
            _ => {}
        }
    }

    pub fn view<'a>(
        &'a self,
        p: Palette,
        lookups: &'a Lookups,
        channels: &'a [ChannelView],
    ) -> Element<'a, Message> {
        let errors = self.errors();
        let mut body = column![].spacing(12);

        let mut name = column![field(
            p,
            "Name",
            Some(field_help::NAME),
            input(p, "Rule name", &self.rule.name, |v| Message::Rule(
                RuleEdit::Name(v)
            ))
        )]
        .spacing(2);
        if let Some(message) = errors.name {
            name = name.push(error_text(p, message));
        }
        body = body.push(name);

        let severity = pick_list(
            SEVERITIES,
            SEVERITIES
                .iter()
                .copied()
                .find(|c| c.value == self.rule.severity),
            |c: Choice<Severity>| Message::Rule(RuleEdit::Severity(c.value)),
        )
        .text_size(13)
        .padding([6, 10])
        .style(p.pick_list())
        .menu_style(p.menu());
        let mut cooldown = column![field(
            p,
            "Cooldown (seconds)",
            Some(field_help::COOLDOWN),
            input(p, "300", &self.cooldown_text, |v| Message::Rule(
                RuleEdit::Cooldown(v)
            ))
        )]
        .spacing(2);
        if let Some(message) = errors.cooldown_secs {
            cooldown = cooldown.push(error_text(p, message));
        }
        body = body.push(
            row![
                container(switch(p, "Enabled", self.rule.enabled, |v| Message::Rule(
                    RuleEdit::Enabled(v)
                )))
                .padding(iced::Padding::ZERO.top(18)),
                field(p, "Severity", Some(field_help::SEVERITY), severity),
                cooldown,
            ]
            .spacing(20)
            .align_y(Alignment::Start),
        );

        let kind_picker = pick_list(
            RuleKindTag::ALL,
            Some(RuleKindTag::of(&self.rule.kind)),
            |tag: RuleKindTag| Message::Rule(RuleEdit::Kind(tag)),
        )
        .text_size(13)
        .padding([6, 10])
        .style(p.pick_list())
        .menu_style(p.menu());
        body = body.push(field(
            p,
            "Rule kind",
            Some(field_help::RULE_KIND),
            kind_picker,
        ));

        body = body.push(self.kind_fields(p, lookups, &errors));
        body = body.push(self.actions_list(p, channels));
        if let Some(message) = errors.channels {
            body = body.push(error_text(p, message));
        }
        body = body.push(
            Panel::new(text(describe_rule(&self.rule)).size(13).color(p.text))
                .title("Preview")
                .width(Length::Fill)
                .view(p),
        );
        if let Some(error) = &self.error {
            body = body.push(error_block(p, error));
        }
        scrollable(container(body).padding([0, 12]))
            .style(p.scrollable())
            .height(Length::Fixed(460.0))
            .into()
    }

    pub fn footer<'a>(&'a self, p: Palette) -> Element<'a, Message> {
        let label = if self.saving {
            "Saving..."
        } else {
            "Save rule"
        };
        let can_save = !self.saving && self.errors().is_empty();
        row![
            crate::kit::form::spacer(),
            action_button(
                p,
                "Cancel",
                ButtonKind::Ghost,
                Some(Message::CloseRuleEditor)
            ),
            action_button(
                p,
                label,
                ButtonKind::Primary,
                can_save.then_some(Message::SaveRule)
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
    }

    fn kind_fields<'a>(
        &'a self,
        p: Palette,
        lookups: &'a Lookups,
        errors: &RuleValidationErrors,
    ) -> Element<'a, Message> {
        let mut fields = column![].spacing(12);
        match &self.rule.kind {
            RuleKind::MetricThreshold {
                series, comparison, ..
            } => {
                let mut series_field = column![
                    caption(p, "Metric series", Some(field_help::SERIES)),
                    Combobox::new(
                        &self.series_picker,
                        "Search or type a series, e.g. resources.cpu.total_pct"
                    )
                    .view(p)
                    .map(|m| Message::Rule(RuleEdit::SeriesPicker(m))),
                ]
                .spacing(4);
                if lookups.series_not_reporting(series) {
                    series_field = series_field.push(warning_text(
                        p,
                        format!(
                            "The series \"{}\" is not currently reporting - entering it is still \
                             allowed.",
                            series.trim()
                        ),
                    ));
                }
                if let Some(message) = errors.series {
                    series_field = series_field.push(error_text(p, message));
                }
                fields = fields.push(series_field);

                let comparison_picker = pick_list(
                    COMPARISONS,
                    COMPARISONS.iter().copied().find(|c| c.value == *comparison),
                    |c: Choice<Comparison>| Message::Rule(RuleEdit::Comparison(c.value)),
                )
                .text_size(13)
                .padding([6, 10])
                .style(p.pick_list())
                .menu_style(p.menu());
                fields = fields.push(
                    row![
                        field(
                            p,
                            "Comparison",
                            Some(field_help::COMPARISON),
                            comparison_picker
                        ),
                        self.number_field(
                            p,
                            "Threshold",
                            field_help::THRESHOLD,
                            &self.threshold_text,
                            |v| Message::Rule(RuleEdit::Threshold(v)),
                            errors.threshold,
                        ),
                    ]
                    .spacing(20),
                );
                fields = fields.push(
                    row![
                        self.number_field(
                            p,
                            "Hysteresis",
                            field_help::HYSTERESIS,
                            &self.hysteresis_text,
                            |v| Message::Rule(RuleEdit::Hysteresis(v)),
                            errors.hysteresis,
                        ),
                        self.number_field(
                            p,
                            "For (seconds)",
                            field_help::FOR_SECONDS,
                            &self.for_seconds_text,
                            |v| Message::Rule(RuleEdit::ForSeconds(v)),
                            errors.for_ms,
                        ),
                    ]
                    .spacing(20),
                );
            }
            RuleKind::Reachability { target_id, kinds } => {
                let mut target = column![field(
                    p,
                    "Target",
                    None,
                    Combobox::new(&self.target_picker, "Any target")
                        .view(p)
                        .map(|m| Message::Rule(RuleEdit::Target(m)))
                )]
                .spacing(4);
                if lookups.target_not_configured(target_id.as_deref().unwrap_or_default()) {
                    target = target.push(warning_text(
                        p,
                        format!(
                            "The target \"{}\" is not currently configured - keeping it is still \
                             allowed.",
                            target_id.as_deref().unwrap_or_default()
                        ),
                    ));
                }
                fields = fields.push(target);
                fields = fields.push(
                    self.kind_chips(
                        p,
                        "Reachability events",
                        REACHABILITY_EVENT_KINDS
                            .iter()
                            .map(|k| {
                                (
                                    kind_name(k),
                                    kinds.contains(k),
                                    RuleEdit::ToggleReachability(*k),
                                )
                            })
                            .collect(),
                        errors.kinds,
                    ),
                );
            }
            RuleKind::NetworkActivity {
                app_identity_id,
                kinds,
                exclude,
            } => {
                let mut app = column![field(
                    p,
                    "App",
                    None,
                    Combobox::new(&self.app_picker, "Any app")
                        .view(p)
                        .map(|m| Message::Rule(RuleEdit::App(m)))
                )]
                .spacing(4);
                if lookups.app_not_reporting(app_identity_id.as_deref().unwrap_or_default()) {
                    app = app.push(warning_text(
                        p,
                        format!(
                            "The app \"{}\" is not currently reporting - keeping it is still \
                             allowed.",
                            app_identity_id.as_deref().unwrap_or_default()
                        ),
                    ));
                }
                fields = fields.push(app);
                fields = fields.push(
                    self.kind_chips(
                        p,
                        "Network activity events",
                        ACTIVITY_KINDS
                            .iter()
                            .map(|k| {
                                (
                                    kind_name(k),
                                    kinds.contains(k),
                                    RuleEdit::ToggleActivity(*k),
                                )
                            })
                            .collect(),
                        errors.kinds,
                    ),
                );
                fields = fields.push(exclusions_editor(p, exclude, NETWORK_EXCLUSION_FIELDS));
            }
            RuleKind::InstallChange {
                kinds,
                source,
                exclude,
            } => {
                fields = fields.push(field(
                    p,
                    "Source (optional - blank means any source)",
                    None,
                    self.source_picker(p, source),
                ));
                fields = fields.push(
                    self.kind_chips(
                        p,
                        "Install events",
                        INSTALL_CHANGE_KINDS
                            .iter()
                            .map(|k| (kind_name(k), kinds.contains(k), RuleEdit::ToggleInstall(*k)))
                            .collect(),
                        errors.kinds,
                    ),
                );
                fields = fields.push(exclusions_editor(p, exclude, INSTALL_EXCLUSION_FIELDS));
            }
        }
        fields.into()
    }

    fn number_field<'a>(
        &'a self,
        p: Palette,
        label: &'static str,
        help: &'static str,
        value: &str,
        on_input: fn(String) -> Message,
        error: Option<&'static str>,
    ) -> Element<'a, Message> {
        let mut column = column![field(p, label, Some(help), input(p, "0", value, on_input))]
            .spacing(2)
            .width(Length::Fill);
        if let Some(message) = error {
            column = column.push(error_text(p, message));
        }
        column.into()
    }

    fn kind_chips<'a>(
        &'a self,
        p: Palette,
        legend: &'static str,
        entries: Vec<(String, bool, RuleEdit)>,
        error: Option<&'static str>,
    ) -> Element<'a, Message> {
        let chips = entries
            .into_iter()
            .map(|(label, selected, edit)| chip(p, label, selected, Message::Rule(edit)));
        let mut group = column![
            caption(p, legend, None),
            row(chips).spacing(6).wrap().vertical_spacing(6),
        ]
        .spacing(6);
        if let Some(message) = error {
            group = group.push(error_text(p, message));
        }
        group.into()
    }

    fn source_picker<'a>(
        &'a self,
        p: Palette,
        source: &Option<PackageSourceKind>,
    ) -> Element<'a, Message> {
        let mut options = vec![SourceChoice::new(None)];
        options.extend(
            named_package_sources()
                .into_iter()
                .map(|s| SourceChoice::new(Some(s))),
        );
        let current = SourceChoice::new(source.clone());
        if !options.contains(&current) {
            options.push(current.clone());
        }
        pick_list(options, Some(current), |choice: SourceChoice| {
            Message::Rule(RuleEdit::InstallSource(choice.value))
        })
        .text_size(13)
        .padding([6, 10])
        .style(p.pick_list())
        .menu_style(p.menu())
        .into()
    }

    fn actions_list<'a>(&'a self, p: Palette, channels: &'a [ChannelView]) -> Element<'a, Message> {
        let mut notify = column![text("Notify").size(13).color(p.text)].spacing(6);
        if channels.is_empty() {
            notify = notify.push(muted_text(p, "No notification channels configured yet."));
        } else {
            let chips = channels.iter().map(|view| {
                chip(
                    p,
                    view.config.name.clone(),
                    self.rule.channels.contains(&view.config.id),
                    Message::Rule(RuleEdit::ToggleChannel(view.config.id.clone())),
                )
            });
            notify = notify.push(row(chips).spacing(6).wrap().vertical_spacing(6));
        }
        let mut list = column![caption(p, "Actions", Some(field_help::ACTIONS)), notify].spacing(6);
        for label in RESERVED_ACTIONS {
            list = list.push(muted_text(p, *label));
        }
        list.into()
    }
}

fn exclusions_mut(kind: &mut RuleKind) -> Option<&mut Vec<uplink_proto::alerts::ExclusionPattern>> {
    match kind {
        RuleKind::NetworkActivity { exclude, .. } | RuleKind::InstallChange { exclude, .. } => {
            Some(exclude)
        }
        _ => None,
    }
}

/// Repeatable exclusion rows: which field a case-insensitive regular expression tests, and a
/// pattern that suppresses the rule when it matches.
fn exclusions_editor<'a>(
    p: Palette,
    exclude: &'a [uplink_proto::alerts::ExclusionPattern],
    fields: &'static [Choice<ExclusionField>],
) -> Element<'a, Message> {
    let mut group = column![caption(p, "Exclusions", None)].spacing(6);
    for (index, entry) in exclude.iter().enumerate() {
        let field_picker = pick_list(
            fields,
            fields.iter().copied().find(|c| c.value == entry.field),
            move |c: Choice<ExclusionField>| {
                Message::Rule(RuleEdit::ExclusionField(index, c.value))
            },
        )
        .text_size(13)
        .padding([6, 10])
        .style(p.pick_list())
        .menu_style(p.menu());
        let mut line = column![row![
            field_picker,
            input(
                p,
                "Regular expression (case-insensitive)",
                &entry.pattern,
                move |v| Message::Rule(RuleEdit::ExclusionPattern(index, v))
            )
            .width(Length::Fill),
            small_button(
                p,
                "Remove",
                ButtonKind::Ghost,
                Some(Message::Rule(RuleEdit::RemoveExclusion(index)))
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center)]
        .spacing(2);
        if !looks_like_valid_pattern(&entry.pattern) {
            line = line.push(error_text(
                p,
                format!("\"{}\" is not a valid regular expression.", entry.pattern),
            ));
        }
        group = group.push(line);
    }
    group
        .push(small_button(
            p,
            "Add exclusion",
            ButtonKind::Ghost,
            Some(Message::Rule(RuleEdit::AddExclusion)),
        ))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookups() -> Lookups {
        Lookups {
            series: Some(vec![PickOption::new(
                "resources.cpu.total_pct",
                "CPU total",
            )]),
            apps: Some(vec![PickOption::new("app-1", "Chrome")]),
            targets: Some(vec![PickOption::new("t1", "Router")]),
        }
    }

    fn filled(lookups: &Lookups) -> RuleEditor {
        let mut editor = RuleEditor::blank(lookups);
        editor.apply(RuleEdit::Name("CPU hot".into()), lookups);
        editor.apply(RuleEdit::ToggleChannel("desktop".into()), lookups);
        editor.apply(RuleEdit::Series("resources.cpu.total_pct".into()), lookups);
        editor.apply(RuleEdit::Threshold("90".into()), lookups);
        editor.apply(RuleEdit::Hysteresis("5".into()), lookups);
        editor.apply(RuleEdit::ForSeconds("60".into()), lookups);
        editor
    }

    #[test]
    fn a_metric_threshold_rule_is_built_from_typed_values() {
        let lookups = lookups();
        let rule = filled(&lookups).to_rule().expect("valid");
        assert_eq!(rule.name, "CPU hot");
        assert_eq!(rule.channels, vec!["desktop".to_owned()]);
        assert_eq!(rule.cooldown_secs, 300);
        assert_eq!(
            rule.kind,
            RuleKind::MetricThreshold {
                series: "resources.cpu.total_pct".into(),
                comparison: Comparison::Above,
                threshold: 90.0,
                hysteresis: 5.0,
                for_ms: 60_000,
            }
        );
    }

    #[test]
    fn a_blank_draft_cannot_be_saved() {
        let editor = RuleEditor::blank(&Lookups::default());
        let errors = editor.errors();
        assert!(errors.name.is_some() && errors.series.is_some() && errors.channels.is_some());
        assert!(editor.to_rule().is_none());
    }

    #[test]
    fn unparsable_numbers_block_saving_without_losing_the_last_good_value() {
        let lookups = lookups();
        let mut editor = filled(&lookups);
        editor.apply(RuleEdit::Cooldown("-1".into()), &lookups);
        assert!(editor.errors().cooldown_secs.is_some());
        assert!(editor.to_rule().is_none());
        editor.apply(RuleEdit::Cooldown("30".into()), &lookups);
        assert_eq!(editor.to_rule().expect("valid").cooldown_secs, 30);

        editor.apply(RuleEdit::ForSeconds("abc".into()), &lookups);
        assert!(editor.errors().for_ms.is_some());
        editor.apply(RuleEdit::ForSeconds("10".into()), &lookups);
        assert!(editor.errors().for_ms.is_none());

        editor.apply(RuleEdit::Threshold("".into()), &lookups);
        assert!(editor.errors().threshold.is_some());
        editor.apply(RuleEdit::Hysteresis("-2".into()), &lookups);
        assert!(editor.errors().hysteresis.is_some());
    }

    #[test]
    fn switching_kind_starts_that_kind_from_its_defaults() {
        let lookups = lookups();
        let mut editor = filled(&lookups);
        editor.apply(RuleEdit::Kind(RuleKindTag::InstallChange), &lookups);
        assert_eq!(
            editor.rule().kind,
            default_rule_kind(RuleKindTag::InstallChange)
        );
        assert!(editor.errors().kinds.is_some());
        editor.apply(
            RuleEdit::ToggleInstall(InstallChangeKind::Installed),
            &lookups,
        );
        editor.apply(
            RuleEdit::InstallSource(Some(PackageSourceKind::Winget)),
            &lookups,
        );
        assert!(editor.to_rule().is_some());
    }

    #[test]
    fn picking_a_reporting_series_fills_the_series_and_keeps_it_selected() {
        let lookups = lookups();
        let mut editor = RuleEditor::blank(&lookups);
        let option = lookups.series.as_ref().unwrap()[0].clone();
        editor.apply(
            RuleEdit::SeriesPicker(ComboboxMessage::Selected(option.clone())),
            &lookups,
        );
        let RuleKind::MetricThreshold { series, .. } = &editor.rule().kind else {
            panic!("kind changed");
        };
        assert_eq!(series, "resources.cpu.total_pct");
        assert_eq!(editor.series_picker.selected(), Some(&option));
    }

    #[test]
    fn typed_series_text_is_committed_with_enter() {
        let lookups = lookups();
        let mut editor = RuleEditor::blank(&lookups);
        editor.apply(
            RuleEdit::SeriesPicker(ComboboxMessage::Input("custom.series_x".into())),
            &lookups,
        );
        editor.submit(&lookups);
        let RuleKind::MetricThreshold { series, .. } = &editor.rule().kind else {
            panic!("kind changed");
        };
        assert_eq!(series, "custom.series_x");
        assert!(lookups.series_not_reporting(series));
        assert_eq!(
            editor.series_picker.selected().map(|o| o.value.as_str()),
            Some("custom.series_x")
        );
    }

    #[test]
    fn typed_target_and_app_ids_are_accepted() {
        let lookups = lookups();
        let mut editor = RuleEditor::blank(&lookups);
        editor.apply(RuleEdit::Kind(RuleKindTag::Reachability), &lookups);
        editor.apply(
            RuleEdit::Target(ComboboxMessage::Input("t-typed".into())),
            &lookups,
        );
        editor.submit(&lookups);
        let RuleKind::Reachability { target_id, .. } = &editor.rule().kind else {
            panic!("kind changed");
        };
        assert_eq!(target_id.as_deref(), Some("t-typed"));
    }

    #[test]
    fn a_typed_series_that_is_not_listed_only_warns() {
        let lookups = lookups();
        let mut editor = filled(&lookups);
        editor.apply(RuleEdit::Series("resources.cpu.nope".into()), &lookups);
        let RuleKind::MetricThreshold { series, .. } = &editor.rule().kind else {
            panic!("kind changed");
        };
        assert!(lookups.series_not_reporting(series));
        assert!(editor.to_rule().is_some());
    }

    #[test]
    fn scope_pickers_select_and_clear_a_target() {
        let lookups = lookups();
        let mut editor = RuleEditor::blank(&lookups);
        editor.apply(RuleEdit::Kind(RuleKindTag::Reachability), &lookups);
        editor.apply(
            RuleEdit::Target(ComboboxMessage::Selected(PickOption::new("t1", "Router"))),
            &lookups,
        );
        let RuleKind::Reachability { target_id, .. } = &editor.rule().kind else {
            panic!("kind changed");
        };
        assert_eq!(target_id.as_deref(), Some("t1"));
        editor.apply(
            RuleEdit::Target(ComboboxMessage::Selected(PickOption::new("", "Any target"))),
            &lookups,
        );
        let RuleKind::Reachability { target_id, .. } = &editor.rule().kind else {
            panic!("kind changed");
        };
        assert_eq!(target_id, &None);
    }

    #[test]
    fn a_stored_scope_the_agent_does_not_list_still_displays() {
        let lookups = lookups();
        let rule = Rule {
            id: "r".into(),
            name: "n".into(),
            enabled: true,
            severity: Severity::Info,
            kind: RuleKind::Reachability {
                target_id: Some("gone".into()),
                kinds: vec![ReachabilityEventKind::EndpointDown],
            },
            channels: vec!["c".into()],
            cooldown_secs: 0,
        };
        let editor = RuleEditor::edit(&rule, &lookups);
        assert_eq!(
            editor.target_picker.selected().map(|o| o.value.as_str()),
            Some("gone")
        );
        assert!(lookups.target_not_configured("gone"));
        assert!(!editor.is_new());
    }

    #[test]
    fn exclusions_can_be_added_edited_and_removed() {
        let lookups = lookups();
        let mut editor = RuleEditor::blank(&lookups);
        editor.apply(RuleEdit::Kind(RuleKindTag::NetworkActivity), &lookups);
        editor.apply(RuleEdit::AddExclusion, &lookups);
        editor.apply(RuleEdit::ExclusionField(0, ExclusionField::Path), &lookups);
        editor.apply(
            RuleEdit::ExclusionPattern(0, r"^C:\\Windows\\".into()),
            &lookups,
        );
        let RuleKind::NetworkActivity { exclude, .. } = &editor.rule().kind else {
            panic!("kind changed");
        };
        assert_eq!(exclude.len(), 1);
        assert_eq!(exclude[0].field, ExclusionField::Path);
        editor.apply(RuleEdit::RemoveExclusion(0), &lookups);
        let RuleKind::NetworkActivity { exclude, .. } = &editor.rule().kind else {
            panic!("kind changed");
        };
        assert!(exclude.is_empty());
    }

    #[test]
    fn channels_toggle_on_and_off() {
        let lookups = lookups();
        let mut editor = RuleEditor::blank(&lookups);
        editor.apply(RuleEdit::ToggleChannel("a".into()), &lookups);
        editor.apply(RuleEdit::ToggleChannel("b".into()), &lookups);
        editor.apply(RuleEdit::ToggleChannel("a".into()), &lookups);
        assert_eq!(editor.rule().channels, vec!["b".to_owned()]);
    }
}
