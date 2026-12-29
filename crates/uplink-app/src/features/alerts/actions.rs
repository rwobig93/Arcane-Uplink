//! Connection lifecycle, reloads and save handling of the alerts screen state.

use super::*;

impl State {
    pub(super) fn on_connected(&mut self, ctx: &mut AppCtx) -> Task<Message> {
        let _guard = ctx.runtime.enter();
        if let Some(id) = self.lifecycle_sub.take() {
            self.client.unsubscribe(id);
        }
        self.lifecycle_sub = self.client.subscribe_lifecycle(OWNER);
        Task::batch([
            self.reload_alerts(),
            self.reload_rules(),
            Task::perform(self.client.clone().channels(), Message::ChannelsLoaded),
            Task::perform(self.client.clone().quiet_hours(), Message::QuietHoursLoaded),
            // Names the targets of alerts stored without one.
            Task::perform(self.client.clone().target_options(), Message::TargetsLoaded),
        ])
    }

    pub(super) fn on_pillar(&mut self, event: PillarEvent) -> Task<Message> {
        if event.is_resync() {
            return self.reload_alerts();
        }
        if self.lifecycle_sub != Some(event.subscription) {
            return Task::none();
        }
        match StreamMessage::parse(&event.data) {
            StreamMessage::Event(Event::Fired(_) | Event::Resolved(_)) => self.reload_alerts(),
            _ => Task::none(),
        }
    }

    /// Records the outcome of a configuration read and returns its value.
    pub(super) fn accept<T>(&mut self, result: Result<T, Failure>) -> Option<T> {
        match result {
            Ok(value) => {
                self.availability = Availability::Ready;
                Some(value)
            }
            Err(failure) if failure.is_unavailable() || failure.is_denied() => {
                self.availability = Availability::Unavailable(failure.message());
                None
            }
            Err(failure) => {
                if self.availability != Availability::Ready {
                    self.availability = Availability::Error(failure.message());
                }
                None
            }
        }
    }

    pub(super) fn reload_rules(&self) -> Task<Message> {
        Task::batch([
            Task::perform(self.client.clone().rules(), Message::RulesLoaded),
            self.reload_rule_activity(),
        ])
    }

    pub(super) fn reload_rule_activity(&self) -> Task<Message> {
        Task::perform(
            self.client.clone().rule_activity(),
            Message::RuleActivityLoaded,
        )
    }

    /// Whether a metric rule's reading has not reported since the service
    /// started; unknown activity never flags a rule.
    pub fn rule_has_no_data(&self, rule: &Rule) -> bool {
        matches!(
            rule.kind,
            uplink_proto::alerts::RuleKind::MetricThreshold { .. }
        ) && self.rule_activity.as_ref().is_some_and(|all| {
            all.iter()
                .any(|a| a.rule_id == rule.id && a.last_matched_unix_ms.is_none())
        })
    }

    pub(super) fn reload_alerts(&self) -> Task<Message> {
        Task::perform(
            load_alerts(self.client.clone(), self.queries()),
            Message::AlertsLoaded,
        )
    }

    pub(super) fn reload_lookups(&self) -> Task<Message> {
        Task::batch([
            Task::perform(self.client.clone().series_options(), Message::SeriesLoaded),
            Task::perform(self.client.clone().app_options(), Message::AppsLoaded),
            Task::perform(self.client.clone().target_options(), Message::TargetsLoaded),
        ])
    }

    pub(super) fn sync_lookups(&mut self) {
        if let Some(editor) = &mut self.rule_editor {
            editor.sync_lookups(&self.lookups);
        }
    }

    pub(super) fn save_rule(&mut self) -> Task<Message> {
        let Some(editor) = &mut self.rule_editor else {
            return Task::none();
        };
        let Some(rule) = editor.begin_save() else {
            return Task::none();
        };
        Task::perform(self.client.clone().upsert_rule(rule), Message::RuleSaved)
    }

    pub(super) fn save_channel(&mut self) -> Task<Message> {
        let Some(form) = &mut self.channel_form else {
            return Task::none();
        };
        if !form.can_save() {
            return Task::none();
        }
        let config = form.begin_save();
        Task::perform(
            self.client.clone().upsert_channel(config),
            Message::ChannelSaved,
        )
    }

    pub(super) fn on_channel_saved(
        &mut self,
        result: Result<(), Failure>,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let Some(form) = &mut self.channel_form else {
            return Task::none();
        };
        let secret_follows = form.is_new() || form.mail_password_outdated();
        form.finish_save(result.clone());
        match result {
            Ok(()) => {
                let reload = Task::perform(self.client.clone().channels(), Message::ChannelsLoaded);
                let Some(command) = form.secret_command().filter(|_| secret_follows) else {
                    self.channel_form = None;
                    ctx.toast(ToastOptions::success("Channel saved"));
                    return reload;
                };
                // The secret belongs to the channel as just stored, so it follows the save; the
                // dialog closes once both have succeeded.
                form.mark_created();
                form.completing_create = true;
                form.secret_saving = true;
                form.secret_error = None;
                Task::batch([
                    reload,
                    Task::perform(
                        self.client.clone().configure(command),
                        Message::ChannelSecretSaved,
                    ),
                ])
            }
            Err(failure) => {
                ctx.toast_failure("Could not save the channel", &failure);
                Task::none()
            }
        }
    }

    pub(super) fn on_channel_secret_saved(
        &mut self,
        result: Result<(), Failure>,
        ctx: &mut AppCtx,
    ) -> Task<Message> {
        let Some(form) = &mut self.channel_form else {
            return Task::none();
        };
        form.secret_saving = false;
        form.clear_secret_input();
        let completing = std::mem::take(&mut form.completing_create);
        match result {
            Ok(()) if completing => {
                self.channel_form = None;
                ctx.toast(ToastOptions::success("Channel saved"));
            }
            Ok(()) => {
                form.secret_error = None;
                form.refresh_pending = true;
                form.apply(ChannelEdit::ReplaceSecret(false));
                ctx.toast(ToastOptions::success("Credentials saved"));
            }
            Err(failure) => {
                ctx.toast_failure("Could not save the credentials", &failure);
                form.secret_error = Some(failure);
                return Task::none();
            }
        }
        Task::perform(self.client.clone().channels(), Message::ChannelsLoaded)
    }

    pub(super) fn save_channel_secret(&mut self) -> Task<Message> {
        let Some(form) = &mut self.channel_form else {
            return Task::none();
        };
        let Some(command) = form.secret_command() else {
            return Task::none();
        };
        form.secret_saving = true;
        form.secret_error = None;
        Task::perform(
            self.client.clone().configure(command),
            Message::ChannelSecretSaved,
        )
    }

    /// Takes the stored-field display of an open channel form from a fresh channel list.
    pub(super) fn refresh_channel_form(&mut self) {
        let Some(form) = &mut self.channel_form else {
            return;
        };
        if !form.refresh_pending {
            return;
        }
        if let Some(view) = self
            .channels
            .iter()
            .find(|view| view.config.id == form.id())
        {
            form.refresh_from(view);
        }
    }

    pub(super) fn close_editors(&mut self) {
        if self.pending_delete.take().is_some() {
            return;
        }
        if self.snooze_dialog.take().is_some() {
            self.snooze_for = None;
            return;
        }
        if self.rule_editor.as_ref().is_some_and(|e| !e.is_saving()) {
            self.rule_editor = None;
        } else if self.channel_form.as_ref().is_some_and(|f| !f.is_saving()) {
            self.channel_form = None;
        } else if self.rule_editor.is_none() && self.channel_form.is_none() {
            self.detail = None;
        }
    }
}
