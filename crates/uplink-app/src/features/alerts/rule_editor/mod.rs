//! Rule editor: draft state and edits.

use std::fmt;

use uplink_proto::alerts::{Comparison, ExclusionField, Rule, RuleKind, Severity};
use uplink_proto::installs::{InstallChangeKind, PackageSourceKind};
use uplink_proto::network::ActivityKind;
use uplink_proto::reachability::ReachabilityEventKind;

use super::client::Failure;
use super::format::new_id;
use super::options::{series_label, Lookups, PickOption};
use super::rule_kinds::{
    default_exclusion_pattern, default_rule_kind, ms_from_seconds_text, seconds_from_ms, toggle,
    RuleKindTag, INSTALL_EXCLUSION_FIELDS, NETWORK_EXCLUSION_FIELDS,
};
use super::rule_validation::{
    validate_rule, RuleValidationErrors, COOLDOWN_INVALID, DURATION_INVALID,
};
use crate::kit::combobox::{ComboboxMessage, ComboboxState};
use crate::kit::form_draft::FormDraft;

const DEFAULT_COOLDOWN_SECS: u64 = 300;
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
    form: FormDraft<Rule, Failure>,
    is_new: bool,
    cooldown_text: String,
    threshold_text: String,
    hysteresis_text: String,
    for_seconds_text: String,
    input_errors: RuleValidationErrors,
    series_picker: ComboboxState<PickOption>,
    target_picker: ComboboxState<PickOption>,
    app_picker: ComboboxState<PickOption>,
}

impl fmt::Debug for RuleEditor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuleEditor")
            .field("rule", self.form.draft())
            .field("is_new", &self.is_new)
            .finish_non_exhaustive()
    }
}

/// Options for a scope picker: "any", every known entry, and the current value when the agent
/// does not list it, shown as `unlisted_label` since the value is an id.
fn scope_picker(
    any_label: &str,
    unlisted_label: &str,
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
                let unknown = PickOption::new(id, unlisted_label);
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
            form: FormDraft::new(rule),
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
        self.form.draft()
    }

    pub fn is_saving(&self) -> bool {
        self.form.is_saving()
    }

    pub fn is_dirty(&self) -> bool {
        self.form.is_dirty()
    }

    pub fn error(&self) -> Option<&Failure> {
        self.form.error()
    }

    /// Marks the save as in flight and returns the rule to send, or `None` while the draft is
    /// invalid.
    pub fn begin_save(&mut self) -> Option<Rule> {
        let rule = self.to_rule()?;
        self.form.begin_save();
        Some(rule)
    }

    pub fn on_save_failed(&mut self, failure: Failure) {
        self.form.on_failed(failure);
    }

    fn reset_kind_texts(&mut self) {
        if let RuleKind::MetricThreshold {
            threshold,
            hysteresis,
            for_ms,
            ..
        } = &self.form.draft().kind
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
                    let label = series_label(current).unwrap_or_else(|| current.to_owned());
                    let unknown = PickOption::new(current, label);
                    options.push(unknown.clone());
                    unknown
                })
        });
        ComboboxState::with_selection(options, selected).allow_custom_value(true)
    }

    fn current_series(&self) -> &str {
        match &self.form.draft().kind {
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
        let target = match &self.form.draft().kind {
            RuleKind::Reachability { target_id, .. } => target_id.clone(),
            _ => None,
        };
        let app = match &self.form.draft().kind {
            RuleKind::NetworkActivity {
                app_identity_id, ..
            } => app_identity_id.clone(),
            _ => None,
        };
        self.target_picker = scope_picker(
            "Any target",
            "The selected target",
            lookups.targets.as_ref(),
            target.as_deref(),
        );
        self.app_picker = scope_picker(
            "Any app",
            "The selected app",
            lookups.apps.as_ref(),
            app.as_deref(),
        );
    }

    /// Validation of the draft, including the typed numbers that did not parse.
    pub fn errors(&self) -> RuleValidationErrors {
        let mut errors = validate_rule(self.form.draft());
        errors.cooldown_secs = self.input_errors.cooldown_secs;
        errors.for_ms = self.input_errors.for_ms;
        errors
    }

    /// The rule to save, or `None` while the draft is invalid.
    pub fn to_rule(&self) -> Option<Rule> {
        self.errors().is_empty().then(|| self.form.draft().clone())
    }

    pub fn apply(&mut self, edit: RuleEdit, lookups: &Lookups) {
        match edit {
            RuleEdit::Name(name) => self.form.draft_mut().name = name,
            RuleEdit::Enabled(enabled) => self.form.draft_mut().enabled = enabled,
            RuleEdit::Severity(severity) => self.form.draft_mut().severity = severity,
            RuleEdit::Cooldown(value) => {
                match value.trim().parse::<u64>() {
                    Ok(seconds) => {
                        self.form.draft_mut().cooldown_secs = seconds;
                        self.input_errors.cooldown_secs = None;
                    }
                    Err(_) => self.input_errors.cooldown_secs = Some(COOLDOWN_INVALID),
                }
                self.cooldown_text = value;
            }
            RuleEdit::Kind(tag) => {
                if RuleKindTag::of(&self.form.draft_mut().kind) != tag {
                    self.form.draft_mut().kind = default_rule_kind(tag);
                    self.reset_kind_texts();
                    self.sync_lookups(lookups);
                }
            }
            RuleEdit::ToggleChannel(id) => toggle(&mut self.form.draft_mut().channels, &id),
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
        change(&mut self.form.draft_mut().kind);
    }

    fn apply_kind_edit(&mut self, edit: RuleEdit) {
        match (&mut self.form.draft_mut().kind, edit) {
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
}

fn exclusions_mut(kind: &mut RuleKind) -> Option<&mut Vec<uplink_proto::alerts::ExclusionPattern>> {
    match kind {
        RuleKind::NetworkActivity { exclude, .. } | RuleKind::InstallChange { exclude, .. } => {
            Some(exclude)
        }
        _ => None,
    }
}

mod view;

#[cfg(test)]
mod tests;
