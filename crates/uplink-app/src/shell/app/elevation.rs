//! Elevated relaunch and restart handling of the app.

use super::*;

impl App {
    /// Relaunches elevated, then exits once the new instance owns the single-instance socket.
    pub(super) fn elevate(&mut self) -> Task<Message> {
        if !self.ctx.can_request_elevation || self.relaunching != Relaunching::Idle {
            return Task::none();
        }
        self.relaunch_elevated(LaunchArgs::handover(
            Some(Destination::route(self.ctx.route)),
            std::process::id(),
        ))
    }

    /// Relaunches elevated at start when the "always run as administrator" setting asks for it.
    /// Runs once the single-instance guard is held, so a launch that only forwards to a running
    /// instance never prompts; a cancelled prompt leaves this launch running unelevated.
    pub(super) fn elevate_at_start(&mut self, admin: AdminAccess) -> Task<Message> {
        let wanted = startup::elevate_at_start(
            self.ctx.ui.run_elevated,
            admin,
            self.ctx.can_request_elevation,
        );
        if !wanted || self.relaunching != Relaunching::Idle {
            return Task::none();
        }
        HostLog::record(format_args!(
            "elevation: always run as administrator is on, relaunching"
        ));
        let launch = self.ctx.startup.args().clone();
        self.relaunch_elevated(launch.handing_over(std::process::id()))
    }

    /// Opens the UAC prompt on a blocking worker so the event loop keeps running meanwhile.
    pub(super) fn relaunch_elevated(&mut self, args: LaunchArgs) -> Task<Message> {
        self.relaunching = Relaunching::Prompting;
        let relaunch = self.relaunch;
        let args = args.to_args();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || relaunch(&args))
                    .await
                    .unwrap_or_else(|error| Err(ElevationError::Failed(error.to_string())))
            },
            |answer| Message::Relaunched(Arc::new(Mutex::new(Some(answer)))),
        )
    }

    pub(super) fn on_relaunched(
        &mut self,
        answer: &Mutex<Option<Result<ElevatedChild, ElevationError>>>,
    ) -> Task<Message> {
        let answer = answer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(answer) = answer else {
            return Task::none();
        };
        if self.relaunching != Relaunching::Prompting {
            return Task::none();
        }
        match answer {
            Ok(child) => {
                HostLog::record(format_args!(
                    "elevation: relaunched as administrator (pid {:?})",
                    child.pid()
                ));
                self.relaunching = Relaunching::HandingOver(RelaunchKind::Elevate);
                single_instance::hand_over(&mut self.ctx, move || child.is_running())
                    .map(Message::Handover)
            }
            Err(ElevationError::Cancelled) => {
                self.relaunching = Relaunching::Idle;
                self.ctx
                    .toast(ToastOptions::info("Administrator request was cancelled"));
                self.release_held_start()
            }
            Err(ElevationError::Failed(reason)) => {
                self.relaunching = Relaunching::Idle;
                HostLog::record(format_args!("elevation: relaunch failed: {reason}"));
                self.ctx.toast(
                    ToastOptions::error(ELEVATION_FAILED).title("Could not run as administrator"),
                );
                self.release_held_start()
            }
        }
    }

    /// Starts a new instance on the current route and exits once it owns the single-instance
    /// socket. The configuration is written first so the new instance reads every change.
    pub(super) fn restart_now(&mut self) -> Task<Message> {
        self.restart_prompt = None;
        if self.relaunching != Relaunching::Idle {
            return Task::none();
        }
        self.ctx.config.flush();
        self.widgets.flush();
        let args =
            LaunchArgs::handover(Some(Destination::route(self.ctx.route)), std::process::id())
                .to_args();
        match (self.restart)(&args) {
            Ok(mut child) => {
                HostLog::record(format_args!(
                    "restart: started a new instance (pid {:?})",
                    child.pid()
                ));
                self.relaunching = Relaunching::HandingOver(RelaunchKind::Restart);
                single_instance::hand_over(&mut self.ctx, move || child.is_running())
                    .map(Message::Handover)
            }
            Err(error) => {
                self.forget_hidden_window();
                HostLog::record(format_args!(
                    "restart: could not start a new instance: {error}"
                ));
                self.ctx
                    .toast(ToastOptions::error(RESTART_FAILED).title("Could not restart"));
                Task::none()
            }
        }
    }
}
