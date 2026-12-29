//! Decides, before the user clicks, who would run an action and which prompt the system would
//! show. Nothing here performs I/O except [`UacPolicy::read`]; every machine fact is injected so
//! the table is tested on every host.

use std::sync::Arc;

use uplink_core::entity_policy::{
    OsFlavor, PathEnv, PathPolicy, ProcessFacts, ProcessPolicy, ServiceOp, ServicePolicy, Verdict,
};
use uplink_core::flatpak::Flatpak;
use uplink_osops::path::LocalPath;
use uplink_proto::actions::{ActionCapabilities, Availability, ForceDeleteFallback, KillMode};

use super::messages::{HELPER_MISSING, NOT_CONNECTED, UAC_REFUSES};
use super::target::{EntityTarget, EntityVerb};
use crate::platform::elevation::AdminAccess;

/// Who runs the action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// This app, with the signed-in user's own rights.
    Local,
    /// The Arcane Uplink service, directly.
    Agent,
    /// The service, through a per-action administrator prompt (Windows, unelevated app).
    ElevatedHelper,
    Unavailable {
        reason: String,
    },
}

impl Route {
    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable { .. })
    }
}

/// The prompt the system shows before the action runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    None,
    /// Windows asks an administrator to approve.
    UacConsent,
    /// Windows asks for an administrator's password; the action runs as that administrator.
    UacCredentials,
    Polkit,
}

/// What a plan says about one action on one target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionPlan {
    pub route: Route,
    pub verdict: Verdict,
    pub approval: Approval,
}

impl ActionPlan {
    /// The same plan through the privileged route, for retrying after a local denial.
    pub fn is_privileged(&self) -> bool {
        matches!(self.route, Route::Agent | Route::ElevatedHelper)
    }
}

/// The Windows settings that decide whether an administrator prompt can ever succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UacPolicy {
    /// `EnableLUA`: with 0, nothing prompts and a standard user stays standard.
    pub enable_lua: bool,
    /// `ConsentPromptBehaviorUser`: 0 denies every request from a standard user automatically.
    pub consent_prompt_behavior_user: u32,
}

impl Default for UacPolicy {
    fn default() -> Self {
        Self {
            enable_lua: true,
            consent_prompt_behavior_user: 3,
        }
    }
}

impl UacPolicy {
    /// Whether a standard user can never get a prompt answered.
    pub fn refuses_standard_user(&self) -> bool {
        !self.enable_lua || self.consent_prompt_behavior_user == 0
    }

    /// Reads the policy; missing values keep the Windows defaults.
    pub fn read() -> Self {
        #[cfg(windows)]
        {
            let default = Self::default();
            Self {
                enable_lua: read_policy_dword("EnableLUA").map_or(default.enable_lua, |v| v != 0),
                consent_prompt_behavior_user: read_policy_dword("ConsentPromptBehaviorUser")
                    .unwrap_or(default.consent_prompt_behavior_user),
            }
        }
        #[cfg(not(windows))]
        {
            Self::default()
        }
    }
}

#[cfg(windows)]
fn read_policy_dword(name: &str) -> Option<u32> {
    use windows::core::{w, HSTRING};
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};

    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let name = HSTRING::from(name);
    // SAFETY: `value` is a writable u32 of the size passed.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System"),
            &name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(value)
}

/// What the signed-in user may do without anyone's approval.
pub trait Ownership: Send + Sync {
    /// The user owns the path (or may delete it) without administrator rights.
    fn can_delete(&self, path: &LocalPath) -> bool;
    /// The user may end the process without administrator rights.
    fn can_end(&self, pid: u32) -> bool;
}

/// Machine facts a plan depends on.
#[derive(Debug, Clone)]
pub struct PlanEnv {
    pub os: OsFlavor,
    pub access: AdminAccess,
    pub uac: UacPolicy,
    /// `None` while the service is not connected.
    pub capabilities: Option<ActionCapabilities>,
    /// The per-action helper is installed beside the app.
    pub helper_available: bool,
    pub paths: PathEnv,
    /// This app's process id, which the policy never lets the app end.
    pub own_pid: u32,
    /// Inside a Flatpak. The app's process ids and paths are then the sandbox's, not the
    /// computer's, so nothing runs as [`Route::Local`] and `own_pid` matches no process; the
    /// service sees this app's real process id and guards it.
    pub sandboxed: bool,
}

impl PlanEnv {
    pub fn current() -> Self {
        let os = OsFlavor::current();
        let profile = dirs::home_dir().map(|home| home.to_string_lossy().into_owned());
        Self {
            os,
            access: AdminAccess::current(),
            uac: UacPolicy::read(),
            capabilities: None,
            helper_available: cfg!(windows)
                && crate::platform::elevated_request::ElevatedHelperLauncher::beside_this_app(
                    crate::platform::elevated_request::ACTION_WAIT_LIMIT,
                )
                .is_ok(),
            paths: PathEnv::for_os(os).with_current_profile(profile),
            own_pid: std::process::id(),
            sandboxed: Flatpak::is_active(),
        }
    }
}

/// Turns a target and a verb into an [`ActionPlan`].
#[derive(Clone)]
pub struct Planner {
    pub env: PlanEnv,
    ownership: Arc<dyn Ownership>,
}

impl std::fmt::Debug for Planner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Planner").field("env", &self.env).finish()
    }
}

impl Planner {
    pub fn new(env: PlanEnv, ownership: Arc<dyn Ownership>) -> Self {
        Self { env, ownership }
    }

    pub fn plan(&self, target: &EntityTarget, verb: &EntityVerb) -> ActionPlan {
        let verdict = self.verdict(target, verb);
        if self.is_local(target, verb) {
            return ActionPlan {
                route: Route::Local,
                verdict,
                approval: Approval::None,
            };
        }
        let (route, approval) = self.privileged_route(verb);
        ActionPlan {
            route,
            verdict,
            approval,
        }
    }

    /// The plan with the local route skipped, for retrying after the user's own rights fell short.
    pub fn plan_privileged(&self, target: &EntityTarget, verb: &EntityVerb) -> ActionPlan {
        let (route, approval) = self.privileged_route(verb);
        ActionPlan {
            route,
            verdict: self.verdict(target, verb),
            approval,
        }
    }

    fn is_local(&self, target: &EntityTarget, verb: &EntityVerb) -> bool {
        if self.env.sandboxed {
            return false;
        }
        match (verb, target) {
            (EntityVerb::EndProcess(_), EntityTarget::Process(process)) => {
                self.ownership.can_end(process.pid)
            }
            (
                EntityVerb::DeletePermanently | EntityVerb::FindLockHolders { all_users: false },
                EntityTarget::Paths(paths),
            ) => self.owns_all(paths),
            (EntityVerb::ForceDelete(choice), EntityTarget::Paths(paths)) => {
                choice.fallback == ForceDeleteFallback::Report
                    && choice.stop_services.is_empty()
                    && self.owns_all(paths)
                    && choice
                        .terminate
                        .iter()
                        .all(|holder| self.ownership.can_end(holder.pid))
            }
            _ => false,
        }
    }

    fn owns_all(&self, paths: &[LocalPath]) -> bool {
        !paths.is_empty() && paths.iter().all(|path| self.ownership.can_delete(path))
    }

    fn privileged_route(&self, verb: &EntityVerb) -> (Route, Approval) {
        let unavailable = |reason: &str| {
            (
                Route::Unavailable {
                    reason: reason.to_owned(),
                },
                Approval::None,
            )
        };
        let Some(capabilities) = &self.env.capabilities else {
            return unavailable(NOT_CONNECTED);
        };
        if let Some(reason) = Self::availability(capabilities, verb).reason() {
            return unavailable(reason);
        }
        if !self.env.os.is_windows() {
            return (Route::Agent, Approval::Polkit);
        }
        match self.env.access {
            AdminAccess::Elevated => (Route::Agent, Approval::None),
            AdminAccess::Administrator | AdminAccess::Standard | AdminAccess::Unsupported => {
                let standard = self.env.access != AdminAccess::Administrator;
                if standard && self.env.uac.refuses_standard_user() {
                    return unavailable(UAC_REFUSES);
                }
                if !self.env.helper_available {
                    return unavailable(HELPER_MISSING);
                }
                let approval = if standard {
                    Approval::UacCredentials
                } else {
                    Approval::UacConsent
                };
                (Route::ElevatedHelper, approval)
            }
        }
    }

    fn availability<'a>(
        capabilities: &'a ActionCapabilities,
        verb: &EntityVerb,
    ) -> &'a Availability {
        match verb {
            EntityVerb::EndProcess(KillMode::Graceful)
                if !capabilities.graceful_kill.is_available() =>
            {
                &capabilities.graceful_kill
            }
            EntityVerb::EndProcess(_) => &capabilities.kill_process,
            EntityVerb::StopService | EntityVerb::StartService | EntityVerb::RestartService => {
                &capabilities.control_service
            }
            EntityVerb::DeletePermanently => &capabilities.delete_paths,
            EntityVerb::FindLockHolders { .. } => &capabilities.find_lock_holders,
            EntityVerb::ForceDelete(choice)
                if choice.fallback == ForceDeleteFallback::DeleteAtRestart
                    && !capabilities.delete_at_restart.is_available() =>
            {
                &capabilities.delete_at_restart
            }
            EntityVerb::ForceDelete(_) => &capabilities.force_delete,
            EntityVerb::MeasureFolder => &capabilities.measure_tree,
        }
    }

    /// The safety policy's answer, for display; the executors check again.
    fn verdict(&self, target: &EntityTarget, verb: &EntityVerb) -> Verdict {
        let env = &self.env;
        match (verb, target) {
            (EntityVerb::EndProcess(_), EntityTarget::Process(process)) => {
                let facts = ProcessFacts {
                    pid: process.pid,
                    name: process.name.clone(),
                    exe_path: process.exe_path.clone(),
                    is_self_app: !env.sandboxed && process.pid == env.own_pid,
                    ..ProcessFacts::default()
                };
                ProcessPolicy::check(&facts, &env.paths, env.os)
            }
            (
                EntityVerb::StopService | EntityVerb::StartService | EntityVerb::RestartService,
                EntityTarget::Service { name, .. },
            ) => {
                let op = match verb {
                    EntityVerb::StopService => ServiceOp::Stop,
                    EntityVerb::StartService => ServiceOp::Start,
                    _ => ServiceOp::Restart,
                };
                ServicePolicy::check(name, op, env.os)
            }
            (
                EntityVerb::DeletePermanently | EntityVerb::ForceDelete(_),
                EntityTarget::Paths(paths),
            ) => Self::strictest(
                paths
                    .iter()
                    .map(|path| PathPolicy::check_normal(path.normal(), &env.paths)),
            ),
            _ => Verdict::Allowed,
        }
    }

    /// Denied beats Warn beats Allowed; the first of the strictest kind wins.
    fn strictest(verdicts: impl Iterator<Item = Verdict>) -> Verdict {
        let mut result = Verdict::Allowed;
        for verdict in verdicts {
            if verdict.is_denied() {
                return verdict;
            }
            if result.is_allowed() {
                result = verdict;
            }
        }
        result
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashSet;

    use uplink_proto::actions::{ProcessStart, ProcessTarget};

    use super::*;
    use crate::entity::target::ForceDeleteChoice;

    /// Owns exactly the paths and processes it was given.
    #[derive(Default)]
    pub struct FakeOwnership {
        pub paths: HashSet<String>,
        pub pids: HashSet<u32>,
    }

    impl Ownership for FakeOwnership {
        fn can_delete(&self, path: &LocalPath) -> bool {
            self.paths.contains(path.as_str())
        }

        fn can_end(&self, pid: u32) -> bool {
            self.pids.contains(&pid)
        }
    }

    pub fn windows_path() -> LocalPath {
        LocalPath::parse(r"C:\Users\me\temp\a.txt").unwrap_or_else(|_| {
            LocalPath::parse("/home/me/a.txt").expect("a local path parses on this host")
        })
    }

    fn env(os: OsFlavor, access: AdminAccess) -> PlanEnv {
        PlanEnv {
            os,
            access,
            uac: UacPolicy::default(),
            capabilities: Some(ActionCapabilities::all(Availability::Available)),
            helper_available: true,
            paths: PathEnv::for_os(os).with_current_profile(Some(match os {
                OsFlavor::Windows => r"C:\Users\me".into(),
                OsFlavor::Linux => "/home/me".into(),
            })),
            own_pid: 1,
            sandboxed: false,
        }
    }

    fn planner(env: PlanEnv, owned: &[&LocalPath]) -> Planner {
        let ownership = FakeOwnership {
            paths: owned.iter().map(|p| p.as_str().to_owned()).collect(),
            pids: HashSet::from([50]),
        };
        Planner::new(env, Arc::new(ownership))
    }

    fn paths() -> EntityTarget {
        EntityTarget::Paths(vec![windows_path()])
    }

    fn process(pid: u32) -> EntityTarget {
        EntityTarget::Process(ProcessTarget {
            pid,
            start: ProcessStart::EpochSeconds(1),
            name: "x".into(),
            exe_path: None,
        })
    }

    #[test]
    fn an_owned_file_is_deleted_locally_without_a_prompt() {
        let path = windows_path();
        for (os, access) in [
            (OsFlavor::current(), AdminAccess::Standard),
            (OsFlavor::current(), AdminAccess::Elevated),
        ] {
            let plan =
                planner(env(os, access), &[&path]).plan(&paths(), &EntityVerb::DeletePermanently);
            assert_eq!(plan.route, Route::Local);
            assert_eq!(plan.approval, Approval::None);
        }
    }

    #[test]
    fn a_sandbox_runs_nothing_locally_and_matches_no_process_as_itself() {
        let mut env = env(OsFlavor::Linux, AdminAccess::Unsupported);
        env.sandboxed = true;
        env.own_pid = 50;
        let owned = windows_path();
        let planner = planner(env, &[&owned]);
        let choice = EntityVerb::ForceDelete(ForceDeleteChoice::default());
        for (target, verb) in [
            (process(50), EntityVerb::EndProcess(KillMode::Force)),
            (paths(), EntityVerb::DeletePermanently),
            (paths(), EntityVerb::FindLockHolders { all_users: false }),
            (paths(), choice),
        ] {
            assert_eq!(planner.plan(&target, &verb).route, Route::Agent, "{verb:?}");
        }
        let end = planner.plan(&process(50), &EntityVerb::EndProcess(KillMode::Force));
        assert_eq!(end.verdict, Verdict::Allowed, "not this app's pid");
    }

    #[test]
    fn a_path_the_user_does_not_own_goes_to_the_service_per_platform() {
        let verb = EntityVerb::DeletePermanently;
        let table = [
            (
                OsFlavor::Windows,
                AdminAccess::Elevated,
                Route::Agent,
                Approval::None,
            ),
            (
                OsFlavor::Windows,
                AdminAccess::Administrator,
                Route::ElevatedHelper,
                Approval::UacConsent,
            ),
            (
                OsFlavor::Windows,
                AdminAccess::Standard,
                Route::ElevatedHelper,
                Approval::UacCredentials,
            ),
            (
                OsFlavor::Linux,
                AdminAccess::Unsupported,
                Route::Agent,
                Approval::Polkit,
            ),
        ];
        for (os, access, route, approval) in table {
            let plan = planner(env(os, access), &[]).plan(&paths(), &verb);
            assert_eq!(
                (plan.route, plan.approval),
                (route, approval),
                "{os:?} {access:?}"
            );
        }
    }

    #[test]
    fn a_standard_user_who_windows_refuses_has_no_route() {
        for uac in [
            UacPolicy {
                enable_lua: true,
                consent_prompt_behavior_user: 0,
            },
            UacPolicy {
                enable_lua: false,
                consent_prompt_behavior_user: 3,
            },
        ] {
            let mut env = env(OsFlavor::Windows, AdminAccess::Standard);
            env.uac = uac;
            let plan = planner(env, &[]).plan(&paths(), &EntityVerb::DeletePermanently);
            assert_eq!(
                plan.route,
                Route::Unavailable {
                    reason: UAC_REFUSES.into()
                }
            );
        }
        let mut env = env(OsFlavor::Windows, AdminAccess::Administrator);
        env.uac.consent_prompt_behavior_user = 0;
        let plan = planner(env, &[]).plan(&paths(), &EntityVerb::DeletePermanently);
        assert_eq!(plan.route, Route::ElevatedHelper);
    }

    #[test]
    fn a_missing_helper_or_service_is_unavailable_with_its_reason() {
        let mut no_helper = env(OsFlavor::Windows, AdminAccess::Administrator);
        no_helper.helper_available = false;
        let plan = planner(no_helper, &[]).plan(&paths(), &EntityVerb::DeletePermanently);
        assert_eq!(
            plan.route,
            Route::Unavailable {
                reason: HELPER_MISSING.into()
            }
        );

        let mut offline = env(OsFlavor::Linux, AdminAccess::Unsupported);
        offline.capabilities = None;
        let plan = planner(offline, &[]).plan(&paths(), &EntityVerb::DeletePermanently);
        assert_eq!(
            plan.route,
            Route::Unavailable {
                reason: NOT_CONNECTED.into()
            }
        );

        let mut capped = env(OsFlavor::Linux, AdminAccess::Unsupported);
        capped.capabilities.as_mut().unwrap().delete_paths = Availability::unavailable("Off.");
        let plan = planner(capped, &[]).plan(&paths(), &EntityVerb::DeletePermanently);
        assert_eq!(
            plan.route,
            Route::Unavailable {
                reason: "Off.".into()
            }
        );
    }

    #[test]
    fn services_measures_and_all_user_holder_lookups_are_never_local() {
        let path = windows_path();
        let everything = planner(env(OsFlavor::Linux, AdminAccess::Unsupported), &[&path]);
        let service = EntityTarget::Service {
            name: "cups".into(),
            display_name: String::new(),
        };
        for verb in [
            EntityVerb::StopService,
            EntityVerb::StartService,
            EntityVerb::RestartService,
        ] {
            assert_eq!(everything.plan(&service, &verb).route, Route::Agent);
        }
        for verb in [
            EntityVerb::MeasureFolder,
            EntityVerb::FindLockHolders { all_users: true },
        ] {
            assert_eq!(
                everything.plan(&paths(), &verb).route,
                Route::Agent,
                "{verb:?}"
            );
        }
        assert_eq!(
            everything
                .plan(&paths(), &EntityVerb::FindLockHolders { all_users: false })
                .route,
            Route::Local
        );
    }

    #[test]
    fn processes_end_locally_only_when_the_user_may() {
        let planner = planner(env(OsFlavor::Linux, AdminAccess::Unsupported), &[]);
        let kill = EntityVerb::EndProcess(KillMode::Force);
        assert_eq!(planner.plan(&process(50), &kill).route, Route::Local);
        assert_eq!(planner.plan(&process(51), &kill).route, Route::Agent);
    }

    #[test]
    fn a_force_delete_is_local_only_for_the_users_own_holders() {
        let path = windows_path();
        let planner = planner(env(OsFlavor::Linux, AdminAccess::Unsupported), &[&path]);
        let holder = |pid| ProcessTarget {
            pid,
            start: ProcessStart::EpochSeconds(1),
            name: "h".into(),
            exe_path: None,
        };
        let own = EntityVerb::ForceDelete(ForceDeleteChoice {
            terminate: vec![holder(50)],
            ..ForceDeleteChoice::default()
        });
        let foreign = EntityVerb::ForceDelete(ForceDeleteChoice {
            terminate: vec![holder(50), holder(51)],
            ..ForceDeleteChoice::default()
        });
        assert_eq!(planner.plan(&paths(), &own).route, Route::Local);
        assert_eq!(planner.plan(&paths(), &foreign).route, Route::Agent);
    }

    #[test]
    fn the_safety_policy_verdict_is_part_of_the_plan() {
        let root = LocalPath::parse(if cfg!(windows) {
            r"C:\Windows\System32"
        } else {
            "/usr/bin"
        })
        .unwrap();
        let plan = planner(env(OsFlavor::current(), AdminAccess::Elevated), &[]).plan(
            &EntityTarget::Paths(vec![root]),
            &EntityVerb::DeletePermanently,
        );
        assert!(plan.verdict.is_denied());
    }
}
