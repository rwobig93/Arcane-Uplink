//! The dialog flow around one entity action: confirm, pick lock holders, wait for the system's
//! approval prompt, run with progress and report. A screen (or the shell) owns one
//! [`EntityActionFlow`], feeds it [`FlowMessage`]s and renders its [`EntityActionFlow::view`]
//! as a modal layer.

use std::time::Instant;

use iced::keyboard::Key;
use iced::widget::{column, row, space, text, Id};
use iced::{Element, Length, Task};
use uplink_proto::actions::{
    ActionErrorCode, ForceDeleteFallback, JobResult, KillMode, LockHolderReport,
};

use super::facade::EntityActions;
use super::job::{JobEvent, JobFinish, JobHandle};
use super::messages::{
    permanent_delete_warning, ActionError, ApprovalOutcome, APPROVAL_CANCELLED, APPROVAL_EXPIRED,
    FINISH_OPEN_ACTION, TARGET_CHANGED,
};
use super::plan::{ActionPlan, Route};
use super::target::{EntityTarget, EntityVerb, ForceDeleteChoice, JobOptions};
use crate::format::units::format_size;
use crate::kit::action_dialog::{
    awaiting_approval_body, AckKind, ConfirmDialog, HolderPicker, ProgressPanel, CANCEL_ID,
    NO_HOLDERS,
};
use crate::kit::form;
use crate::kit::modal::{self, Modal, ModalSize};
use crate::kit::toast::ToastOptions;
use crate::motion::MotionClock;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::{ButtonKind, Palette};

/// Where the flow is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Idle,
    Confirm,
    LoadingHolders,
    PickHolders,
    /// The system's approval prompt is showing.
    AwaitingApproval,
    Running,
    Finished,
}

/// Another action dialog is already open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowBusy;

impl std::fmt::Display for FlowBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(FINISH_OPEN_ACTION)
    }
}

#[derive(Debug, Clone)]
pub enum FlowMessage {
    Ack(AckKind, bool),
    /// The destructive button.
    Confirm,
    /// Cancel, Escape, the backdrop or the close button; stops a running job.
    Cancel,
    Job(JobEvent),
    SelectHolder(usize, bool),
    AcknowledgeHolder(usize, bool),
    HolderRestart(bool),
    ContinueHolders,
    OtherUsers,
    ToggleDetails,
    CopyDetails,
    EndForcefully,
    AskApproval,
}

/// What a finished action did, for the screen to update its own state.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowOutcome {
    pub target: EntityTarget,
    pub verb: EntityVerb,
    pub result: Result<JobResult, ActionError>,
}

struct Session {
    target: EntityTarget,
    verb: EntityVerb,
    plan: ActionPlan,
    acks: crate::kit::action_dialog::AckState,
    warning: Option<String>,
    dependents: Vec<String>,
    info: Option<String>,
    picker: Option<HolderPicker>,
    all_users: bool,
    job: Option<JobHandle>,
    cancelling: bool,
    progress: ProgressPanel,
    started: Instant,
    error: Option<ActionError>,
    partial: Option<String>,
    details_open: bool,
}

impl Session {
    fn new(target: EntityTarget, verb: EntityVerb, plan: ActionPlan) -> Self {
        let warning = match &plan.verdict {
            uplink_core::entity_policy::Verdict::Warn { reason } => Some(reason.clone()),
            _ => None,
        };
        Self {
            target,
            verb,
            plan,
            acks: Default::default(),
            warning,
            dependents: Vec::new(),
            info: None,
            picker: None,
            all_users: false,
            job: None,
            cancelling: false,
            progress: ProgressPanel::new(),
            started: Instant::now(),
            error: None,
            partial: None,
            details_open: false,
        }
    }
}

/// The state machine and its dialogs.
pub struct EntityActionFlow {
    actions: EntityActions,
    stage: Stage,
    session: Option<Session>,
}

impl EntityActionFlow {
    pub fn new(actions: EntityActions) -> Self {
        Self {
            actions,
            stage: Stage::Idle,
            session: None,
        }
    }

    pub fn actions(&self) -> &EntityActions {
        &self.actions
    }

    pub fn actions_mut(&mut self) -> &mut EntityActions {
        &mut self.actions
    }

    pub fn is_open(&self) -> bool {
        self.stage != Stage::Idle
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// Frames are only needed while a spinner or the progress bar animates.
    pub fn wants_frames(&self, clock: &MotionClock) -> bool {
        matches!(
            self.stage,
            Stage::LoadingHolders | Stage::AwaitingApproval | Stage::Running
        ) && !clock.reduced()
    }

    /// Opens the dialog for `verb` on `target`, planned from the current capabilities.
    pub fn open(
        &mut self,
        ctx: &mut AppCtx,
        target: EntityTarget,
        verb: EntityVerb,
    ) -> Result<Task<FlowMessage>, FlowBusy> {
        let plan = self.actions.plan(&target, &verb);
        self.open_with_plan(ctx, target, verb, plan)
    }

    /// [`Self::open`] with the plan given, for callers that already hold one.
    pub fn open_with_plan(
        &mut self,
        ctx: &mut AppCtx,
        target: EntityTarget,
        verb: EntityVerb,
        plan: ActionPlan,
    ) -> Result<Task<FlowMessage>, FlowBusy> {
        if ctx.entity_flow_open || self.is_open() {
            return Err(FlowBusy);
        }
        ctx.entity_flow_open = true;
        let force = matches!(verb, EntityVerb::ForceDelete(_));
        self.session = Some(Session::new(target, verb.clone(), plan));
        if force {
            return Ok(self.start_lookup(false));
        }
        if !verb.changes_machine() {
            return Ok(self.start_job(JobOptions::default()));
        }
        self.stage = Stage::Confirm;
        Ok(iced::widget::operation::focus(Id::new(CANCEL_ID)))
    }

    /// What Escape does now: cancels wherever cancelling is allowed.
    pub fn escape(&self) -> Option<FlowMessage> {
        self.dismissible().then_some(FlowMessage::Cancel)
    }

    pub fn target(&self) -> Option<&EntityTarget> {
        self.session.as_ref().map(|session| &session.target)
    }

    pub fn verb(&self) -> Option<&EntityVerb> {
        self.session.as_ref().map(|session| &session.verb)
    }

    /// The message a key press maps to: Escape cancels wherever cancelling is allowed.
    pub fn on_key(&self, key: &Key) -> Option<FlowMessage> {
        (modal::is_escape(key) && self.dismissible()).then_some(FlowMessage::Cancel)
    }

    fn dismissible(&self) -> bool {
        matches!(
            self.stage,
            Stage::Confirm | Stage::PickHolders | Stage::Finished
        )
    }

    pub fn update(
        &mut self,
        message: FlowMessage,
        ctx: &mut AppCtx,
    ) -> (Task<FlowMessage>, Option<FlowOutcome>) {
        if self.session.is_none() {
            return (Task::none(), None);
        }
        match message {
            FlowMessage::Ack(kind, on) => {
                if let Some(session) = self.session.as_mut() {
                    session.acks.set(kind, on);
                }
                (Task::none(), None)
            }
            FlowMessage::Confirm => (self.confirm(), None),
            FlowMessage::Cancel => self.cancel(ctx),
            FlowMessage::Job(event) => self.on_job(event, ctx),
            FlowMessage::SelectHolder(index, on) => {
                if let Some(picker) = self.picker_mut() {
                    picker.select(index, on);
                }
                (Task::none(), None)
            }
            FlowMessage::AcknowledgeHolder(index, on) => {
                if let Some(picker) = self.picker_mut() {
                    picker.acknowledge(index, on);
                }
                (Task::none(), None)
            }
            FlowMessage::HolderRestart(on) => {
                if let Some(picker) = self.picker_mut() {
                    picker.at_restart = on;
                }
                (Task::none(), None)
            }
            FlowMessage::ContinueHolders => (self.continue_from_holders(), None),
            FlowMessage::OtherUsers => (self.start_lookup(true), None),
            FlowMessage::ToggleDetails => {
                if let Some(session) = self.session.as_mut() {
                    session.details_open = !session.details_open;
                }
                (Task::none(), None)
            }
            FlowMessage::CopyDetails => {
                let details = self
                    .session
                    .as_ref()
                    .and_then(|s| s.error.as_ref().map(ActionError::details));
                match details {
                    Some(details) => {
                        ctx.toast(ToastOptions::info("Copied the details"));
                        (iced::clipboard::write(details), None)
                    }
                    None => (Task::none(), None),
                }
            }
            FlowMessage::EndForcefully => (self.end_forcefully(), None),
            FlowMessage::AskApproval => (self.ask_approval(), None),
        }
    }

    fn picker_mut(&mut self) -> Option<&mut HolderPicker> {
        self.session.as_mut().and_then(|s| s.picker.as_mut())
    }

    fn close(&mut self, ctx: &mut AppCtx) {
        self.stage = Stage::Idle;
        self.session = None;
        ctx.entity_flow_open = false;
    }

    fn cancel(&mut self, ctx: &mut AppCtx) -> (Task<FlowMessage>, Option<FlowOutcome>) {
        match self.stage {
            Stage::Idle | Stage::AwaitingApproval => (Task::none(), None),
            Stage::Confirm | Stage::PickHolders => {
                self.close(ctx);
                (Task::none(), None)
            }
            Stage::Finished => {
                self.close(ctx);
                (Task::none(), None)
            }
            Stage::LoadingHolders | Stage::Running => {
                let Some(session) = self.session.as_mut() else {
                    return (Task::none(), None);
                };
                if session.cancelling {
                    return (Task::none(), None);
                }
                session.cancelling = true;
                let task = match &session.job {
                    Some(job) => self.actions.cancel(job).discard(),
                    None => Task::none(),
                };
                (task, None)
            }
        }
    }

    fn start_job(&mut self, options: JobOptions) -> Task<FlowMessage> {
        let Some(session) = self.session.as_mut() else {
            return Task::none();
        };
        let (job, task) = self.actions.start(
            &session.plan,
            session.target.clone(),
            session.verb.clone(),
            options,
        );
        session.job = Some(job);
        session.cancelling = false;
        session.progress = ProgressPanel::new();
        session.started = Instant::now();
        self.stage = Stage::Running;
        task.map(FlowMessage::Job)
    }

    fn confirm(&mut self) -> Task<FlowMessage> {
        let Some(dialog) = self.confirm_dialog() else {
            return Task::none();
        };
        if self.stage != Stage::Confirm || !dialog.can_confirm() {
            return Task::none();
        }
        let Some(session) = self.session.as_ref() else {
            return Task::none();
        };
        let options = JobOptions {
            acknowledged: session.warning.is_some() && session.acks.warning,
            include_dependents: session.acks.dependents,
        };
        self.start_job(options)
    }

    fn start_lookup(&mut self, all_users: bool) -> Task<FlowMessage> {
        let Some(session) = self.session.as_mut() else {
            return Task::none();
        };
        session.all_users = all_users;
        let verb = EntityVerb::FindLockHolders { all_users };
        let plan = self.actions.plan(&session.target, &verb);
        let (job, task) =
            self.actions
                .start(&plan, session.target.clone(), verb, JobOptions::default());
        session.job = Some(job);
        session.cancelling = false;
        session.progress = ProgressPanel::new();
        session.started = Instant::now();
        self.stage = Stage::LoadingHolders;
        task.map(FlowMessage::Job)
    }

    fn continue_from_holders(&mut self) -> Task<FlowMessage> {
        let offers_restart = self.actions.is_windows();
        let Some(session) = self.session.as_mut() else {
            return Task::none();
        };
        let Some(picker) = session.picker.as_ref().filter(|p| p.can_continue()) else {
            return Task::none();
        };
        let chosen = picker.chosen();
        let mut services: Vec<String> = Vec::new();
        for holder in &chosen {
            for service in &holder.services {
                if !services.contains(service) {
                    services.push(service.clone());
                }
            }
        }
        let at_restart = picker.at_restart && offers_restart;
        let choice = ForceDeleteChoice {
            terminate: chosen.iter().map(|holder| holder.process.clone()).collect(),
            stop_services: services,
            fallback: if at_restart {
                ForceDeleteFallback::DeleteAtRestart
            } else {
                ForceDeleteFallback::Report
            },
        };
        session.verb = EntityVerb::ForceDelete(choice);
        session.plan = self.actions.plan(&session.target, &session.verb);
        session.warning = match &session.plan.verdict {
            uplink_core::entity_policy::Verdict::Warn { reason } => Some(reason.clone()),
            _ => None,
        };
        session.acks = Default::default();
        session.info = None;
        self.stage = Stage::Confirm;
        iced::widget::operation::focus(Id::new(CANCEL_ID))
    }

    fn end_forcefully(&mut self) -> Task<FlowMessage> {
        let Some(session) = self.session.as_mut() else {
            return Task::none();
        };
        if !matches!(session.verb, EntityVerb::EndProcess(KillMode::Graceful)) {
            return Task::none();
        }
        session.verb = EntityVerb::EndProcess(KillMode::Force);
        session.plan = self.actions.plan(&session.target, &session.verb);
        session.error = None;
        session.acks = Default::default();
        self.stage = Stage::Confirm;
        iced::widget::operation::focus(Id::new(CANCEL_ID))
    }

    /// Back to Confirm through the privileged route after the user's own rights fell short.
    fn ask_approval(&mut self) -> Task<FlowMessage> {
        let Some(session) = self.session.as_mut() else {
            return Task::none();
        };
        let plan = self.actions.plan_privileged(&session.target, &session.verb);
        session.plan = plan;
        session.error = None;
        session.info = None;
        self.stage = Stage::Confirm;
        iced::widget::operation::focus(Id::new(CANCEL_ID))
    }

    fn on_job(
        &mut self,
        event: JobEvent,
        ctx: &mut AppCtx,
    ) -> (Task<FlowMessage>, Option<FlowOutcome>) {
        match event {
            JobEvent::Progress(progress) => {
                if let Some(session) = self.session.as_mut() {
                    session.progress.update(progress, &ctx.clock);
                }
                (Task::none(), None)
            }
            JobEvent::AwaitingApproval => {
                if matches!(self.stage, Stage::Running | Stage::LoadingHolders) {
                    self.stage = Stage::AwaitingApproval;
                }
                (Task::none(), None)
            }
            JobEvent::Finished(finish) => self.on_finished(*finish, ctx),
        }
    }

    fn on_finished(
        &mut self,
        finish: JobFinish,
        ctx: &mut AppCtx,
    ) -> (Task<FlowMessage>, Option<FlowOutcome>) {
        let was_lookup = matches!(finish.verb, EntityVerb::FindLockHolders { .. })
            && self
                .session
                .as_ref()
                .is_some_and(|s| matches!(s.verb, EntityVerb::ForceDelete(_)));
        if was_lookup {
            return (self.on_lookup(finish.result), None);
        }
        let JobFinish {
            target,
            verb,
            result,
        } = finish;
        match result {
            Ok(result) => self.on_success(target, verb, result, ctx),
            Err(error) => self.on_failure(target, verb, error, ctx),
        }
    }

    fn on_lookup(&mut self, result: Result<JobResult, ActionError>) -> Task<FlowMessage> {
        let offers_restart = self.actions.is_windows() && self.actions.offers_delete_at_restart();
        let other_users = self.actions.is_windows();
        let Some(session) = self.session.as_mut() else {
            return Task::none();
        };
        match result {
            Ok(JobResult::LockHolders(report)) => {
                let LockHolderReport {
                    holders, limits, ..
                } = report;
                if holders.is_empty() {
                    session.verb = EntityVerb::DeletePermanently;
                    session.plan = self.actions.plan(&session.target, &session.verb);
                    session.info = Some(NO_HOLDERS.to_owned());
                    session.picker = None;
                    self.stage = Stage::Confirm;
                    return iced::widget::operation::focus(Id::new(CANCEL_ID));
                }
                let mut picker = HolderPicker::new(holders, limits);
                picker.offer_other_users = other_users && !session.all_users;
                picker.restart_offered = offers_restart;
                session.picker = Some(picker);
                self.stage = Stage::PickHolders;
            }
            Ok(_) => {
                session.error = Some(ActionError::new(
                    ActionErrorCode::Internal,
                    super::messages::code_message(ActionErrorCode::Internal),
                ));
                self.stage = Stage::Finished;
            }
            Err(error) if error.approval.is_some() && session.picker.is_some() => {
                session.info = Some(approval_line(&error));
                session.all_users = false;
                self.stage = Stage::PickHolders;
            }
            Err(error) => {
                session.error = Some(error);
                self.stage = Stage::Finished;
            }
        }
        Task::none()
    }

    fn on_success(
        &mut self,
        target: EntityTarget,
        verb: EntityVerb,
        result: JobResult,
        ctx: &mut AppCtx,
    ) -> (Task<FlowMessage>, Option<FlowOutcome>) {
        let toast = success_toast(&target, &verb, &result);
        let partial = partial_failure(&result);
        let outcome = FlowOutcome {
            target,
            verb,
            result: Ok(result),
        };
        match partial {
            Some((message, error)) => {
                if let Some(session) = self.session.as_mut() {
                    session.partial = Some(message);
                    session.error = Some(error);
                }
                self.stage = Stage::Finished;
            }
            None => {
                self.close(ctx);
            }
        }
        if let Some(toast) = toast {
            ctx.toast(toast);
        }
        (Task::none(), Some(outcome))
    }

    fn on_failure(
        &mut self,
        target: EntityTarget,
        verb: EntityVerb,
        error: ActionError,
        _ctx: &mut AppCtx,
    ) -> (Task<FlowMessage>, Option<FlowOutcome>) {
        let Some(session) = self.session.as_mut() else {
            return (Task::none(), None);
        };
        if error.approval.is_some() {
            session.info = Some(approval_line(&error));
            self.stage = Stage::Confirm;
            return (iced::widget::operation::focus(Id::new(CANCEL_ID)), None);
        }
        if error.needs_acknowledgement() {
            session.warning = Some(error.message);
            session.acks.warning = false;
            session.info = None;
            self.stage = Stage::Confirm;
            return (iced::widget::operation::focus(Id::new(CANCEL_ID)), None);
        }
        if error.code == ActionErrorCode::DependentsRunning && !error.dependents.is_empty() {
            session.dependents = error.dependents;
            session.acks.dependents = false;
            session.info = None;
            self.stage = Stage::Confirm;
            return (iced::widget::operation::focus(Id::new(CANCEL_ID)), None);
        }
        let mut shown = error.clone();
        if shown.code == ActionErrorCode::TargetChanged {
            shown.message = TARGET_CHANGED.to_owned();
        }
        session.error = Some(shown);
        self.stage = Stage::Finished;
        (
            Task::none(),
            Some(FlowOutcome {
                target,
                verb,
                result: Err(error),
            }),
        )
    }

    fn confirm_dialog(&self) -> Option<ConfirmDialog> {
        let session = self.session.as_ref()?;
        let windows = self.actions.is_windows();
        let label = session.target.label();
        let mut dialog = match &session.verb {
            EntityVerb::EndProcess(KillMode::Force) => {
                let mut d = ConfirmDialog::new(format!("End {label}?"), "End process");
                d.lines.push(
                    "Unsaved work in it is lost. Programs that need it may stop working".into(),
                );
                d
            }
            EntityVerb::EndProcess(KillMode::Graceful) => {
                let mut d = ConfirmDialog::new(format!("Close {label}?"), "Close program");
                d.lines
                    .push("It is asked to close and may ask to save its work".into());
                d
            }
            EntityVerb::StopService => {
                let mut d = ConfirmDialog::new(format!("Stop {label}?"), "Stop service");
                d.lines
                    .push("Programs that use this service may stop working".into());
                d
            }
            EntityVerb::StartService => {
                ConfirmDialog::new(format!("Start {label}?"), "Start service")
            }
            EntityVerb::RestartService => {
                let mut d = ConfirmDialog::new(format!("Restart {label}?"), "Restart service");
                d.lines.push(
                    "The service stops and starts again. Programs that use it may pause".into(),
                );
                d
            }
            EntityVerb::DeletePermanently => {
                delete_dialog(format!("Delete {label}?"), &session.target)
            }
            EntityVerb::ForceDelete(choice) => {
                let mut d = delete_dialog(format!("Force delete {label}?"), &session.target);
                if !choice.terminate.is_empty() {
                    let names: Vec<&str> =
                        choice.terminate.iter().map(|p| p.name.as_str()).collect();
                    d.lines.push(format!(
                        "These programs are ended first: {}",
                        names.join(", ")
                    ));
                }
                if !choice.stop_services.is_empty() {
                    d.lines.push(format!(
                        "These services are stopped first: {}",
                        choice.stop_services.join(", ")
                    ));
                }
                d.at_restart = choice.fallback == ForceDeleteFallback::DeleteAtRestart;
                d
            }
            EntityVerb::FindLockHolders { .. } | EntityVerb::MeasureFolder => {
                ConfirmDialog::new(format!("Check {label}"), "Check")
            }
        };
        if session.verb.is_delete() {
            dialog.irreversible = Some(permanent_delete_warning(windows).to_owned());
        }
        dialog.warning = session.warning.clone();
        dialog.dependents = session.dependents.clone();
        dialog.info = session.info.clone();
        dialog.approval = session.plan.approval;
        dialog.acks = session.acks;
        dialog.unavailable = match (&session.plan.verdict, &session.plan.route) {
            (uplink_core::entity_policy::Verdict::Denied { reason }, _) => Some(reason.clone()),
            (_, Route::Unavailable { reason }) => Some(reason.clone()),
            _ => None,
        };
        Some(dialog)
    }

    /// The dialog for the current stage, to layer above the page and below the toasts. It holds
    /// only the scrim and the panel, so the host makes everything underneath inert.
    pub fn view<'a>(&'a self, ctx: &ViewCtx<'_>) -> Option<Element<'a, FlowMessage>> {
        let session = self.session.as_ref()?;
        let p = ctx.palette;
        let (title, body, footer, dismissible, size): (
            String,
            Element<'a, FlowMessage>,
            Element<'a, FlowMessage>,
            bool,
            ModalSize,
        ) = match self.stage {
            Stage::Idle => return None,
            Stage::Confirm => {
                let dialog = self.confirm_dialog()?;
                let body = dialog.body(p, FlowMessage::Ack);
                let footer = dialog.footer(p, FlowMessage::Cancel, FlowMessage::Confirm);
                let title = dialog.title.clone();
                (title, body, footer, true, ModalSize::Standard)
            }
            Stage::LoadingHolders => (
                "Looking for programs".into(),
                awaiting_or_progress(
                    session,
                    p,
                    ctx.clock,
                    "Looking for programs that use these items",
                ),
                ProgressPanel::footer(
                    p,
                    (!session.cancelling).then_some(FlowMessage::Cancel),
                    session.cancelling,
                ),
                false,
                ModalSize::Narrow,
            ),
            Stage::PickHolders => {
                let picker = session.picker.as_ref()?;
                let mut body = column![picker.body(
                    p,
                    FlowMessage::SelectHolder,
                    FlowMessage::AcknowledgeHolder,
                    FlowMessage::HolderRestart,
                )]
                .spacing(10);
                if let Some(info) = &session.info {
                    body = body.push(text(info.as_str()).size(13).color(p.accent));
                }
                let mut footer = row![].spacing(8);
                if picker.offer_other_users {
                    footer = footer.push(form::action_button(
                        p,
                        "Show programs of other users",
                        ButtonKind::Ghost,
                        Some(FlowMessage::OtherUsers),
                    ));
                }
                footer = footer
                    .push(space().width(Length::Fill))
                    .push(form::action_button(
                        p,
                        "Cancel",
                        ButtonKind::Ghost,
                        Some(FlowMessage::Cancel),
                    ))
                    .push(form::action_button(
                        p,
                        "Continue",
                        ButtonKind::Primary,
                        picker
                            .can_continue()
                            .then_some(FlowMessage::ContinueHolders),
                    ));
                (
                    "Programs using these items".into(),
                    body.into(),
                    footer.into(),
                    true,
                    ModalSize::Wide,
                )
            }
            Stage::AwaitingApproval => (
                session.target.label(),
                awaiting_approval_body(p, ctx.clock),
                space().into(),
                false,
                ModalSize::Narrow,
            ),
            Stage::Running => (
                running_title(&session.verb, &session.target),
                session
                    .progress
                    .body(p, ctx.clock, session.started.elapsed()),
                ProgressPanel::footer(
                    p,
                    (!session.cancelling
                        && session.job.as_ref().is_some_and(JobHandle::can_cancel))
                    .then_some(FlowMessage::Cancel),
                    session.cancelling,
                ),
                false,
                ModalSize::Narrow,
            ),
            Stage::Finished => {
                let (body, footer) = self.finished_parts(session, p);
                (
                    session
                        .partial
                        .clone()
                        .unwrap_or_else(|| "The action did not finish".into()),
                    body,
                    footer,
                    true,
                    ModalSize::Standard,
                )
            }
        };
        let dialog = Modal::new(
            space().width(Length::Fill).height(Length::Fill),
            modal::body(p, body),
            FlowMessage::Cancel,
        )
        .title(title)
        .footer(footer)
        .dismissible(dismissible)
        .size(size)
        .window_size(ctx.window_size);
        Some(dialog.view(p))
    }

    fn finished_parts<'a>(
        &'a self,
        session: &'a Session,
        p: Palette,
    ) -> (Element<'a, FlowMessage>, Element<'a, FlowMessage>) {
        let mut body = column![].spacing(10);
        let mut footer = row![space().width(Length::Fill)].spacing(8);
        if let Some(error) = &session.error {
            body = body.push(text(error.message.as_str()).size(14).color(p.text));
            if !error.failures.is_empty() {
                let marker = if session.details_open {
                    "Hide details"
                } else {
                    "Show details"
                };
                body = body.push(form::small_button(
                    p,
                    marker,
                    ButtonKind::Text,
                    Some(FlowMessage::ToggleDetails),
                ));
                if session.details_open {
                    for failure in &error.failures {
                        body = body.push(
                            text(format!("{}: {}", failure.path, failure.message))
                                .size(12)
                                .color(p.text_secondary),
                        );
                    }
                }
            }
            let graceful = matches!(session.verb, EntityVerb::EndProcess(KillMode::Graceful));
            if graceful && error.code == ActionErrorCode::Timeout {
                footer = footer.push(form::action_button(
                    p,
                    "End forcefully",
                    ButtonKind::Danger,
                    Some(FlowMessage::EndForcefully),
                ));
            }
            if error.retry_privileged && !session.plan.is_privileged() {
                footer = footer.push(form::action_button(
                    p,
                    "Ask for approval",
                    ButtonKind::Primary,
                    Some(FlowMessage::AskApproval),
                ));
            }
            footer = footer.push(form::action_button(
                p,
                "Copy details",
                ButtonKind::Ghost,
                Some(FlowMessage::CopyDetails),
            ));
            let close_label = if error.connection_lost {
                "Check again"
            } else {
                "Close"
            };
            footer = footer.push(form::action_button(
                p,
                close_label,
                ButtonKind::Primary,
                Some(FlowMessage::Cancel),
            ));
        } else {
            footer = footer.push(form::action_button(
                p,
                "Close",
                ButtonKind::Primary,
                Some(FlowMessage::Cancel),
            ));
        }
        (body.into(), footer.into())
    }
}

fn awaiting_or_progress<'a>(
    session: &'a Session,
    p: Palette,
    clock: &MotionClock,
    line: &'static str,
) -> Element<'a, FlowMessage> {
    column![
        text(line).size(14).color(p.text),
        session.progress.body(p, clock, session.started.elapsed()),
    ]
    .spacing(12)
    .into()
}

fn running_title(verb: &EntityVerb, target: &EntityTarget) -> String {
    let label = target.label();
    match verb {
        EntityVerb::EndProcess(_) => format!("Ending {label}"),
        EntityVerb::StopService => format!("Stopping {label}"),
        EntityVerb::StartService => format!("Starting {label}"),
        EntityVerb::RestartService => format!("Restarting {label}"),
        EntityVerb::DeletePermanently | EntityVerb::ForceDelete(_) => format!("Deleting {label}"),
        EntityVerb::FindLockHolders { .. } => "Looking for programs".to_owned(),
        EntityVerb::MeasureFolder => format!("Measuring {label}"),
    }
}

fn delete_dialog(title: String, target: &EntityTarget) -> ConfirmDialog {
    let mut dialog = ConfirmDialog::new(title, "Delete permanently");
    let count = target.paths().len();
    dialog.lines.push(match target.paths() {
        [only] => format!("{} will be deleted", only.as_str()),
        _ => format!("{count} items will be deleted, with everything inside folders"),
    });
    dialog
}

fn approval_line(error: &ActionError) -> String {
    match error.approval {
        Some(ApprovalOutcome::Expired) => APPROVAL_EXPIRED.to_owned(),
        _ => APPROVAL_CANCELLED.to_owned(),
    }
}

fn plural(count: u64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The toast a finished action leaves; inspections leave none.
fn success_toast(
    target: &EntityTarget,
    verb: &EntityVerb,
    result: &JobResult,
) -> Option<ToastOptions> {
    let label = target.label();
    match (verb, result) {
        (_, JobResult::Deleted(report)) if report.failures.is_empty() => {
            Some(ToastOptions::success(format!(
                "Deleted {}, {}",
                plural(report.items, "item", "items"),
                format_size(Some(report.bytes))
            )))
        }
        (_, JobResult::ScheduledAtRestart(report)) => Some(ToastOptions::info(format!(
            "{} will be removed the next time Windows starts",
            plural(report.items, "item", "items")
        ))),
        (EntityVerb::EndProcess(_), JobResult::Done) => {
            Some(ToastOptions::success(format!("Ended {label}")))
        }
        (EntityVerb::StopService, _) => Some(ToastOptions::success(format!("Stopped {label}"))),
        (EntityVerb::StartService, _) => Some(ToastOptions::success(format!("Started {label}"))),
        (EntityVerb::RestartService, _) => {
            Some(ToastOptions::success(format!("Restarted {label}")))
        }
        _ => None,
    }
}

/// A delete that removed some items and failed on others stays open to say which.
fn partial_failure(result: &JobResult) -> Option<(String, ActionError)> {
    let JobResult::Deleted(report) = result else {
        return None;
    };
    if report.failures.is_empty() {
        return None;
    }
    let mut error = ActionError::new(
        report.failures[0].code,
        format!(
            "Deleted {}. {} could not be deleted",
            plural(report.items, "item", "items"),
            plural(report.failures.len() as u64, "item", "items"),
        ),
    );
    error.failures = report.failures.clone();
    Some(("Some items were not deleted".to_owned(), error))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use uplink_core::entity_policy::{OsFlavor, PathEnv, Verdict};
    use uplink_proto::actions::{
        ActionCapabilities, Availability, DeleteReport, HolderKind, HolderPolicy, LockHolder,
        ProcessStart, ProcessTarget,
    };

    use super::*;
    use crate::entity::job::tests::{delete_target, FakeApi};
    use crate::entity::job::{JobRunner, PollTiming};
    use crate::entity::plan::tests::FakeOwnership;
    use crate::entity::plan::{Approval, PlanEnv, Planner, UacPolicy};
    use crate::platform::elevation::AdminAccess;

    struct Harness {
        _runtime: tokio::runtime::Runtime,
        ctx: AppCtx,
        flow: EntityActionFlow,
    }

    fn harness(os: OsFlavor, access: AdminAccess) -> Harness {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = AppCtx::detached(runtime.handle().clone());
        let env = PlanEnv {
            os,
            access,
            uac: UacPolicy::default(),
            capabilities: Some(ActionCapabilities::all(Availability::Available)),
            helper_available: true,
            paths: PathEnv::for_os(os),
            own_pid: 1,
            sandboxed: false,
        };
        let runner = JobRunner {
            api: Arc::new(FakeApi::default()),
            elevator: None,
            timing: PollTiming::default(),
            paths: env.paths.clone(),
        };
        let planner = Planner::new(env, Arc::new(FakeOwnership::default()));
        Harness {
            _runtime: runtime,
            ctx,
            flow: EntityActionFlow::new(EntityActions::with_parts(runner, planner)),
        }
    }

    fn open_delete(h: &mut Harness) {
        let _ = h
            .flow
            .open(&mut h.ctx, delete_target(), EntityVerb::DeletePermanently)
            .unwrap();
    }

    /// Clears the policy verdict so a test of the dialog rules does not depend on the host's paths.
    fn allow(h: &mut Harness) {
        if let Some(session) = h.flow.session.as_mut() {
            session.plan.verdict = Verdict::Allowed;
            session.warning = None;
        }
    }

    fn send(h: &mut Harness, message: FlowMessage) -> (Task<FlowMessage>, Option<FlowOutcome>) {
        h.flow.update(message, &mut h.ctx)
    }

    fn finish(
        h: &mut Harness,
        verb: EntityVerb,
        result: Result<JobResult, ActionError>,
    ) -> Option<FlowOutcome> {
        let finish = JobFinish {
            target: delete_target(),
            verb,
            result,
        };
        send(h, FlowMessage::Job(JobEvent::Finished(Box::new(finish)))).1
    }

    fn deleted() -> JobResult {
        JobResult::Deleted(DeleteReport {
            items: 3,
            bytes: 1_000,
            failures: Vec::new(),
        })
    }

    fn holder(pid: u32, policy: HolderPolicy) -> LockHolder {
        LockHolder {
            process: ProcessTarget {
                pid,
                start: ProcessStart::EpochSeconds(1),
                name: format!("p{pid}"),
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
    fn every_delete_needs_the_irreversible_tick_and_says_it_is_permanent() {
        for os in [OsFlavor::Windows, OsFlavor::Linux] {
            let mut h = harness(os, AdminAccess::Elevated);
            open_delete(&mut h);
            allow(&mut h);
            let dialog = h.flow.confirm_dialog().unwrap();
            let line = dialog.irreversible.clone().unwrap();
            assert!(line.contains("can't be recovered"));
            assert!(line.contains(if os.is_windows() {
                "Recycle Bin"
            } else {
                "Trash"
            }));
            assert!(!dialog.can_confirm());
            let (task, _) = send(&mut h, FlowMessage::Confirm);
            assert_eq!(task.units(), 0);
            assert_eq!(h.flow.stage(), Stage::Confirm);
            let _ = send(&mut h, FlowMessage::Ack(AckKind::Irreversible, true));
            assert!(h.flow.confirm_dialog().unwrap().can_confirm());
        }
    }

    #[test]
    fn cancel_in_confirm_closes_and_sends_nothing() {
        let mut h = harness(OsFlavor::Linux, AdminAccess::Unsupported);
        open_delete(&mut h);
        let (task, outcome) = send(&mut h, FlowMessage::Cancel);
        assert_eq!(task.units(), 0);
        assert!(outcome.is_none());
        assert!(!h.flow.is_open());
        assert!(!h.ctx.entity_flow_open);
    }

    #[test]
    fn a_warning_needs_its_own_tick_and_is_sent_acknowledged() {
        let mut h = harness(OsFlavor::Linux, AdminAccess::Unsupported);
        open_delete(&mut h);
        let session = h.flow.session.as_mut().unwrap();
        session.warning = Some("Careful.".into());
        session.plan.verdict = Verdict::warn("Careful.");
        let _ = send(&mut h, FlowMessage::Ack(AckKind::Irreversible, true));
        assert!(!h.flow.confirm_dialog().unwrap().can_confirm());
        let _ = send(&mut h, FlowMessage::Ack(AckKind::Warning, true));
        assert!(h.flow.confirm_dialog().unwrap().can_confirm());
        let session = h.flow.session.as_ref().unwrap();
        assert!(session.warning.is_some() && session.acks.warning);
    }

    #[test]
    fn a_service_asking_for_acknowledgement_reopens_confirm_with_the_warning() {
        let mut h = harness(OsFlavor::Linux, AdminAccess::Unsupported);
        open_delete(&mut h);
        let _ = send(&mut h, FlowMessage::Ack(AckKind::Irreversible, true));
        h.flow.stage = Stage::Running;
        let error = ActionError::new(ActionErrorCode::NeedsAcknowledgement, "Be careful.");
        assert!(finish(&mut h, EntityVerb::DeletePermanently, Err(error)).is_none());
        assert_eq!(h.flow.stage(), Stage::Confirm);
        let dialog = h.flow.confirm_dialog().unwrap();
        assert_eq!(dialog.warning.as_deref(), Some("Be careful."));
        assert!(dialog.acks.irreversible && !dialog.acks.warning);
    }

    #[test]
    fn dependents_round_trip_to_confirm_and_set_include_dependents() {
        let mut h = harness(OsFlavor::Linux, AdminAccess::Unsupported);
        let target = EntityTarget::Service {
            name: "a".into(),
            display_name: "A".into(),
        };
        let _ = h
            .flow
            .open(&mut h.ctx, target, EntityVerb::StopService)
            .unwrap();
        allow(&mut h);
        h.flow.stage = Stage::Running;
        let mut error = ActionError::new(ActionErrorCode::DependentsRunning, "Others use it.");
        error.dependents = vec!["B".into(), "C".into()];
        assert!(finish(&mut h, EntityVerb::StopService, Err(error)).is_none());
        assert_eq!(h.flow.stage(), Stage::Confirm);
        let dialog = h.flow.confirm_dialog().unwrap();
        assert_eq!(dialog.dependents, ["B", "C"]);
        assert!(!dialog.can_confirm());
        let _ = send(&mut h, FlowMessage::Ack(AckKind::Dependents, true));
        assert!(h.flow.confirm_dialog().unwrap().can_confirm());
        assert!(h.flow.session.as_ref().unwrap().acks.dependents);
    }

    #[test]
    fn the_helper_prompt_moves_to_awaiting_without_a_cancel() {
        let mut h = harness(OsFlavor::Windows, AdminAccess::Administrator);
        open_delete(&mut h);
        allow(&mut h);
        assert_eq!(
            h.flow.session.as_ref().unwrap().plan.approval,
            Approval::UacConsent
        );
        let _ = send(&mut h, FlowMessage::Ack(AckKind::Irreversible, true));
        let _ = send(&mut h, FlowMessage::Confirm);
        assert_eq!(h.flow.stage(), Stage::Running);
        let _ = send(&mut h, FlowMessage::Job(JobEvent::AwaitingApproval));
        assert_eq!(h.flow.stage(), Stage::AwaitingApproval);
        let (task, _) = send(&mut h, FlowMessage::Cancel);
        assert_eq!(task.units(), 0);
        assert_eq!(h.flow.stage(), Stage::AwaitingApproval);
        assert!(h
            .flow
            .on_key(&Key::Named(iced::keyboard::key::Named::Escape))
            .is_none());
    }

    #[test]
    fn a_cancelled_or_expired_prompt_returns_to_confirm_with_ticks_kept_and_no_toast() {
        for (error, line) in [
            (
                crate::platform::elevated_request::ElevatedActionError::Cancelled,
                APPROVAL_CANCELLED,
            ),
            (
                crate::platform::elevated_request::ElevatedActionError::Expired,
                APPROVAL_EXPIRED,
            ),
        ] {
            let mut h = harness(OsFlavor::Windows, AdminAccess::Administrator);
            open_delete(&mut h);
            let _ = send(&mut h, FlowMessage::Ack(AckKind::Irreversible, true));
            let _ = send(&mut h, FlowMessage::Confirm);
            let _ = send(&mut h, FlowMessage::Job(JobEvent::AwaitingApproval));
            let toasts = h.ctx.toasts.options().count();
            let outcome = finish(
                &mut h,
                EntityVerb::DeletePermanently,
                Err(ActionError::from_elevated(&error)),
            );
            assert!(outcome.is_none());
            assert_eq!(h.flow.stage(), Stage::Confirm);
            let dialog = h.flow.confirm_dialog().unwrap();
            assert!(dialog.acks.irreversible);
            assert_eq!(dialog.info.as_deref(), Some(line));
            assert_eq!(h.ctx.toasts.options().count(), toasts);
        }
    }

    #[test]
    fn cancel_while_running_asks_the_route_once() {
        let mut h = harness(OsFlavor::Linux, AdminAccess::Unsupported);
        open_delete(&mut h);
        allow(&mut h);
        let _ = send(&mut h, FlowMessage::Ack(AckKind::Irreversible, true));
        let _ = send(&mut h, FlowMessage::Confirm);
        assert_eq!(h.flow.stage(), Stage::Running);
        let (first, _) = send(&mut h, FlowMessage::Cancel);
        assert!(h.flow.session.as_ref().unwrap().cancelling);
        let (second, _) = send(&mut h, FlowMessage::Cancel);
        let _ = (first, second.units());
        assert_eq!(second.units(), 0);
    }

    #[test]
    fn success_toasts_and_closes_and_reports_the_outcome() {
        let mut h = harness(OsFlavor::Linux, AdminAccess::Unsupported);
        open_delete(&mut h);
        h.flow.stage = Stage::Running;
        let outcome = finish(&mut h, EntityVerb::DeletePermanently, Ok(deleted())).unwrap();
        assert_eq!(outcome.result, Ok(deleted()));
        assert!(!h.flow.is_open());
        assert!(!h.ctx.entity_flow_open);
        let toast = h.ctx.toasts.options().next().unwrap();
        assert!(toast.message.starts_with("Deleted 3 items"));
    }

    #[test]
    fn a_second_flow_refuses_while_one_is_open() {
        let mut h = harness(OsFlavor::Linux, AdminAccess::Unsupported);
        open_delete(&mut h);
        let mut other = EntityActionFlow::new(h.flow.actions().clone());
        let busy = other.open(&mut h.ctx, delete_target(), EntityVerb::DeletePermanently);
        assert_eq!(busy.err(), Some(FlowBusy));
        assert_eq!(FlowBusy.to_string(), FINISH_OPEN_ACTION);
    }

    #[test]
    fn force_delete_with_no_holders_becomes_a_plain_delete() {
        let mut h = harness(OsFlavor::Windows, AdminAccess::Elevated);
        let _ = h
            .flow
            .open(
                &mut h.ctx,
                delete_target(),
                EntityVerb::ForceDelete(ForceDeleteChoice::default()),
            )
            .unwrap();
        assert_eq!(h.flow.stage(), Stage::LoadingHolders);
        let outcome = finish(
            &mut h,
            EntityVerb::FindLockHolders { all_users: false },
            Ok(JobResult::LockHolders(LockHolderReport::default())),
        );
        assert!(outcome.is_none());
        assert_eq!(h.flow.stage(), Stage::Confirm);
        let session = h.flow.session.as_ref().unwrap();
        assert_eq!(session.verb, EntityVerb::DeletePermanently);
        assert_eq!(session.info.as_deref(), Some(NO_HOLDERS));
    }

    #[test]
    fn the_picker_never_selects_a_denied_holder_and_continue_plans_a_force_delete() {
        let mut h = harness(OsFlavor::Windows, AdminAccess::Elevated);
        let _ = h
            .flow
            .open(
                &mut h.ctx,
                delete_target(),
                EntityVerb::ForceDelete(ForceDeleteChoice::default()),
            )
            .unwrap();
        let report = LockHolderReport {
            holders: vec![
                holder(
                    10,
                    HolderPolicy::Denied {
                        reason: "System.".into(),
                    },
                ),
                holder(11, HolderPolicy::Allowed),
            ],
            limits: vec!["Folders a program is only browsing are not detected on Windows.".into()],
            truncated: false,
        };
        finish(
            &mut h,
            EntityVerb::FindLockHolders { all_users: false },
            Ok(JobResult::LockHolders(report)),
        );
        assert_eq!(h.flow.stage(), Stage::PickHolders);
        assert!(
            h.flow
                .session
                .as_ref()
                .unwrap()
                .picker
                .as_ref()
                .unwrap()
                .offer_other_users
        );
        let _ = send(&mut h, FlowMessage::SelectHolder(0, true));
        let _ = send(&mut h, FlowMessage::SelectHolder(1, true));
        let _ = send(&mut h, FlowMessage::ContinueHolders);
        assert_eq!(h.flow.stage(), Stage::Confirm);
        let EntityVerb::ForceDelete(choice) = h.flow.session.as_ref().unwrap().verb.clone() else {
            panic!("force delete");
        };
        assert_eq!(choice.terminate.len(), 1);
        assert_eq!(choice.terminate[0].pid, 11);
        assert!(!h.flow.confirm_dialog().unwrap().at_restart);
    }

    #[test]
    fn other_users_plans_an_all_users_lookup() {
        let mut h = harness(OsFlavor::Windows, AdminAccess::Elevated);
        let _ = h
            .flow
            .open(
                &mut h.ctx,
                delete_target(),
                EntityVerb::ForceDelete(ForceDeleteChoice::default()),
            )
            .unwrap();
        finish(
            &mut h,
            EntityVerb::FindLockHolders { all_users: false },
            Ok(JobResult::LockHolders(LockHolderReport {
                holders: vec![holder(11, HolderPolicy::Allowed)],
                ..Default::default()
            })),
        );
        let _ = send(&mut h, FlowMessage::OtherUsers);
        assert_eq!(h.flow.stage(), Stage::LoadingHolders);
        assert!(h.flow.session.as_ref().unwrap().all_users);
    }

    #[test]
    fn a_denied_policy_blocks_the_confirm_button() {
        let mut h = harness(OsFlavor::Linux, AdminAccess::Unsupported);
        open_delete(&mut h);
        h.flow.session.as_mut().unwrap().plan.verdict = Verdict::denied("Protected.");
        let _ = send(&mut h, FlowMessage::Ack(AckKind::Irreversible, true));
        let dialog = h.flow.confirm_dialog().unwrap();
        assert_eq!(dialog.unavailable.as_deref(), Some("Protected."));
        assert!(!dialog.can_confirm());
    }

    #[test]
    fn the_flow_never_asks_the_shell_to_relaunch() {
        // The flow's only outputs are `FlowMessage` tasks and an outcome; it holds no handle to
        // the shell's message type at all.
        let source = include_str!("flow.rs");
        let forbidden = ["Message", "::Elevate"].concat();
        assert!(!source
            .split("#[cfg(test)]")
            .next()
            .unwrap()
            .contains(&forbidden));
    }

    #[test]
    fn views_build_for_every_stage() {
        let mut h = harness(OsFlavor::Windows, AdminAccess::Administrator);
        open_delete(&mut h);
        let stages = [
            Stage::Confirm,
            Stage::LoadingHolders,
            Stage::AwaitingApproval,
            Stage::Running,
            Stage::Finished,
        ];
        for stage in stages {
            h.flow.stage = stage;
            let ctx = ViewCtx::new(&h.ctx);
            let view = h.flow.view(&ctx);
            assert!(view.is_some(), "{stage:?}");
        }
    }

    #[test]
    fn the_dialog_fills_the_area_it_is_stacked_on() {
        let mut h = harness(OsFlavor::Windows, AdminAccess::Administrator);
        open_delete(&mut h);
        let ctx = ViewCtx::new(&h.ctx);
        let view = h.flow.view(&ctx).expect("confirm dialog");
        let size = view.as_widget().size();
        assert_eq!(size.width, Length::Fill);
        assert_eq!(size.height, Length::Fill);
    }
}
