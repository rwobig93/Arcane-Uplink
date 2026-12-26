//! Dialog parts for acting on a process, service, file or folder: the confirmation with its
//! consequences and ticks, the lock holder picker, the wait for the system's approval prompt and
//! the progress panel. Pure views: the owner (`entity::flow`) holds the state and the messages.

use std::time::Duration;

use iced::widget::{column, container, row, space, text, Id};
use iced::{Alignment, Element, Length, Task, Theme};
use uplink_proto::actions::{HolderKind, HolderPolicy, JobProgress, LockHolder};

use crate::entity::plan::Approval;
use crate::format::text::truncate_chars;
use crate::format::units::format_size;
use crate::kit::bar::BarState;
use crate::kit::checkbox;
use crate::kit::focus_button::focus_button;
use crate::kit::form;
use crate::kit::modal::{Modal, ModalSize};
use crate::kit::spinner::{Spinner, SpinnerSize};
use crate::motion::MotionClock;
use crate::theme::{ButtonKind, Palette};

/// Focus id of the Cancel button: a confirmation opens with it focused, never the destructive
/// button.
pub const CANCEL_ID: &str = "entity-action-cancel";
/// Focus id of the destructive button.
pub const CONFIRM_ID: &str = "entity-action-confirm";

/// Longest current item shown beside the progress bar.
const CURRENT_ITEM_CHARS: usize = 64;

/// A tick the user must set before the action can go ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckKind {
    /// The action cannot be undone.
    Irreversible,
    /// The safety policy warned about this target.
    Warning,
    /// Also stop the services that depend on this one.
    Dependents,
    /// Delete what is still in use at the next restart.
    AtRestart,
}

/// Which ticks are set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AckState {
    pub irreversible: bool,
    pub warning: bool,
    pub dependents: bool,
    pub at_restart: bool,
}

impl AckState {
    pub fn get(&self, kind: AckKind) -> bool {
        match kind {
            AckKind::Irreversible => self.irreversible,
            AckKind::Warning => self.warning,
            AckKind::Dependents => self.dependents,
            AckKind::AtRestart => self.at_restart,
        }
    }

    pub fn set(&mut self, kind: AckKind, on: bool) {
        match kind {
            AckKind::Irreversible => self.irreversible = on,
            AckKind::Warning => self.warning = on,
            AckKind::Dependents => self.dependents = on,
            AckKind::AtRestart => self.at_restart = on,
        }
    }
}

/// The line that says which prompt the system will show; `None` when it shows none.
pub fn approval_notice(approval: Approval) -> Option<&'static str> {
    match approval {
        Approval::None => None,
        Approval::UacConsent => Some("Windows will ask you to approve this"),
        Approval::UacCredentials => Some(
            "Windows will ask for an administrator's password. The action runs as that administrator",
        ),
        Approval::Polkit => Some("Your system will ask for an administrator password"),
    }
}

/// What the Windows restart fallback of a force delete costs.
pub const RESTART_NOTE: &str = "Items still in use are removed the next time Windows starts. Their space is not freed until then, and a program that opens them during start-up can keep them";

/// The confirmation of one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmDialog {
    pub title: String,
    /// The destructive button, such as "Delete permanently".
    pub verb_label: String,
    /// What will happen, one sentence per line.
    pub lines: Vec<String>,
    /// The policy's warning; needs its own tick.
    pub warning: Option<String>,
    /// Every delete is permanent: the line that says so, with its tick.
    pub irreversible: Option<String>,
    /// A note shown above the buttons, such as a cancelled approval.
    pub info: Option<String>,
    /// Running services that depend on the target, offered with an "Also stop these" tick.
    pub dependents: Vec<String>,
    /// The restart fallback of a force delete is chosen.
    pub at_restart: bool,
    pub approval: Approval,
    /// Why the action cannot run here; the destructive button stays disabled.
    pub unavailable: Option<String>,
    pub acks: AckState,
    pub busy: bool,
}

impl ConfirmDialog {
    pub fn new(title: impl Into<String>, verb_label: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            verb_label: verb_label.into(),
            lines: Vec::new(),
            warning: None,
            irreversible: None,
            info: None,
            dependents: Vec::new(),
            at_restart: false,
            approval: Approval::None,
            unavailable: None,
            acks: AckState::default(),
            busy: false,
        }
    }

    /// The ticks this dialog requires.
    pub fn required(&self) -> Vec<AckKind> {
        let mut required = Vec::new();
        if self.warning.is_some() {
            required.push(AckKind::Warning);
        }
        if self.irreversible.is_some() {
            required.push(AckKind::Irreversible);
        }
        if self.at_restart {
            required.push(AckKind::AtRestart);
        }
        if !self.dependents.is_empty() {
            required.push(AckKind::Dependents);
        }
        required
    }

    pub fn can_confirm(&self) -> bool {
        self.unavailable.is_none()
            && !self.busy
            && self.required().into_iter().all(|kind| self.acks.get(kind))
    }

    /// The approval line, unless the dialog cannot run at all.
    pub fn notice(&self) -> Option<&'static str> {
        self.unavailable
            .is_none()
            .then(|| approval_notice(self.approval))
            .flatten()
    }

    pub fn body<'a, M: Clone + 'a>(
        &self,
        p: Palette,
        on_ack: impl Fn(AckKind, bool) -> M + Clone + 'a,
    ) -> Element<'a, M> {
        let mut body = column![].spacing(10);
        for line in &self.lines {
            body = body.push(text(line.clone()).size(14).color(p.text));
        }
        if let Some(reason) = &self.unavailable {
            body = body.push(callout(p, p.danger, reason));
            return body.into();
        }
        if let Some(warning) = &self.warning {
            body = body.push(callout(p, p.warning, warning));
            body = body.push(tick(
                p,
                "I understand the risk",
                AckKind::Warning,
                &self.acks,
                &on_ack,
            ));
        }
        if !self.dependents.is_empty() {
            body = body.push(
                text(format!(
                    "Running services that depend on it: {}",
                    self.dependents.join(", ")
                ))
                .size(13)
                .color(p.text_secondary),
            );
            body = body.push(tick(
                p,
                "Also stop these",
                AckKind::Dependents,
                &self.acks,
                &on_ack,
            ));
        }
        if self.at_restart {
            body = body.push(text(RESTART_NOTE).size(13).color(p.text_secondary));
            body = body.push(tick(
                p,
                "Remove what is in use at the next restart",
                AckKind::AtRestart,
                &self.acks,
                &on_ack,
            ));
        }
        if let Some(line) = &self.irreversible {
            body = body.push(callout(p, p.danger, line));
            body = body.push(tick(
                p,
                "I understand this can't be undone",
                AckKind::Irreversible,
                &self.acks,
                &on_ack,
            ));
        }
        if let Some(info) = &self.info {
            body = body.push(text(info.clone()).size(13).color(p.accent));
        }
        body.into()
    }

    /// Focuses Cancel; return it from the update that opens the dialog.
    pub fn focus_cancel<M: Send + 'static>() -> Task<M> {
        iced::widget::operation::focus(Id::new(CANCEL_ID))
    }

    /// The dialog over `page`, for a confirmation that asks for no ticks. Escape is delivered
    /// by the owner.
    pub fn over<'a, M: Clone + 'a>(
        &self,
        page: Element<'a, M>,
        p: Palette,
        window_size: Option<iced::Size>,
        on_cancel: M,
        on_confirm: M,
    ) -> Element<'a, M> {
        let unused = on_cancel.clone();
        let body = self.body(p, move |_, _| unused.clone());
        Modal::new(page, body, on_cancel.clone())
            .title(self.title.clone())
            .footer(self.footer(p, on_cancel, on_confirm))
            .size(ModalSize::Narrow)
            .window_size(window_size)
            .view(p)
    }

    /// Cancel first and focused; the destructive button is disabled until every tick is set.
    pub fn footer<'a, M: Clone + 'a>(
        &self,
        p: Palette,
        on_cancel: M,
        on_confirm: M,
    ) -> Element<'a, M> {
        let mut footer = column![].spacing(8);
        if let Some(notice) = self.notice() {
            footer = footer.push(text(notice).size(13).color(p.text_secondary));
        }
        let confirm = self.can_confirm().then_some(on_confirm);
        footer
            .push(
                row![
                    space().width(Length::Fill),
                    focus_button(p, text("Cancel").size(13))
                        .padding([6, 12])
                        .style(p.button(ButtonKind::Ghost))
                        .id(CANCEL_ID)
                        .on_press(on_cancel),
                    focus_button(p, text(self.verb_label.clone()).size(13))
                        .padding([6, 12])
                        .style(p.button(ButtonKind::Danger))
                        .id(CONFIRM_ID)
                        .on_press_maybe(confirm),
                ]
                .spacing(8),
            )
            .into()
    }
}

fn callout<'a, M: 'a>(p: Palette, tone: iced::Color, line: &str) -> Element<'a, M> {
    container(text(line.to_owned()).size(13).color(p.text))
        .padding([8, 12])
        .width(Length::Fill)
        .style(p.tinted(tone))
        .into()
}

fn tick<'a, M: Clone + 'a>(
    p: Palette,
    label: &'static str,
    kind: AckKind,
    acks: &AckState,
    on_ack: &(impl Fn(AckKind, bool) -> M + Clone + 'a),
) -> Element<'a, M> {
    let on_ack = on_ack.clone();
    checkbox::labelled(&p, label, acks.get(kind), move |on| on_ack(kind, on))
}

/// One lock holder the user may choose to end.
#[derive(Debug, Clone, PartialEq)]
pub struct HolderRow {
    pub holder: LockHolder,
    pub selected: bool,
    /// The holder's own warning was acknowledged.
    pub acknowledged: bool,
}

impl HolderRow {
    pub fn denied_reason(&self) -> Option<&str> {
        match &self.holder.policy {
            HolderPolicy::Denied { reason } => Some(reason),
            _ => None,
        }
    }

    pub fn warn_reason(&self) -> Option<&str> {
        match &self.holder.policy {
            HolderPolicy::Warn { reason } => Some(reason),
            _ => None,
        }
    }

    /// Selected and, for a warned holder, acknowledged.
    pub fn will_end(&self) -> bool {
        self.selected && (self.warn_reason().is_none() || self.acknowledged)
    }
}

/// The programs holding the files, with a tick per row.
#[derive(Debug, Clone, PartialEq)]
pub struct HolderPicker {
    pub rows: Vec<HolderRow>,
    /// What the lookup could not see, shown as the service wrote it.
    pub limits: Vec<String>,
    /// "Show programs of other users" is offered.
    pub offer_other_users: bool,
    /// The restart fallback is available and chosen.
    pub restart_offered: bool,
    pub at_restart: bool,
}

pub const NO_HOLDERS: &str = "Nothing has these files open";

impl HolderPicker {
    pub fn new(holders: Vec<LockHolder>, limits: Vec<String>) -> Self {
        Self {
            rows: holders
                .into_iter()
                .map(|holder| HolderRow {
                    holder,
                    selected: false,
                    acknowledged: false,
                })
                .collect(),
            limits,
            offer_other_users: false,
            restart_offered: false,
            at_restart: false,
        }
    }

    /// With nothing holding the files the force delete is a plain delete.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// A denied holder can never be chosen.
    pub fn select(&mut self, index: usize, on: bool) {
        if let Some(row) = self.rows.get_mut(index) {
            row.selected = on && row.denied_reason().is_none();
            if !row.selected {
                row.acknowledged = false;
            }
        }
    }

    pub fn acknowledge(&mut self, index: usize, on: bool) {
        if let Some(row) = self.rows.get_mut(index) {
            row.acknowledged = on && row.selected && row.warn_reason().is_some();
        }
    }

    /// Chosen warned holders must each be acknowledged.
    pub fn can_continue(&self) -> bool {
        self.rows
            .iter()
            .all(|row| !row.selected || row.warn_reason().is_none() || row.acknowledged)
    }

    pub fn chosen(&self) -> Vec<&LockHolder> {
        self.rows
            .iter()
            .filter(|row| row.will_end())
            .map(|row| &row.holder)
            .collect()
    }

    pub fn body<'a, M: Clone + 'a>(
        &self,
        p: Palette,
        on_select: impl Fn(usize, bool) -> M + Clone + 'a,
        on_acknowledge: impl Fn(usize, bool) -> M + Clone + 'a,
        on_restart: impl Fn(bool) -> M + 'a,
    ) -> Element<'a, M> {
        let mut body = column![].spacing(10);
        if self.rows.is_empty() {
            body = body.push(text(NO_HOLDERS).size(14).color(p.text));
        } else {
            body = body.push(
                text("These programs have the items open. Choose the ones to end first")
                    .size(14)
                    .color(p.text),
            );
        }
        for (index, row_data) in self.rows.iter().enumerate() {
            body = body.push(self.row_view(p, index, row_data, &on_select, &on_acknowledge));
        }
        for limit in &self.limits {
            body = body.push(text(limit.clone()).size(12).color(p.text_secondary));
        }
        if self.restart_offered {
            body = body.push(checkbox::labelled(
                &p,
                "Remove what stays in use at the next restart",
                self.at_restart,
                on_restart,
            ));
        }
        body.into()
    }

    fn row_view<'a, M: Clone + 'a>(
        &self,
        p: Palette,
        index: usize,
        data: &HolderRow,
        on_select: &(impl Fn(usize, bool) -> M + Clone + 'a),
        on_acknowledge: &(impl Fn(usize, bool) -> M + Clone + 'a),
    ) -> Element<'a, M> {
        let holder = &data.holder;
        let title = match &holder.user {
            Some(user) => format!("{} ({user})", holder.process.name),
            None => holder.process.name.clone(),
        };
        let mut details = vec![holder_kind_label(holder.kind).to_owned()];
        if !holder.services.is_empty() {
            details.push(format!("Service: {}", holder.services.join(", ")));
        }
        if let Some(first) = holder.paths.first() {
            let more = holder.paths.len() - 1;
            let shown = truncate_chars(first, 70);
            details.push(if more > 0 {
                format!("{shown} and {more} more")
            } else {
                shown.into_owned()
            });
        }
        let check: Element<'a, M> = match data.denied_reason() {
            Some(_) => checkbox::disabled(&p, false, None),
            None => {
                let on_select = on_select.clone();
                checkbox::checkbox(&p, data.selected, move |on| on_select(index, on))
            }
        };
        let mut text_block = column![
            text(title).size(14).color(p.text),
            text(details.join("  |  ")).size(12).color(p.text_secondary),
        ]
        .spacing(2);
        if let Some(reason) = data.denied_reason() {
            text_block = text_block.push(text(reason.to_owned()).size(12).color(p.danger));
        }
        if let Some(reason) = data.warn_reason() {
            text_block = text_block.push(text(reason.to_owned()).size(12).color(p.warning));
            if data.selected {
                let on_acknowledge = on_acknowledge.clone();
                text_block = text_block.push(checkbox::labelled(
                    &p,
                    "I understand the risk of ending this program",
                    data.acknowledged,
                    move |on| on_acknowledge(index, on),
                ));
            }
        }
        container(
            row![check, text_block]
                .spacing(10)
                .align_y(Alignment::Start),
        )
        .padding([6, 8])
        .width(Length::Fill)
        .style(move |_: &Theme| container::Style {
            border: iced::Border {
                color: p.border,
                width: 1.0,
                radius: 8.0.into(),
            },
            ..container::Style::default()
        })
        .into()
    }
}

fn holder_kind_label(kind: HolderKind) -> &'static str {
    match kind {
        HolderKind::OpenFile => "Has a file open",
        HolderKind::MappedImage => "Runs from this location",
        HolderKind::WorkingDirectory => "Uses it as its working folder",
        HolderKind::Other => "Uses it",
    }
}

/// A running job's state for display.
#[derive(Debug)]
pub struct ProgressPanel {
    pub progress: JobProgress,
    pub bar: BarState,
}

impl ProgressPanel {
    pub fn new() -> Self {
        Self {
            progress: JobProgress::default(),
            bar: BarState::new(0.0, crate::kit::chart::Tone::Accent),
        }
    }

    pub fn update(&mut self, progress: JobProgress, clock: &MotionClock) {
        if let Some(fraction) = Self::fraction(&progress) {
            self.bar
                .set(fraction, crate::kit::chart::Tone::Accent, clock);
        }
        self.progress = progress;
    }

    /// Progress 0-1 when the total is known.
    pub fn fraction(progress: &JobProgress) -> Option<f32> {
        progress
            .items_total
            .filter(|total| *total > 0)
            .map(|total| (progress.items_done as f32 / total as f32).clamp(0.0, 1.0))
    }

    /// Whether the panel is animating and needs frames: a determinate bar eases, a spinner turns.
    pub fn is_animating(&self, clock: &MotionClock) -> bool {
        Spinner::is_animating(clock)
    }

    pub fn summary(&self) -> String {
        let progress = &self.progress;
        let mut parts = Vec::new();
        match progress.items_total {
            Some(total) => parts.push(format!("{} of {total} items", progress.items_done)),
            None if progress.items_done > 0 => parts.push(format!("{} items", progress.items_done)),
            None => {}
        }
        if progress.bytes_done > 0 {
            parts.push(format_size(Some(progress.bytes_done)));
        }
        parts.join(", ")
    }

    pub fn body<'a, M: Clone + 'a>(
        &'a self,
        p: Palette,
        clock: &MotionClock,
        elapsed: Duration,
    ) -> Element<'a, M> {
        let indicator: Element<'a, M> = match Self::fraction(&self.progress) {
            Some(_) => self
                .bar
                .view(clock, &p)
                .length(Length::Fill)
                .thickness(8.0)
                .into(),
            None => Spinner::new().size(SpinnerSize::Medium).view(p, clock),
        };
        let mut body = column![indicator].spacing(10);
        let summary = self.summary();
        if !summary.is_empty() {
            body = body.push(text(summary).size(13).color(p.text));
        }
        if let Some(current) = &self.progress.current {
            body = body.push(
                text(truncate_chars(current, CURRENT_ITEM_CHARS).into_owned())
                    .size(12)
                    .color(p.text_secondary),
            );
        }
        body = body.push(
            text(format!("{} s", elapsed.as_secs()))
                .size(12)
                .color(p.text_secondary),
        );
        body.into()
    }

    /// Cancel is disabled once it was asked for.
    pub fn footer<'a, M: Clone + 'a>(
        p: Palette,
        on_cancel: Option<M>,
        cancelling: bool,
    ) -> Element<'a, M> {
        let label = if cancelling { "Cancelling" } else { "Cancel" };
        row![
            space().width(Length::Fill),
            form::action_button(p, label, ButtonKind::Ghost, on_cancel)
        ]
        .into()
    }
}

impl Default for ProgressPanel {
    fn default() -> Self {
        Self::new()
    }
}

pub const AWAITING_APPROVAL: &str = "Waiting for Windows approval";

/// Shown while the system's approval prompt is up; it has no Cancel because Windows owns the
/// prompt.
pub fn awaiting_approval_body<'a, M: 'a>(p: Palette, clock: &MotionClock) -> Element<'a, M> {
    row![
        Spinner::new().view(p, clock),
        text(AWAITING_APPROVAL).size(14).color(p.text)
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .into()
}

#[cfg(test)]
mod tests {
    use uplink_proto::actions::{ProcessStart, ProcessTarget};

    use super::*;

    fn dialog() -> ConfirmDialog {
        let mut dialog = ConfirmDialog::new("Delete a.txt?", "Delete permanently");
        dialog.irreversible = Some(crate::entity::messages::PERMANENT_DELETE_WINDOWS.to_owned());
        dialog
    }

    #[test]
    fn a_confirmation_over_a_page_is_used_by_keyboard_with_cancel_first() {
        use crate::kit::test_screen::Screen;
        use iced::advanced::widget::operation::focusable::focus;
        use iced::keyboard::key::Named;

        let view = || {
            ConfirmDialog::new("Delete rule CPU?", "Delete rule").over(
                space().width(Length::Fill).height(Length::Fill).into(),
                Palette::default(),
                None,
                "cancel",
                "delete",
            )
        };
        let mut screen = Screen::new(800.0, 600.0);
        screen.operate(view(), focus(Id::new(CANCEL_ID)));
        assert_eq!(screen.press(view(), Named::Enter).1, ["cancel"]);
        screen.tab(view(), false);
        assert_eq!(screen.press(view(), Named::Enter).1, ["delete"]);
    }

    fn holder(policy: HolderPolicy) -> LockHolder {
        LockHolder {
            process: ProcessTarget {
                pid: 4,
                start: ProcessStart::EpochSeconds(1),
                name: "h.exe".into(),
                exe_path: None,
            },
            user: None,
            services: Vec::new(),
            kind: HolderKind::OpenFile,
            paths: vec!["C:\\a".into()],
            policy,
        }
    }

    #[test]
    fn the_destructive_button_waits_for_every_required_tick() {
        let mut dialog = dialog();
        assert!(!dialog.can_confirm());
        dialog.acks.set(AckKind::Irreversible, true);
        assert!(dialog.can_confirm());
        dialog.warning = Some("Careful.".into());
        assert!(!dialog.can_confirm());
        dialog.acks.set(AckKind::Warning, true);
        assert!(dialog.can_confirm());
        dialog.unavailable = Some("No.".into());
        assert!(!dialog.can_confirm());
    }

    #[test]
    fn cancel_is_the_focus_target_not_the_destructive_button() {
        assert_ne!(CANCEL_ID, CONFIRM_ID);
        let dialog = dialog();
        let footer: Element<'_, u8> = dialog.footer(Palette::default(), 0, 1);
        assert!(!footer.as_widget().children().is_empty());
    }

    #[test]
    fn each_approval_has_its_own_notice() {
        let notices: Vec<_> = [
            Approval::None,
            Approval::UacConsent,
            Approval::UacCredentials,
            Approval::Polkit,
        ]
        .into_iter()
        .map(approval_notice)
        .collect();
        assert_eq!(notices[0], None);
        assert_eq!(notices[1], Some("Windows will ask you to approve this"));
        assert!(notices[2].unwrap().contains("administrator's password"));
        assert!(notices[3].unwrap().contains("Your system"));
        let mut dialog = dialog();
        dialog.approval = Approval::Polkit;
        assert!(dialog.notice().is_some());
        dialog.unavailable = Some("No.".into());
        assert!(dialog.notice().is_none());
    }

    #[test]
    fn a_denied_holder_can_never_be_selected_and_a_warned_one_needs_its_tick() {
        let mut picker = HolderPicker::new(
            vec![
                holder(HolderPolicy::Denied {
                    reason: "System.".into(),
                }),
                holder(HolderPolicy::Warn {
                    reason: "Careful.".into(),
                }),
                holder(HolderPolicy::Allowed),
            ],
            vec!["Limit.".into()],
        );
        picker.select(0, true);
        assert!(!picker.rows[0].selected);
        picker.select(1, true);
        assert!(!picker.can_continue());
        assert!(picker.chosen().is_empty());
        picker.acknowledge(1, true);
        assert!(picker.can_continue());
        picker.select(2, true);
        assert_eq!(picker.chosen().len(), 2);
        picker.select(1, false);
        assert!(!picker.rows[1].acknowledged);
    }

    #[test]
    fn an_empty_picker_says_nothing_has_the_files_open() {
        let picker = HolderPicker::new(Vec::new(), Vec::new());
        assert!(picker.is_empty());
        assert_eq!(NO_HOLDERS, "Nothing has these files open");
        let body: Element<'_, u8> = picker.body(Palette::default(), |_, _| 0, |_, _| 0, |_| 0);
        assert!(!body.as_widget().children().is_empty());
    }

    #[test]
    fn progress_is_determinate_only_with_a_total() {
        let mut progress = JobProgress::default();
        assert_eq!(ProgressPanel::fraction(&progress), None);
        progress.items_total = Some(4);
        progress.items_done = 1;
        assert_eq!(ProgressPanel::fraction(&progress), Some(0.25));
        progress.items_total = Some(0);
        assert_eq!(ProgressPanel::fraction(&progress), None);
    }

    #[test]
    fn the_progress_summary_names_items_and_bytes() {
        let mut panel = ProgressPanel::new();
        panel.progress = JobProgress {
            items_done: 3,
            items_total: Some(10),
            bytes_done: 2048,
            current: None,
        };
        assert!(panel.summary().starts_with("3 of 10 items"));
    }
}
