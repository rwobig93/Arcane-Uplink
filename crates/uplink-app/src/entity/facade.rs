//! The one object every screen uses to act on a process, service, file or folder.

use std::sync::Arc;

use iced::Task;
use uplink_host::ipc::HostHandle;
use uplink_proto::actions::{ActionCapabilities, ActionErrorCode, Availability};

use super::agent::{ActionsApi, ActionsClient};
use super::elevated::{ActionElevator, ElevatedActionLauncher};
use super::job::{JobEvent, JobFinish, JobHandle, JobRequest, JobRunner, PollTiming};
use super::local::LocalOwnership;
use super::messages::{ActionError, UPDATE_SERVICE};
use super::plan::{ActionPlan, PlanEnv, Planner, Route, UacPolicy};
use super::target::{EntityTarget, EntityVerb, JobOptions};
use crate::client::Failure;
use crate::platform::elevation::AdminAccess;

/// Capabilities and platform facts read together, applied with [`EntityActions::apply`].
#[derive(Debug, Clone)]
pub struct EntityFacts {
    pub capabilities: Option<ActionCapabilities>,
    pub uac: UacPolicy,
    pub access: AdminAccess,
}

/// Plans and runs entity actions. Cheap to clone; every clone shares the connection.
#[derive(Clone)]
pub struct EntityActions {
    runner: JobRunner,
    planner: Planner,
}

impl std::fmt::Debug for EntityActions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EntityActions")
    }
}

impl EntityActions {
    /// The real facade: the service over `host`, the signed-in user's own rights and, on
    /// Windows, the per-action administrator helper.
    pub fn new(host: Arc<HostHandle>) -> Self {
        let elevator = ElevatedActionLauncher::for_this_app()
            .ok()
            .map(|launcher| Arc::new(launcher) as Arc<dyn ActionElevator>);
        let env = PlanEnv::current();
        let paths = env.paths.clone();
        Self {
            runner: JobRunner {
                api: Arc::new(ActionsClient::new(host)),
                elevator,
                timing: PollTiming::default(),
                paths,
            },
            planner: Planner::new(env, Arc::new(LocalOwnership)),
        }
    }

    /// A facade over injected parts, for tests.
    pub fn with_parts(runner: JobRunner, planner: Planner) -> Self {
        Self { runner, planner }
    }

    pub fn api(&self) -> Arc<dyn ActionsApi> {
        self.runner.api.clone()
    }

    pub fn is_windows(&self) -> bool {
        self.planner.env.os.is_windows()
    }

    /// Reads what the service can do and what Windows would allow. Run it on connect and every
    /// few minutes while a screen that offers actions is visible.
    pub fn refresh(&self) -> Task<Box<EntityFacts>> {
        let api = self.runner.api.clone();
        Task::perform(
            async move {
                let capabilities = match api.capabilities().await {
                    Ok(capabilities) => Some(capabilities),
                    Err(Failure::Unsupported { .. }) => Some(ActionCapabilities::all(
                        Availability::unsupported(UPDATE_SERVICE),
                    )),
                    Err(_) => None,
                };
                let (uac, access) =
                    tokio::task::spawn_blocking(|| (UacPolicy::read(), AdminAccess::current()))
                        .await
                        .unwrap_or((UacPolicy::default(), AdminAccess::Unsupported));
                Box::new(EntityFacts {
                    capabilities,
                    uac,
                    access,
                })
            },
            |facts| facts,
        )
    }

    pub fn apply(&mut self, facts: EntityFacts) {
        let env = &mut self.planner.env;
        env.capabilities = facts.capabilities;
        env.uac = facts.uac;
        env.access = facts.access;
    }

    pub fn plan(&self, target: &EntityTarget, verb: &EntityVerb) -> ActionPlan {
        self.planner.plan(target, verb)
    }

    pub fn plan_privileged(&self, target: &EntityTarget, verb: &EntityVerb) -> ActionPlan {
        self.planner.plan_privileged(target, verb)
    }

    /// Whether a force delete may fall back to removing items at the next restart.
    pub fn offers_delete_at_restart(&self) -> bool {
        self.planner
            .env
            .capabilities
            .as_ref()
            .is_some_and(|caps| caps.delete_at_restart.is_available())
    }

    /// Starts the job. A plan whose policy verdict is Denied, or whose route is unavailable,
    /// finishes at once with the reason and runs nothing.
    pub fn start(
        &self,
        plan: &ActionPlan,
        target: EntityTarget,
        verb: EntityVerb,
        options: JobOptions,
    ) -> (JobHandle, Task<JobEvent>) {
        let handle = JobRunner::handle_for(&plan.route);
        let refusal = match (&plan.verdict, &plan.route) {
            (verdict, _) if verdict.is_denied() && verb.changes_machine() => {
                Some(ActionError::new(
                    ActionErrorCode::Protected,
                    verdict.reason().unwrap_or_default().to_owned(),
                ))
            }
            (_, Route::Unavailable { reason }) => Some(ActionError::new(
                ActionErrorCode::Unsupported,
                reason.clone(),
            )),
            _ => None,
        };
        if let Some(error) = refusal {
            let finished = JobEvent::Finished(Box::new(JobFinish {
                target,
                verb,
                result: Err(error),
            }));
            return (handle, Task::done(finished));
        }
        let runner = self.runner.clone();
        let request = JobRequest {
            target,
            verb,
            route: plan.route.clone(),
            options,
        };
        let running = handle.clone();
        let stream = iced::stream::channel(32, async move |mut out| {
            runner.run(request, running, &mut out).await;
        });
        (handle, Task::stream(stream))
    }

    /// Asks the job's route to stop it. Nothing is sent while the approval prompt is up.
    pub fn cancel(&self, job: &JobHandle) -> Task<()> {
        if !job.can_cancel() {
            return Task::none();
        }
        let (api, job) = (self.runner.api.clone(), job.clone());
        Task::perform(async move { job.cancel(&*api).await }, |()| ())
    }
}
