//! Windows Service host (`windows-service` 0.8) plus dev install/uninstall.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{bail, Context};
use tokio::sync::mpsc;
use uplink_core::build_identity::BuildIdentity;
use uplink_core::collector::PrivilegeMode;
use uplink_proto::agent::LogLevel;
use uplink_proto::transport::{PlatformTransport, TransportOptions};
use windows::core::BOOL;
use windows::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, WinBuiltinAdministratorsSid, PSID,
    SECURITY_MAX_SID_SIZE,
};
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

use crate::alerts::secrets::default_secret_store;
use crate::authz::platform_authorizer;
use crate::cli::RunOptions;
use crate::fatal_log;
use crate::host::AgentHost;
use crate::logging::{self, LoggingConfig};
use crate::run::{endpoint, runtime};
use crate::runtime::{PillarFactories, Runtime, RuntimeConfig};
use crate::secure_dir;
use crate::shutdown::{ShutdownSignal, StopReason};
use crate::updates::install_windows::{DetachedSpawner, LaunchPlan, ProcessSpawner};

pub const SERVICE_NAME: &str = BuildIdentity::current().windows_service;
pub const SERVICE_DISPLAY_NAME: &str = BuildIdentity::current().windows_service_display;
const SERVICE_DESCRIPTION: &str =
    "Arcane Uplink privileged monitoring agent (resources, installs, network, reachability).";

static RUN_OPTIONS: OnceLock<RunOptions> = OnceLock::new();

define_windows_service!(ffi_service_main, service_main);

/// Hands the process to the Service Control Manager. Only works when the SCM
/// started the process.
pub fn run(options: RunOptions) -> anyhow::Result<()> {
    let _ = RUN_OPTIONS.set(options);
    service_dispatcher::start(SERVICE_NAME, ffi_service_main).context(
        "failed to connect to the Service Control Manager (the `service` command must be launched by the SCM; use `console` for development)",
    )
}

enum Control {
    Stop,
    Pause,
    Continue,
}

fn service_main(_arguments: Vec<OsString>) {
    let options = RUN_OPTIONS.get().cloned().unwrap_or_default();
    if let Err(err) = run_service(options) {
        tracing::error!(error = %format!("{err:#}"), "agent service failed");
    }
}

fn set_status(
    handle: &ServiceStatusHandle,
    state: ServiceState,
    accept: ServiceControlAccept,
    exit_code: ServiceExitCode,
    wait_hint: Duration,
) -> anyhow::Result<()> {
    set_status_at(handle, state, accept, exit_code, wait_hint, 0)
}

fn set_status_at(
    handle: &ServiceStatusHandle,
    state: ServiceState,
    accept: ServiceControlAccept,
    exit_code: ServiceExitCode,
    wait_hint: Duration,
    checkpoint: u32,
) -> anyhow::Result<()> {
    handle
        .set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code,
            checkpoint,
            wait_hint,
            process_id: None,
        })
        .context("SetServiceStatus failed")
}

fn run_service(options: RunOptions) -> anyhow::Result<()> {
    let (control_tx, mut control_rx) = mpsc::unbounded_channel();
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::Preshutdown => {
            let _ = control_tx.send(Control::Stop);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Pause => {
            let _ = control_tx.send(Control::Pause);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Continue => {
            let _ = control_tx.send(Control::Continue);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let handle = service_control_handler::register(SERVICE_NAME, handler)
        .context("registering service control handler")?;
    set_status(
        &handle,
        ServiceState::StartPending,
        ServiceControlAccept::empty(),
        ServiceExitCode::Win32(0),
        Duration::from_secs(15),
    )?;

    let result = serve(&handle, options, &mut control_rx);
    set_status(
        &handle,
        ServiceState::Stopped,
        ServiceControlAccept::empty(),
        stopped_exit_code(&result),
        Duration::ZERO,
    )?;
    result.map(|_| ())
}

/// Keeps the SCM told that the service is still starting while a slow start
/// step (such as a database repair) runs: each report moves the checkpoint on
/// and renews the wait hint. Stops reporting when dropped.
struct StartProgress {
    task: tokio::task::JoinHandle<()>,
}

impl StartProgress {
    const INTERVAL: Duration = Duration::from_secs(5);
    const WAIT_HINT: Duration = Duration::from_secs(30);

    fn begin(handle: ServiceStatusHandle) -> Self {
        let task = tokio::spawn(async move {
            let mut checkpoint = 1;
            loop {
                tokio::time::sleep(Self::INTERVAL).await;
                let reported = set_status_at(
                    &handle,
                    ServiceState::StartPending,
                    ServiceControlAccept::empty(),
                    ServiceExitCode::Win32(0),
                    Self::WAIT_HINT,
                    checkpoint,
                );
                if let Err(err) = reported {
                    tracing::warn!(error = %format!("{err:#}"), "reporting start progress failed");
                }
                checkpoint += 1;
            }
        });
        Self { task }
    }

    /// Ends the reports, so none can follow the `Running` status.
    async fn finish(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for StartProgress {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// How `serve` ended.
struct ServeOutcome {
    reason: StopReason,
    /// A helper process was started that brings the service back after it
    /// stops (only ever true for a requested restart).
    restart_helper_started: bool,
}

/// The exit code reported with `Stopped`. A requested restart whose helper
/// started is a clean stop, so the SCM counts no failure and runs no recovery
/// action. Without a helper, the non-zero code is a failure the SCM recovery
/// actions restart, which is how a restart request comes back.
fn stopped_exit_code(result: &anyhow::Result<ServeOutcome>) -> ServiceExitCode {
    match result {
        Ok(ServeOutcome {
            reason: StopReason::Terminated,
            ..
        }) => ServiceExitCode::Win32(0),
        Ok(ServeOutcome {
            restart_helper_started: true,
            ..
        }) => ServiceExitCode::Win32(0),
        Ok(outcome) => ServiceExitCode::ServiceSpecific(u32::from(outcome.reason.exit_code())),
        // The recovery actions restart on any non-zero exit code, so a start
        // that a restart cannot fix (a database from a newer version) stops
        // cleanly instead of restarting every minute; the log says why.
        Err(err)
            if crate::shutdown::failure_exit_code(err)
                == crate::shutdown::UNRECOVERABLE_EXIT_CODE =>
        {
            ServiceExitCode::Win32(0)
        }
        Err(err) => {
            ServiceExitCode::ServiceSpecific(u32::from(crate::shutdown::failure_exit_code(err)))
        }
    }
}

/// Starts the restart helper. Returns whether it started; on failure the
/// caller falls back to the SCM recovery actions.
fn start_restart_helper(spawner: &dyn ProcessSpawner, plan: &LaunchPlan) -> bool {
    match spawner.spawn(plan) {
        Ok(_) => true,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "restart helper could not start; falling back to the service recovery actions"
            );
            false
        }
    }
}

fn restart_helper_plan(log_dir: &Path) -> LaunchPlan {
    let system_root =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()));
    LaunchPlan::service_restart(&system_root, log_dir)
}

fn secure_log_dir(options: &RunOptions) -> anyhow::Result<PathBuf> {
    match &options.log_dir {
        Some(dir) => {
            secure_dir::ensure_secure_directory(dir)
                .with_context(|| format!("securing log directory {}", dir.display()))?;
            Ok(dir.clone())
        }
        None => secure_dir::ensure_secure_data_folder(&["logs"])
            .context("securing the log folder in %ProgramData%"),
    }
}

fn serve(
    handle: &ServiceStatusHandle,
    options: RunOptions,
    control_rx: &mut mpsc::UnboundedReceiver<Control>,
) -> anyhow::Result<ServeOutcome> {
    // Refuse to run with file logging in an insecure location.
    let log_dir = secure_log_dir(&options)?;
    debug_assert_eq!(
        log_dir,
        options
            .log_dir
            .clone()
            .unwrap_or_else(logging::service_log_dir)
    );
    let (_guard, log_control) = logging::init(&LoggingConfig {
        stdout: false,
        log_dir: Some(log_dir.clone()),
        level: options.log_level.unwrap_or(LogLevel::Info),
    })?;

    runtime()?
        .block_on(async {
            let start_progress = StartProgress::begin(*handle);
            let endpoint = endpoint(&options);
            let transport = PlatformTransport::new(TransportOptions::default());
            let agent_runtime = Runtime::open(
                RuntimeConfig::resolve_with_override(
                    PrivilegeMode::Privileged,
                    options.data_dir.clone(),
                )?,
                default_secret_store()?,
            )
            .await?;
            let stop = ShutdownSignal::new();
            let builder = AgentHost::builder()
                .authorizer(platform_authorizer(None))
                .log_control(Arc::clone(&log_control))
                .shutdown(Arc::new(stop.clone()));
            let running = agent_runtime
                .start(builder, PillarFactories::platform(), &transport, &endpoint)
                .await?;
            start_progress.finish().await;
            let running_accept = ServiceControlAccept::STOP
                | ServiceControlAccept::SHUTDOWN
                | ServiceControlAccept::PAUSE_CONTINUE;
            set_status(
                handle,
                ServiceState::Running,
                running_accept,
                ServiceExitCode::Win32(0),
                Duration::ZERO,
            )?;
            tracing::info!(%endpoint, "agent service running");
            // After an update install: relaunch the UI where it was running.
            // Off the async path; never fails the service.
            tokio::task::spawn_blocking(
                crate::updates::install_windows::WindowsInstaller::on_service_start,
            );

            let reason = loop {
                let control = tokio::select! {
                    control = control_rx.recv() => control,
                    reason = stop.wait() => {
                        tracing::info!(?reason, "agent stop requested");
                        break reason;
                    }
                };
                match control {
                    Some(Control::Pause) => {
                        running.pause().await;
                        set_status(
                            handle,
                            ServiceState::Paused,
                            running_accept,
                            ServiceExitCode::Win32(0),
                            Duration::ZERO,
                        )?;
                        tracing::info!("agent service paused");
                    }
                    Some(Control::Continue) => {
                        running.resume().await;
                        set_status(
                            handle,
                            ServiceState::Running,
                            running_accept,
                            ServiceExitCode::Win32(0),
                            Duration::ZERO,
                        )?;
                        tracing::info!("agent service resumed");
                    }
                    Some(Control::Stop) | None => break StopReason::Terminated,
                }
            };

            set_status(
                handle,
                ServiceState::StopPending,
                ServiceControlAccept::empty(),
                ServiceExitCode::Win32(0),
                Duration::from_secs(10),
            )?;
            running.shutdown_for(reason).await?;
            let restart_helper_started = reason == StopReason::Restart
                && start_restart_helper(&DetachedSpawner, &restart_helper_plan(&log_dir));
            Ok(ServeOutcome {
                reason,
                restart_helper_started,
            })
        })
        // Logged here while the file logger is still alive; `service_main` runs
        // after it is gone. The error never reaches `main`, which writes the
        // fatal log for the other hosts.
        .inspect_err(|err| {
            tracing::error!(error = %format!("{err:#}"), "agent service failed");
            let _ = fatal_log::append(&log_dir, &format!("uplink-agent service failed: {err:#}"));
        })
}

/// Whether the current process token has the Administrators group enabled.
pub fn is_elevated() -> anyhow::Result<bool> {
    let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut size = SECURITY_MAX_SID_SIZE;
    let mut is_member = BOOL(0);
    // SAFETY: buffer size matches `size`; `None` token = caller's effective token.
    unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            None,
            Some(PSID(sid.as_mut_ptr().cast())),
            &mut size,
        )?;
        CheckTokenMembership(None, PSID(sid.as_mut_ptr().cast()), &mut is_member)?;
    }
    Ok(is_member.as_bool())
}

fn require_elevation(action: &str) -> anyhow::Result<()> {
    if !is_elevated()? {
        bail!("{action} the agent service requires an elevated (Run as administrator) prompt");
    }
    Ok(())
}

/// Installs the current executable as an auto-start LocalSystem service.
pub fn install(start: bool) -> anyhow::Result<()> {
    require_elevation("installing")?;
    let executable_path = std::env::current_exe().context("resolving agent executable path")?;
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .context("opening the Service Control Manager")?;
    let info = ServiceInfo {
        name: SERVICE_NAME.into(),
        display_name: SERVICE_DISPLAY_NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: executable_path.clone(),
        launch_arguments: vec![OsString::from("service")],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let service = manager
        .create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)
        .context("creating the service")?;
    service.set_description(SERVICE_DESCRIPTION)?;
    println!(
        "installed service {SERVICE_NAME} -> {}",
        executable_path.display()
    );
    println!(
        "warning: a LocalSystem service must run from a directory only Administrators can write to; \
         a binary under a user profile/target directory is for development only"
    );
    if start {
        service
            .start(&[] as &[&OsStr])
            .context("starting the service")?;
        println!("started service {SERVICE_NAME}");
    }
    Ok(())
}

/// Stops (if running) and deletes the service.
pub fn uninstall() -> anyhow::Result<()> {
    require_elevation("uninstalling")?;
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .context("opening the Service Control Manager")?;
    let service = manager
        .open_service(
            SERVICE_NAME,
            ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
        )
        .with_context(|| format!("opening service {SERVICE_NAME}"))?;
    if service.query_status()?.current_state != ServiceState::Stopped {
        let _ = service.stop();
        for _ in 0..30 {
            if service.query_status()?.current_state == ServiceState::Stopped {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    service.delete().context("deleting the service")?;
    println!("uninstalled service {SERVICE_NAME}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updates::install_windows::RunningProcess;
    use std::io;
    use std::sync::Mutex;

    struct FakeSpawner {
        fail: bool,
        plans: Mutex<Vec<LaunchPlan>>,
    }

    impl FakeSpawner {
        fn new(fail: bool) -> Self {
            Self {
                fail,
                plans: Mutex::new(Vec::new()),
            }
        }
    }

    impl ProcessSpawner for FakeSpawner {
        fn spawn(&self, plan: &LaunchPlan) -> io::Result<Box<dyn RunningProcess>> {
            self.plans.lock().unwrap().push(plan.clone());
            if self.fail {
                Err(io::Error::other("spawn refused"))
            } else {
                Ok(Box::new(Exited))
            }
        }
    }

    struct Exited;

    impl RunningProcess for Exited {
        fn pid(&self) -> u32 {
            0
        }
        fn try_wait(&mut self) -> io::Result<Option<i32>> {
            Ok(Some(0))
        }
        fn kill(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn outcome(reason: StopReason, restart_helper_started: bool) -> anyhow::Result<ServeOutcome> {
        Ok(ServeOutcome {
            reason,
            restart_helper_started,
        })
    }

    #[test]
    fn a_requested_restart_reports_a_clean_stop_when_the_helper_started() {
        let spawner = FakeSpawner::new(false);
        let plan = restart_helper_plan(Path::new(r"C:\logs"));
        let started = start_restart_helper(&spawner, &plan);
        assert!(started);
        assert_eq!(spawner.plans.lock().unwrap().as_slice(), &[plan]);
        assert_eq!(
            stopped_exit_code(&outcome(StopReason::Restart, started)),
            ServiceExitCode::Win32(0)
        );
    }

    #[test]
    fn falls_back_to_exit_75_when_the_helper_cannot_start() {
        let spawner = FakeSpawner::new(true);
        let started = start_restart_helper(&spawner, &restart_helper_plan(Path::new(r"C:\logs")));
        assert!(!started);
        assert_eq!(
            stopped_exit_code(&outcome(StopReason::Restart, started)),
            ServiceExitCode::ServiceSpecific(75)
        );
    }

    #[test]
    fn other_stops_keep_their_exit_codes() {
        assert_eq!(
            stopped_exit_code(&outcome(StopReason::Terminated, false)),
            ServiceExitCode::Win32(0)
        );
        assert_eq!(
            stopped_exit_code(&Err(anyhow::anyhow!("bind failed"))),
            ServiceExitCode::ServiceSpecific(1)
        );
        let too_new = anyhow::Error::new(uplink_store::StoreError::SchemaTooNew {
            found: 99,
            supported: 15,
        });
        assert_eq!(stopped_exit_code(&Err(too_new)), ServiceExitCode::Win32(0));
    }
}
