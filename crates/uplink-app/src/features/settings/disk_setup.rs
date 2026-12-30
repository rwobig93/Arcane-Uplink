//! Disk health on the Data storage tab: why nothing can be read, and the one button that installs
//! or repairs what is missing.
//!
//! The start answers at once, so the section then reads the state again every [`POLL_INTERVAL`]
//! while [`State::wants_poll`] holds. The settings screen only ticks while the tab is shown and
//! the service is connected.

use std::time::Duration;

use iced::widget::{column, row, text};
use iced::{Element, Subscription, Task};
use uplink_proto::agent::{
    DiskHealthSetupBlock as Block, DiskHealthSetupOutcome as Outcome, DiskHealthSetupView,
};
use uplink_proto::resources::SmartProblem;

use super::client::{Failure, SettingsClient};
use super::form::{action, error_line, hint};
use crate::kit::command_block::{self, CommandBlock};
use crate::kit::modal::{self, Modal};
use crate::shell::ctx::AppCtx;
use crate::theme::{ButtonKind, Palette};

const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Thirty minutes: a package installation can be slow, but is not followed for ever.
const MAX_RUNNING_POLLS: u32 = 600;
/// The service takes up to about 30 seconds to read disk health after a setup.
const MAX_APPEAR_POLLS: u32 = 15;
const HELPER_LOG: &str = "journalctl -u 'arcane-uplink-smart@*'";
const SETUP_LOG: &str = "journalctl -u arcane-uplink-disk-setup";
const SETUP_FAILED: &str = "Could not set up disk health";
const RUNNING: &str = "Setting up disk health. This can take several minutes.";
const STILL_RUNNING: &str = "The setup is still running. Open this page again to check on it.";
const DONE: &str = "Disk health is set up.";
const APPEARING: &str = "Disk health is set up. It can take up to half a minute to appear.";

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Result<DiskHealthSetupView, Failure>),
    Ask,
    Cancel,
    Confirm,
    Started(Result<DiskHealthSetupView, Failure>),
    Tick,
    Command(usize, command_block::Message),
    HelperLog(command_block::Message),
    SetupLog(command_block::Message),
}

/// What the button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Offer {
    Install,
    Repair,
}

impl Offer {
    const fn label(self) -> &'static str {
        match self {
            Offer::Install => "Install",
            Offer::Repair => "Repair",
        }
    }
}

#[derive(Debug)]
pub struct State {
    /// `None` for a service without the setup, and before the first reply.
    view: Option<DiskHealthSetupView>,
    commands: Vec<CommandBlock>,
    helper_log: CommandBlock,
    setup_log: CommandBlock,
    confirming: bool,
    starting: bool,
    /// A setup was started or seen running, so "nothing missing" means it is done.
    followed: bool,
    /// Ticks since the setup began or ended.
    polls: u32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            view: None,
            commands: Vec::new(),
            helper_log: CommandBlock::new(HELPER_LOG),
            setup_log: CommandBlock::new(SETUP_LOG),
            confirming: false,
            starting: false,
            followed: false,
            polls: 0,
        }
    }
}

impl State {
    pub fn blocks_restart(&self) -> bool {
        self.confirming || self.starting
    }

    pub fn load(&mut self, client: &SettingsClient) -> Task<Message> {
        // A finished wait for disk health is not started over.
        if self.running() {
            self.polls = 0;
        }
        read(client)
    }

    pub fn update(
        &mut self,
        message: Message,
        client: &SettingsClient,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        match message {
            Message::Loaded(Ok(view)) => self.adopt(view),
            // An older service does not know the command and Windows has no setup.
            Message::Loaded(Err(Failure::Rejected { code, .. }))
                if code == "BadRequest" || code == "Unimplemented" =>
            {
                self.view = None;
            }
            Message::Loaded(Err(failure)) => {
                tracing::debug!(error = %failure.message(), "loading the disk health setup failed");
            }
            Message::Ask => self.confirming = self.offer().is_some(),
            Message::Cancel => self.confirming = false,
            Message::Confirm => {
                if self.confirming && self.offer().is_some() {
                    self.confirming = false;
                    self.starting = true;
                    return Task::perform(client.clone().set_up_disk_health(), Message::Started);
                }
            }
            Message::Started(result) => {
                self.starting = false;
                match result {
                    Ok(view) => {
                        self.followed = true;
                        self.polls = 0;
                        self.adopt(view);
                    }
                    Err(failure) => {
                        tracing::warn!(error = %failure.message(), "starting the disk health setup failed");
                        // An unanswered start may well run.
                        self.followed |= failure == Failure::Unconfirmed;
                        ctx.toast_failure(SETUP_FAILED, &failure);
                        return self.load(client);
                    }
                }
            }
            Message::Tick => {
                self.polls += 1;
                return read(client);
            }
            Message::Command(index, message) => {
                let block = self.commands.get_mut(index);
                return copy(block.and_then(|block| block.update(message)), ctx);
            }
            Message::HelperLog(message) => return copy(self.helper_log.update(message), ctx),
            Message::SetupLog(message) => return copy(self.setup_log.update(message), ctx),
        }
        Task::none()
    }

    fn adopt(&mut self, view: DiskHealthSetupView) {
        let was_running = self.running();
        self.followed |= view.running;
        if was_running != view.running {
            self.polls = 0;
        }
        // Kept while unchanged, so a selection survives a poll.
        if !self
            .commands
            .iter()
            .map(CommandBlock::command)
            .eq(view.commands.iter().map(String::as_str))
        {
            self.commands = view.commands.iter().map(CommandBlock::new).collect();
        }
        self.view = Some(view);
        self.confirming &= self.offer().is_some();
    }

    fn running(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.running)
    }

    fn offer(&self) -> Option<Offer> {
        let view = self.view.as_ref()?;
        if view.running || view.blocked.is_some() || self.starting {
            None
        } else if view.install_tool {
            Some(Offer::Install)
        } else {
            view.repair_helper.then_some(Offer::Repair)
        }
    }

    /// Also true after a reconnect, when the restarted service no longer knows of the setup.
    fn done(&self) -> bool {
        self.view.as_ref().is_some_and(|view| {
            !view.running
                && !view.install_tool
                && !view.repair_helper
                && (self.followed || view.last == Some(Outcome::Done))
        })
    }

    /// Done, and the service still reports the problem it had before.
    fn appearing(&self, problem: bool) -> bool {
        self.followed && problem && self.done() && self.polls < MAX_APPEAR_POLLS
    }

    /// Whether to read the state again; `problem` says whether disk health still cannot be read.
    pub fn wants_poll(&self, problem: bool) -> bool {
        (self.running() && self.polls < MAX_RUNNING_POLLS) || self.appearing(problem)
    }

    pub fn subscription(&self, problem: bool) -> Subscription<Message> {
        if self.wants_poll(problem) {
            iced::time::every(POLL_INTERVAL).map(|_| Message::Tick)
        } else {
            Subscription::none()
        }
    }

    /// What stands under the switch while disk health is on.
    pub fn view<'a>(
        &'a self,
        problem: Option<SmartProblem>,
        editable: bool,
        p: Palette,
    ) -> Element<'a, super::data::Message> {
        let running = self.starting || self.running();
        let appearing = self.appearing(problem.is_some());
        let mut body = column![].spacing(6);
        if let Some(problem) = problem.filter(|_| !running && !appearing) {
            body = body.push(text(problem_text(problem)).size(12).color(p.warning));
            if problem == SmartProblem::HelperFailed {
                body = body
                    .push(hint("See its log:", p))
                    .push(self.helper_log.view(p).map(Message::HelperLog));
            }
        }
        let Some(view) = &self.view else {
            return Element::from(body).map(super::data::Message::DiskSetup);
        };
        let commands = || {
            self.commands.iter().enumerate().map(|(index, block)| {
                block
                    .view(p)
                    .map(move |message| Message::Command(index, message))
            })
        };
        if running {
            let line = if self.polls < MAX_RUNNING_POLLS {
                RUNNING
            } else {
                STILL_RUNNING
            };
            body = body.push(hint(line, p));
        } else if let Some(block) = view.blocked {
            body = body
                .push(hint(block_text(block, !view.commands.is_empty()), p))
                .extend(commands());
        } else if self.done() {
            body = body.push(hint(if appearing { APPEARING } else { DONE }, p));
        } else {
            if let Some(outcome) = view.last.filter(|last| *last != Outcome::Done) {
                body = body.push(error_line(outcome_text(outcome), p));
                match outcome {
                    Outcome::NotAllowed => body = body.extend(commands()),
                    Outcome::Failed => {
                        body = body.push(self.setup_log.view(p).map(Message::SetupLog));
                    }
                    _ => {}
                }
            }
            if let Some(offer) = self.offer() {
                body = body.push(row![action(
                    offer.label(),
                    editable.then_some(Message::Ask),
                    ButtonKind::Primary,
                    p,
                )]);
            }
        }
        Element::from(body).map(super::data::Message::DiskSetup)
    }

    /// The confirmation before anything is installed or turned on.
    pub fn dialog<'a>(&'a self, p: Palette) -> Option<Element<'a, Message>> {
        let offer = self.offer().filter(|_| self.confirming)?;
        let repair_too = self.view.as_ref().is_some_and(|view| view.repair_helper);
        let footer = row![
            action("Cancel", Some(Message::Cancel), ButtonKind::Ghost, p),
            action(
                offer.label(),
                Some(Message::Confirm),
                ButtonKind::Primary,
                p
            ),
        ]
        .spacing(8);
        let dialog = Modal::new(
            modal::blank(),
            text(confirm_text(offer, repair_too)).size(13).color(p.text),
            Message::Cancel,
        )
        .title(match offer {
            Offer::Install => "Install the disk health tool?",
            Offer::Repair => "Repair disk health?",
        })
        .footer(footer)
        .view(p);
        Some(dialog)
    }
}

fn read(client: &SettingsClient) -> Task<Message> {
    Task::perform(client.clone().disk_health_setup(), Message::Loaded)
}

fn copy(copied: Option<command_block::Copied>, ctx: &mut AppCtx) -> Task<Message> {
    copied.map_or_else(Task::none, |copied| {
        ctx.toast(copied.toast());
        copied.write()
    })
}

/// Why no disk health can be read, here and on the Resources Overview tab.
pub const fn problem_text(problem: SmartProblem) -> &'static str {
    match problem {
        SmartProblem::HelperMissing => {
            "Disk health needs the Arcane Uplink service from its package, on a system with \
             systemd, and its disk health socket turned on."
        }
        SmartProblem::ToolMissing => "Install the package smartmontools to read disk health.",
        SmartProblem::HelperFailed => "The disk health helper gave no answer.",
    }
}

const fn confirm_text(offer: Offer, repair_too: bool) -> &'static str {
    match (offer, repair_too) {
        (Offer::Install, false) => {
            "Installs smartmontools and the packages it needs from your system's own package \
             sources. The package starts its own service, smartd. An administrator must confirm."
        }
        (Offer::Install, true) => {
            "Installs smartmontools and the packages it needs from your system's own package \
             sources, and turns the disk health socket back on. The package starts its own \
             service, smartd. An administrator must confirm."
        }
        (Offer::Repair, _) => {
            "Turns the disk health socket back on. An administrator must confirm."
        }
    }
}

const fn block_text(block: Block, command: bool) -> &'static str {
    match (block, command) {
        (Block::HelperMasked, _) => {
            "An administrator turned disk health off on this computer. The app does not change \
             that."
        }
        (Block::ImageBased, true) => {
            "The system image is read-only. Run this, then restart the computer:"
        }
        (Block::ImageBased, false) => {
            "The system image is read-only. Add smartmontools to the image, then restart the \
             computer."
        }
        (Block::UnknownDistribution, true) => {
            "The app cannot install software on this system. Run this:"
        }
        (Block::UnknownDistribution, false) => {
            "The app cannot install software on this system. Install smartmontools with the \
             system's own tools."
        }
        (Block::UpdateRunning, _) => {
            "An app update is running. Open this page again after it has finished."
        }
        (Block::NotInstalled, _) => {
            "The running service is not the installed one, or parts of it are missing."
        }
    }
}

const fn outcome_text(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Done => DONE,
        Outcome::NotAllowed => {
            "The system did not let the service start the setup. Run this instead:"
        }
        Outcome::PackageManagerBusy => "Another program is installing software. Try again later.",
        Outcome::DownloadFailed => {
            "The download failed. There is no network, or no package source offers smartmontools."
        }
        Outcome::WouldChangeOthers => {
            "Installing would change other packages. Install the system updates first."
        }
        Outcome::ReadOnlySystem => {
            "The system's programs are read-only, so nothing could be installed."
        }
        Outcome::Failed => "The setup failed. See its log:",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::settings::testing;

    fn fixture() -> (tokio::runtime::Runtime, SettingsClient, AppCtx) {
        let (runtime, ctx) = testing::ctx();
        let client = SettingsClient::new(ctx.host.clone());
        (runtime, client, ctx)
    }

    fn missing(install_tool: bool, repair_helper: bool) -> DiskHealthSetupView {
        DiskHealthSetupView {
            install_tool,
            repair_helper,
            ..DiskHealthSetupView::default()
        }
    }

    fn running() -> DiskHealthSetupView {
        DiskHealthSetupView {
            running: true,
            ..missing(true, false)
        }
    }

    fn loaded(view: DiskHealthSetupView) -> Message {
        Message::Loaded(Ok(view))
    }

    fn rejected(code: &str) -> Failure {
        Failure::rejected(code, "no")
    }

    #[test]
    fn the_button_appears_only_for_what_the_setup_can_do() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        assert_eq!(state.offer(), None, "nothing known yet");
        for (view, offer) in [
            (missing(true, false), Some(Offer::Install)),
            (missing(true, true), Some(Offer::Install)),
            (missing(false, true), Some(Offer::Repair)),
            (missing(false, false), None),
            (running(), None),
            (
                DiskHealthSetupView {
                    blocked: Some(Block::HelperMasked),
                    ..missing(true, true)
                },
                None,
            ),
        ] {
            let _ = state.update(loaded(view.clone()), &client, &mut ctx);
            assert_eq!(state.offer(), offer, "{view:?}");
        }
        for code in ["BadRequest", "Unimplemented"] {
            let _ = state.update(loaded(missing(true, false)), &client, &mut ctx);
            let _ = state.update(Message::Loaded(Err(rejected(code))), &client, &mut ctx);
            assert!(state.view.is_none(), "{code}");
            assert_eq!(state.offer(), None, "{code}");
        }
    }

    #[test]
    fn each_block_and_outcome_has_its_own_text() {
        let mut texts = Vec::new();
        for block in [
            Block::HelperMasked,
            Block::ImageBased,
            Block::UnknownDistribution,
            Block::UpdateRunning,
            Block::NotInstalled,
        ] {
            texts.push(block_text(block, true));
        }
        for outcome in [
            Outcome::Done,
            Outcome::NotAllowed,
            Outcome::PackageManagerBusy,
            Outcome::DownloadFailed,
            Outcome::WouldChangeOthers,
            Outcome::ReadOnlySystem,
            Outcome::Failed,
        ] {
            texts.push(outcome_text(outcome));
        }
        for (i, text) in texts.iter().enumerate() {
            assert!(!text.is_empty() && !texts[..i].contains(text), "{text}");
        }
    }

    #[test]
    fn the_start_needs_the_confirmation() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        let _ = state.update(loaded(missing(true, false)), &client, &mut ctx);
        let unasked = state.update(Message::Confirm, &client, &mut ctx);
        assert_eq!(unasked.units(), 0);
        assert!(!state.starting);

        let asked = state.update(Message::Ask, &client, &mut ctx);
        assert_eq!(asked.units(), 0, "asking sends nothing");
        assert!(state.dialog(Palette::default()).is_some());
        let _ = state.update(Message::Cancel, &client, &mut ctx);
        assert!(state.dialog(Palette::default()).is_none());

        let _ = state.update(Message::Ask, &client, &mut ctx);
        let sent = state.update(Message::Confirm, &client, &mut ctx);
        assert_eq!(sent.units(), 1);
        assert!(state.starting);
        assert_eq!(state.offer(), None, "one start at a time");
    }

    #[test]
    fn a_setup_is_followed_until_it_is_done_and_disk_health_has_appeared() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        let _ = state.update(Message::Started(Ok(running())), &client, &mut ctx);
        assert!(state.wants_poll(true));
        assert_eq!(state.update(Message::Tick, &client, &mut ctx).units(), 1);

        // A restarted service no longer knows how the setup ended.
        let _ = state.update(loaded(missing(false, false)), &client, &mut ctx);
        assert!(state.done());
        assert!(state.wants_poll(true), "waits for disk health");
        assert!(!state.wants_poll(false), "it is there");
        for _ in 0..MAX_APPEAR_POLLS {
            let _ = state.update(Message::Tick, &client, &mut ctx);
        }
        assert!(!state.wants_poll(true), "the wait is bounded");
    }

    #[test]
    fn following_ends_on_a_failure_and_is_bounded() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        let _ = state.update(loaded(running()), &client, &mut ctx);
        let failed = DiskHealthSetupView {
            last: Some(Outcome::DownloadFailed),
            ..missing(true, false)
        };
        let _ = state.update(loaded(failed), &client, &mut ctx);
        assert!(!state.done() && !state.wants_poll(true));
        assert_eq!(state.offer(), Some(Offer::Install), "it can be tried again");

        let _ = state.update(loaded(running()), &client, &mut ctx);
        for _ in 0..MAX_RUNNING_POLLS {
            assert!(state.wants_poll(false));
            let _ = state.update(Message::Tick, &client, &mut ctx);
        }
        assert!(!state.wants_poll(false));
        let _ = state.load(&client);
        assert!(state.wants_poll(false), "opening the page asks again");
    }

    #[test]
    fn nothing_missing_without_a_setup_is_not_reported_as_done() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        let _ = state.update(loaded(missing(false, false)), &client, &mut ctx);
        assert!(!state.done() && !state.wants_poll(true));
    }

    #[test]
    fn a_refused_start_toasts_and_reads_the_state_again() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        let _ = state.update(loaded(missing(false, true)), &client, &mut ctx);
        let _ = state.update(Message::Ask, &client, &mut ctx);
        let _ = state.update(Message::Confirm, &client, &mut ctx);
        let task = state.update(Message::Started(Err(Failure::Denied)), &client, &mut ctx);
        assert_eq!(task.units(), 1);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts[0].title.as_deref(), Some(SETUP_FAILED));
        assert_eq!(state.offer(), Some(Offer::Repair));
    }
}
