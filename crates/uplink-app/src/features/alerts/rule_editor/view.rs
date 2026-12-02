//! Rule editor rendering.

use std::fmt;

use iced::widget::{column, container, pick_list, row, scrollable, text};
use iced::{Alignment, Element, Length};
use uplink_proto::alerts::{ChannelView, Comparison, ExclusionField, RuleKind, Severity};
use uplink_proto::installs::PackageSourceKind;

use super::super::channel_form::error_block;
use super::super::field_help;
use super::super::options::Lookups;
use super::super::rule_kinds::{
    kind_name, looks_like_valid_pattern, named_package_sources, package_source_name, Choice,
    RuleKindTag, ACTIVITY_KINDS, COMPARISONS, INSTALL_CHANGE_KINDS, INSTALL_EXCLUSION_FIELDS,
    NETWORK_EXCLUSION_FIELDS, REACHABILITY_EVENT_KINDS, SEVERITIES,
};
use super::super::rule_preview::describe_rule;
use super::super::rule_validation::RuleValidationErrors;
use super::super::Message;
use super::{RuleEdit, RuleEditor};
use crate::kit::combobox::Combobox;
use crate::kit::form::{
    action_button, caption, chip, error_text, field, input, muted_text, small_button, switch,
    warning_text,
};
use crate::kit::panel::Panel;
use crate::theme::{ButtonKind, Palette};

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
impl RuleEditor {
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
            input(p, "Rule name", &self.form.draft().name, |v| Message::Rule(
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
                .find(|c| c.value == self.form.draft().severity),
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
                container(switch(p, "Enabled", self.form.draft().enabled, |v| {
                    Message::Rule(RuleEdit::Enabled(v))
                }))
                .padding(iced::Padding::ZERO.top(18)),
                field(p, "Severity", Some(field_help::SEVERITY), severity),
                cooldown,
            ]
            .spacing(20)
            .align_y(Alignment::Start),
        );

        let kind_picker = pick_list(
            RuleKindTag::ALL,
            Some(RuleKindTag::of(&self.form.draft().kind)),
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
            Panel::new(
                text(describe_rule(self.form.draft()))
                    .size(13)
                    .color(p.text),
            )
            .title("Preview")
            .width(Length::Fill)
            .view(p),
        );
        if let Some(error) = self.error() {
            body = body.push(error_block(p, error));
        }
        scrollable(container(body).padding([0, 12]))
            .style(p.scrollable())
            .height(Length::Fixed(460.0))
            .into()
    }

    pub fn footer<'a>(&'a self, p: Palette) -> Element<'a, Message> {
        let label = if self.is_saving() {
            "Saving..."
        } else {
            "Save rule"
        };
        let can_save = !self.is_saving() && self.errors().is_empty();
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
        match &self.form.draft().kind {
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
                    self.form.draft().channels.contains(&view.config.id),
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
