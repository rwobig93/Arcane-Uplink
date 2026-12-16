//! Database section of the Data storage tab: the file size, whether history cleanup returns the
//! space it frees to the disk, and compacting the database on request.
//!
//! The reply to a compact request arrives at once; the section then reads the state every
//! [`POLL_INTERVAL`] until the compaction ends.

use std::time::Duration;

use iced::widget::{column, row, text};
use iced::{Alignment, Element, Task};
use uplink_proto::agent::{
    CompactionOutcome, CompactionPhase, CompactionRun, CompactionTrigger, CompactionView,
};

use super::client::{Failure, SettingsClient};
use super::form::{action, error_line, hint, panel};
use crate::format::format_size;
use crate::shell::ctx::{AppCtx, ViewCtx};
use crate::theme::ButtonKind;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const COMPACT_FAILED: &str = "Could not compact the database";

#[derive(Debug, Clone)]
pub enum Message {
    Loaded(Result<CompactionView, Failure>),
    Compact,
    Started(Result<CompactionView, Failure>),
    Poll,
}

#[derive(Debug, Default)]
pub struct State {
    view: Option<CompactionView>,
    /// A compact request is on its way.
    requesting: bool,
    /// A poll is scheduled, so a reload does not start a second chain.
    polling: bool,
}

impl State {
    pub fn load(&mut self, client: &SettingsClient) -> Task<Message> {
        Task::perform(client.clone().compaction(), Message::Loaded)
    }

    pub fn update(
        &mut self,
        message: Message,
        client: &SettingsClient,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        match message {
            Message::Loaded(Ok(view)) => {
                self.view = Some(view);
                return self.poll_while_running();
            }
            Message::Loaded(Err(failure)) => {
                tracing::debug!(error = %failure.message(), "loading the compaction state failed");
                self.view = None;
            }
            Message::Compact => {
                if self.can_compact() {
                    self.requesting = true;
                    return Task::perform(client.clone().compact_store(), Message::Started);
                }
            }
            Message::Started(result) => {
                self.requesting = false;
                match result {
                    Ok(view) => {
                        self.view = Some(view);
                        return self.poll_while_running();
                    }
                    Err(failure) => {
                        tracing::warn!(error = %failure.message(), "starting a database compaction failed");
                        ctx.toast_failure(COMPACT_FAILED, &failure);
                    }
                }
            }
            Message::Poll => {
                self.polling = false;
                return self.load(client);
            }
        }
        Task::none()
    }

    fn running(&self) -> Option<CompactionPhase> {
        self.view.as_ref()?.running.map(|running| running.phase)
    }

    fn can_compact(&self) -> bool {
        self.view.is_some() && self.running().is_none() && !self.requesting
    }

    fn poll_while_running(&mut self) -> Task<Message> {
        if self.running().is_none() || self.polling {
            return Task::none();
        }
        self.polling = true;
        Task::perform(async { tokio::time::sleep(POLL_INTERVAL).await }, |()| {
            Message::Poll
        })
    }

    /// The section, or nothing while the service has not told its state.
    pub fn view<'a>(&'a self, ctx: &ViewCtx) -> Option<Element<'a, Message>> {
        let p = ctx.palette;
        let view = self.view.as_ref()?;
        let mut body = column![
            text(format!("Database file: {}", format_size(view.file_bytes)))
                .size(13)
                .color(p.text),
            hint(reclaim_text(view.reclaims_free_space), p),
        ]
        .spacing(8);
        if let Some(phase) = self.running() {
            body = body.push(hint(phase_text(phase), p));
        } else if let Some(last) = &view.last {
            let (line, problem) = outcome_text(last);
            body = body.push(if problem {
                error_line(line, p)
            } else {
                hint(line, p)
            });
        }
        let label = if self.running().is_some() || self.requesting {
            "Compacting..."
        } else {
            "Compact database"
        };
        body = body.push(
            column![
                row![action(
                    label,
                    self.can_compact().then_some(Message::Compact),
                    ButtonKind::Ghost,
                    p,
                )]
                .align_y(Alignment::Center),
                hint(
                    "Rewrites the database file without its unused space. Needs free disk space \
                     of about twice the file size. New readings wait until it finishes, which can \
                     take a few minutes for a large database.",
                    p,
                ),
            ]
            .spacing(4),
        );
        Some(panel("Database", body, p))
    }
}

fn reclaim_text(reclaims: bool) -> &'static str {
    if reclaims {
        "History cleanup returns the space it frees to the disk."
    } else {
        "History cleanup reuses the space it frees but cannot return it to the disk until the \
         database is compacted once."
    }
}

fn phase_text(phase: CompactionPhase) -> &'static str {
    match phase {
        CompactionPhase::Waiting => "Waiting for pending writes to finish.",
        CompactionPhase::Checking => "Checking the free disk space.",
        CompactionPhase::Compacting => {
            "Compacting the database. New readings wait until it finishes."
        }
        CompactionPhase::Finishing => "Writing the compacted database back to its file.",
    }
}

/// The last outcome in words, and whether it is a problem the user should act on.
fn outcome_text(run: &CompactionRun) -> (String, bool) {
    let at_start = run.trigger == CompactionTrigger::Startup;
    let not_compacted = if at_start {
        "Not compacted when the service started"
    } else {
        "Not compacted"
    };
    match &run.outcome {
        CompactionOutcome::Compacted {
            bytes_before,
            bytes_after,
            ..
        } => (
            format!(
                "{}: {} to {}.",
                if at_start {
                    "Compacted when the service started"
                } else {
                    "Compacted"
                },
                format_size(Some(*bytes_before)),
                format_size(Some(*bytes_after))
            ),
            false,
        ),
        CompactionOutcome::TooLarge { limit_bytes, .. } => (
            format!(
                "{not_compacted}: the file is over {}, the most the service compacts by itself. \
                 Compact it here instead.",
                format_size(Some(*limit_bytes))
            ),
            false,
        ),
        CompactionOutcome::LowDisk {
            needed_bytes,
            available_bytes: Some(available),
        } => (
            format!(
                "{not_compacted}: compacting needs {} of free disk space and {} is free. Free up \
                 disk space and try again.",
                format_size(Some(*needed_bytes)),
                format_size(Some(*available))
            ),
            true,
        ),
        CompactionOutcome::LowDisk {
            available_bytes: None,
            ..
        } => (
            format!("{not_compacted}: the free disk space could not be read. Try again later."),
            true,
        ),
        CompactionOutcome::Failed { .. } => (
            format!("{COMPACT_FAILED}. Check the service log and try again."),
            true,
        ),
    }
}

#[cfg(test)]
mod tests {
    use uplink_proto::agent::CompactionProgress;

    use super::*;
    use crate::features::settings::testing;

    fn fixture() -> (tokio::runtime::Runtime, SettingsClient, AppCtx) {
        let (runtime, ctx) = testing::ctx();
        let client = SettingsClient::new(ctx.host.clone());
        (runtime, client, ctx)
    }

    fn running(phase: CompactionPhase) -> CompactionView {
        CompactionView {
            running: Some(CompactionProgress {
                phase,
                started_at_ms: 1,
            }),
            ..CompactionView::default()
        }
    }

    fn run(trigger: CompactionTrigger, outcome: CompactionOutcome) -> CompactionRun {
        CompactionRun {
            trigger,
            finished_at_ms: 1,
            outcome,
        }
    }

    #[test]
    fn compacting_is_offered_once_loaded_and_not_while_one_runs() {
        let (_rt, client, mut ctx) = fixture();
        let mut state = State::default();
        assert!(!state.can_compact(), "nothing known yet");

        let _ = state.update(
            Message::Loaded(Ok(CompactionView::default())),
            &client,
            &mut ctx,
        );
        assert!(state.can_compact());
        assert!(!state.polling, "nothing to follow while idle");

        let _ = state.update(Message::Compact, &client, &mut ctx);
        assert!(state.requesting);
        assert!(!state.can_compact(), "one request at a time");

        let _ = state.update(
            Message::Started(Ok(running(CompactionPhase::Waiting))),
            &client,
            &mut ctx,
        );
        assert!(!state.requesting);
        assert!(state.polling, "a running compaction is followed");
        assert!(!state.can_compact());

        let _ = state.update(Message::Poll, &client, &mut ctx);
        assert!(!state.polling);
        let _ = state.update(
            Message::Loaded(Ok(running(CompactionPhase::Compacting))),
            &client,
            &mut ctx,
        );
        assert!(state.polling);
        let _ = state.update(
            Message::Loaded(Ok(running(CompactionPhase::Finishing))),
            &client,
            &mut ctx,
        );
        assert!(state.polling, "a reload does not start a second poll");

        let _ = state.update(Message::Poll, &client, &mut ctx);
        let _ = state.update(
            Message::Loaded(Ok(CompactionView::default())),
            &client,
            &mut ctx,
        );
        assert!(!state.polling, "polling stops once it ends");
        assert!(state.can_compact());
    }

    #[test]
    fn a_refused_request_toasts_and_leaves_the_button_available() {
        let (_rt, client, mut ctx) = fixture();
        ctx.can_request_elevation = true;
        let mut state = State::default();
        let _ = state.update(
            Message::Loaded(Ok(CompactionView::default())),
            &client,
            &mut ctx,
        );
        let _ = state.update(Message::Compact, &client, &mut ctx);
        let _ = state.update(Message::Started(Err(Failure::Denied)), &client, &mut ctx);
        let toasts: Vec<_> = ctx.toasts.options().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].title.as_deref(), Some(COMPACT_FAILED));
        assert!(
            toasts[0].action.is_some(),
            "the elevation action is offered"
        );
        assert!(state.can_compact());
    }

    #[test]
    fn skipped_and_failed_compactions_say_why_and_what_to_do() {
        let gib = 1024 * 1024 * 1024;
        let (low, problem) = outcome_text(&run(
            CompactionTrigger::Request,
            CompactionOutcome::LowDisk {
                needed_bytes: 2 * gib,
                available_bytes: Some(gib),
            },
        ));
        assert_eq!(
            low,
            "Not compacted: compacting needs 2.0 GiB of free disk space and 1.0 GiB is free. \
             Free up disk space and try again."
        );
        assert!(problem);

        let (large, problem) = outcome_text(&run(
            CompactionTrigger::Startup,
            CompactionOutcome::TooLarge {
                file_bytes: gib,
                limit_bytes: 256 * 1024 * 1024,
            },
        ));
        assert!(
            large.starts_with("Not compacted when the service started: the file is over 256.0 MiB"),
            "{large}"
        );
        assert!(!problem);

        let (failed, problem) = outcome_text(&run(
            CompactionTrigger::Request,
            CompactionOutcome::Failed {
                message: "sqlite error: disk I/O error".into(),
            },
        ));
        assert_eq!(
            failed,
            "Could not compact the database. Check the service log and try again."
        );
        assert!(!failed.contains("sqlite"), "no technical text");
        assert!(problem);

        let (done, problem) = outcome_text(&run(
            CompactionTrigger::Startup,
            CompactionOutcome::Compacted {
                bytes_before: 2 * gib,
                bytes_after: gib,
                took_ms: 1,
            },
        ));
        assert_eq!(
            done,
            "Compacted when the service started: 2.0 GiB to 1.0 GiB."
        );
        assert!(!problem);
    }
}
