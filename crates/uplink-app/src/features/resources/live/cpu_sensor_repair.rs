//! The one fix the Temperatures tab offers for a CPU package sensor the agent diagnosed as
//! broken: it runs the remedy elevated after a single Windows approval, then asks the agent to
//! probe again until the sensor reads, the cause changes or the retries run out. Nothing runs
//! without the user's click.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use iced::Task;
use uplink_proto::resources::{CpuSensorRemedy, CpuSensorState, CpuSensorStatus};

use super::client::{Failure, ResourcesClient};
use crate::platform::elevation::{ElevatedLaunch, Elevation, ElevationError};

/// The installer the Arcane Uplink installer bundles next to the app.
const PAWNIO_SETUP: [&str; 2] = ["pawnio", "PawnIO_setup.exe"];
/// Exit code PawnIO's installer and `pnputil` return when Windows needs a restart to finish.
const ERROR_SUCCESS_REBOOT_REQUIRED: u32 = 3010;
/// `sc.exe start` exit code when the service already runs; the goal is reached.
const ERROR_SERVICE_ALREADY_RUNNING: u32 = 1056;
/// Waits before each verifying probe, counted from the moment the remedy exits.
const VERIFY_DELAYS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

pub const DECLINED: &str = "Administrator approval was declined. Select the button to try again.";
const RUNNING: &str = "Approve the Windows prompt to continue.";
const VERIFYING: &str = "Checking that the CPU temperature is back...";
const FIXED: &str = "CPU temperature is back";
const RESTART_NOTE: &str = "Restart Windows to finish the PawnIO change.";
const MISSING_SETUP: &str =
    "The PawnIO installer is missing from this installation. Reinstall Arcane Uplink and try again.";

/// The official PawnIO installer bundled next to the app executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PawnIoSetup {
    path: PathBuf,
}

impl PawnIoSetup {
    /// The bundled installer, or `None` when this build does not carry it. Looked up once per
    /// process because the panel asks on every frame.
    pub fn bundled() -> Option<Self> {
        static BUNDLED: OnceLock<Option<PathBuf>> = OnceLock::new();
        BUNDLED
            .get_or_init(|| {
                if !cfg!(windows) {
                    return None;
                }
                let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
                let path = PAWNIO_SETUP.iter().fold(dir, |path, part| path.join(part));
                path.is_file().then_some(path)
            })
            .clone()
            .map(|path| Self { path })
    }

    #[cfg(test)]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Hidden, silent install; the installer elevates through the single UAC prompt.
    pub fn launch(&self) -> ElevatedLaunch {
        ElevatedLaunch::new(&self.path, &["-install".to_owned(), "-silent".to_owned()]).hidden()
    }
}

/// Whether `id` is a root-enumerated device instance id (`ROOT\<NAME>\<4 digits>`), the only
/// shape PawnIO's device has. Anything else never reaches a command line.
pub fn is_valid_instance_id(id: &str) -> bool {
    let mut parts = id.split('\\');
    let (Some(root), Some(name), Some(number), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    root.eq_ignore_ascii_case("ROOT")
        && !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && number.len() == 4
        && number.chars().all(|c| c.is_ascii_digit())
}

/// How a remedy's exit code is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitKind {
    Installer,
    Pnputil,
    ScStart,
}

/// How a remedy ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    Done,
    RestartRequired,
}

/// A remedy the app can run: what the button says, what it does and how to read its exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemedyAction {
    label: &'static str,
    help: &'static str,
    launch: ElevatedLaunch,
    exit: ExitKind,
}

impl RemedyAction {
    /// The action for `remedy`, `Ok(None)` when it has none (a restart of Windows, a reinstall of
    /// the app, or no bundled installer) and `Err` when the agent sent a device id that is not
    /// PawnIO's.
    pub fn of(remedy: &CpuSensorRemedy) -> Result<Option<Self>, String> {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        Self::of_with(remedy, PawnIoSetup::bundled(), Path::new(&root))
    }

    fn of_with(
        remedy: &CpuSensorRemedy,
        setup: Option<PawnIoSetup>,
        system_root: &Path,
    ) -> Result<Option<Self>, String> {
        let system32 = system_root.join("System32");
        let device = |instance_id: &str, flag: &str| -> Result<ElevatedLaunch, String> {
            if !is_valid_instance_id(instance_id) {
                return Err(format!(
                    "Windows reported an unexpected device id ({instance_id}); Arcane Uplink \
                     will not run a command for it."
                ));
            }
            Ok(ElevatedLaunch::new(
                system32.join("pnputil.exe"),
                &[flag.to_owned(), instance_id.to_owned()],
            )
            .hidden())
        };
        Ok(Some(match remedy {
            CpuSensorRemedy::InstallPawnIo => Self {
                label: "Enable CPU temperature",
                help: "Installs the PawnIO driver, which reads the CPU's own temperature sensor. \
                       Windows asks for administrator approval.",
                launch: match setup {
                    Some(setup) => setup.launch(),
                    None => return Ok(None),
                },
                exit: ExitKind::Installer,
            },
            CpuSensorRemedy::RepairPawnIo => Self {
                label: "Repair PawnIO",
                help: "Reruns the PawnIO installer, which restores its driver and device. \
                       Windows asks for administrator approval.",
                launch: match setup {
                    Some(setup) => setup.launch(),
                    None => return Ok(None),
                },
                exit: ExitKind::Installer,
            },
            CpuSensorRemedy::EnableDevice { instance_id } => Self {
                label: "Turn on PawnIO",
                help: "Turns on PawnIO's device with Windows' own pnputil, for the PawnIO device \
                       only. Windows asks for administrator approval.",
                launch: device(instance_id, "/enable-device")?,
                exit: ExitKind::Pnputil,
            },
            CpuSensorRemedy::RestartDevice { instance_id } => Self {
                label: "Restart PawnIO",
                help: "Restarts PawnIO's device with Windows' own pnputil, for the PawnIO device \
                       only. Windows asks for administrator approval.",
                launch: device(instance_id, "/restart-device")?,
                exit: ExitKind::Pnputil,
            },
            CpuSensorRemedy::StartDriver => Self {
                label: "Start PawnIO",
                help: "Starts the PawnIO driver. Windows asks for administrator approval.",
                launch: ElevatedLaunch::new(
                    system32.join("sc.exe"),
                    &["start".to_owned(), "PawnIO".to_owned()],
                )
                .hidden(),
                exit: ExitKind::ScStart,
            },
            CpuSensorRemedy::RestartWindows | CpuSensorRemedy::ReinstallArcaneUplink => {
                return Ok(None)
            }
        }))
    }

    pub fn label(&self) -> &'static str {
        self.label
    }

    pub fn help(&self) -> &'static str {
        self.help
    }

    #[cfg(test)]
    pub fn launch(&self) -> &ElevatedLaunch {
        &self.launch
    }

    /// Reads the remedy's exit code: 0 succeeds, 3010 succeeds but needs a restart of Windows,
    /// 1056 also succeeds for `sc.exe start`. Microsoft documents no other `pnputil` code, so
    /// any other code is a failure shown with its number.
    pub fn outcome_of(&self, code: u32) -> Result<RunOutcome, String> {
        match (self.exit, code) {
            (_, 0) | (ExitKind::ScStart, ERROR_SERVICE_ALREADY_RUNNING) => Ok(RunOutcome::Done),
            (ExitKind::Installer | ExitKind::Pnputil, ERROR_SUCCESS_REBOOT_REQUIRED) => {
                Ok(RunOutcome::RestartRequired)
            }
            (ExitKind::Installer, code) => Err(format!(
                "PawnIO setup failed with exit code {code}. Install PawnIO from pawnio.eu and try \
                 again."
            )),
            (ExitKind::Pnputil, code) => Err(format!(
                "Windows could not change PawnIO's device (pnputil exit code {code})."
            )),
            (ExitKind::ScStart, code) => Err(format!(
                "Windows could not start PawnIO (sc.exe exit code {code})."
            )),
        }
    }

    /// Runs the remedy elevated and waits for it. Blocks, so call it from a worker thread.
    fn run(&self) -> Result<RunOutcome, String> {
        let child = Elevation::run_elevated(&self.launch).map_err(|error| match error {
            ElevationError::Cancelled => DECLINED.to_string(),
            ElevationError::Failed(reason) => {
                format!("Could not start {}: {reason}. Try again.", self.label)
            }
        })?;
        match child.wait() {
            Some(code) => self.outcome_of(code),
            None => Err("Could not tell whether the change worked. Select Check again.".into()),
        }
    }
}

/// The remedy the next attempt should run after `remedy` ran and the same cause came back.
pub fn escalated(remedy: &CpuSensorRemedy) -> CpuSensorRemedy {
    match remedy {
        CpuSensorRemedy::RestartDevice { .. } | CpuSensorRemedy::StartDriver => {
            CpuSensorRemedy::RepairPawnIo
        }
        CpuSensorRemedy::RepairPawnIo => CpuSensorRemedy::RestartWindows,
        other => other.clone(),
    }
}

/// How a finished run and its verification ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairOutcome {
    Fixed,
    /// The agent now diagnoses a different cause.
    Changed,
    /// The same cause came back after every verifying probe.
    StillBroken,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RepairPhase {
    #[default]
    Idle,
    /// Waiting for the approval prompt and the elevated command.
    Running,
    /// Probing the sensor; `attempt` indexes the delays.
    Verifying {
        attempt: usize,
    },
    Done(RepairOutcome),
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum RepairMessage {
    Run,
    Finished(Result<RunOutcome, String>),
    Probed {
        attempt: usize,
        result: Result<Box<CpuSensorStatus>, Failure>,
    },
}

/// What the last run was about, to judge its verification.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ran {
    remedy: CpuSensorRemedy,
    cause_before: Option<String>,
    restart_required: bool,
}

/// State of the remedy button: runs the agent's diagnosed remedy and verifies it.
#[derive(Debug, Default)]
pub struct CpuSensorRepair {
    phase: RepairPhase,
    ran: Option<Ran>,
}

impl CpuSensorRepair {
    #[cfg(test)]
    pub fn phase(&self) -> &RepairPhase {
        &self.phase
    }

    pub fn busy(&self) -> bool {
        matches!(
            self.phase,
            RepairPhase::Running | RepairPhase::Verifying { .. }
        )
    }

    /// The remedy to offer for `status`: the agent's, or the next step up when that remedy just
    /// ran and the same cause came back.
    pub fn remedy_for(&self, status: &CpuSensorStatus) -> Option<CpuSensorRemedy> {
        let remedy = status.remedy()?;
        let repeated = self.phase == RepairPhase::Done(RepairOutcome::StillBroken)
            && self.ran.as_ref().is_some_and(|ran| ran.remedy == remedy);
        Some(if repeated { escalated(&remedy) } else { remedy })
    }

    /// Resets a finished run once the sensor reads again.
    pub fn observe(&mut self, status: Option<&CpuSensorStatus>) {
        let reading = status.is_some_and(|s| s.state == CpuSensorState::Reading);
        if reading && !self.busy() {
            self.phase = RepairPhase::Idle;
            self.ran = None;
        }
    }

    /// The line under the buttons for the run in progress or just finished, with whether it is a
    /// failure.
    pub fn line(&self, status: Option<&CpuSensorStatus>) -> Option<(String, bool)> {
        let restart = self.ran.as_ref().is_some_and(|ran| ran.restart_required);
        let with_restart = |text: String| {
            if restart {
                format!("{text} {RESTART_NOTE}")
            } else {
                text
            }
        };
        let still = |prefix: &str| {
            let detail = status.map_or("", |s| s.detail.as_str());
            with_restart(format!("{prefix} {detail}").trim_end().to_owned())
        };
        match &self.phase {
            RepairPhase::Idle => None,
            RepairPhase::Running => Some((RUNNING.into(), false)),
            RepairPhase::Verifying { .. } => Some((VERIFYING.into(), false)),
            RepairPhase::Done(RepairOutcome::Fixed) => Some((FIXED.into(), false)),
            RepairPhase::Done(RepairOutcome::Changed) => {
                Some((still("The problem changed:"), true))
            }
            RepairPhase::Done(RepairOutcome::StillBroken) => {
                Some((still("Still not working:"), true))
            }
            RepairPhase::Failed(message) => Some((message.clone(), true)),
        }
    }

    pub fn update(
        &mut self,
        message: RepairMessage,
        status: Option<&CpuSensorStatus>,
        client: &ResourcesClient,
    ) -> Task<RepairMessage> {
        match message {
            RepairMessage::Run => {
                let Some(status) = status.filter(|_| !self.busy()) else {
                    return Task::none();
                };
                let Some(remedy) = self.remedy_for(status) else {
                    return Task::none();
                };
                let action = match RemedyAction::of(&remedy) {
                    Ok(Some(action)) => action,
                    Ok(None) => {
                        self.phase = RepairPhase::Failed(MISSING_SETUP.into());
                        return Task::none();
                    }
                    Err(message) => {
                        self.phase = RepairPhase::Failed(message);
                        return Task::none();
                    }
                };
                self.ran = Some(Ran {
                    remedy,
                    cause_before: status.cause.clone(),
                    restart_required: false,
                });
                self.phase = RepairPhase::Running;
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || action.run())
                            .await
                            .unwrap_or_else(|error| Err(error.to_string()))
                    },
                    RepairMessage::Finished,
                )
            }
            RepairMessage::Finished(Err(message)) => {
                self.phase = RepairPhase::Failed(message);
                Task::none()
            }
            RepairMessage::Finished(Ok(outcome)) => {
                if let Some(ran) = &mut self.ran {
                    ran.restart_required = outcome == RunOutcome::RestartRequired;
                }
                self.phase = RepairPhase::Verifying { attempt: 0 };
                Self::probe(0, client)
            }
            RepairMessage::Probed { attempt, result } => {
                if self.phase != (RepairPhase::Verifying { attempt }) {
                    return Task::none();
                }
                let status = match result {
                    Ok(status) => status,
                    Err(failure) => {
                        self.phase = RepairPhase::Failed(failure.message());
                        return Task::none();
                    }
                };
                let before = self.ran.as_ref().and_then(|ran| ran.cause_before.as_ref());
                if status.state == CpuSensorState::Reading {
                    self.phase = RepairPhase::Done(RepairOutcome::Fixed);
                } else if status.cause.as_ref() != before {
                    self.phase = RepairPhase::Done(RepairOutcome::Changed);
                } else if attempt + 1 < VERIFY_DELAYS.len() {
                    self.phase = RepairPhase::Verifying {
                        attempt: attempt + 1,
                    };
                    return Self::probe(attempt + 1, client);
                } else {
                    self.phase = RepairPhase::Done(RepairOutcome::StillBroken);
                }
                Task::none()
            }
        }
    }

    /// One verifying probe after its delay.
    fn probe(attempt: usize, client: &ResourcesClient) -> Task<RepairMessage> {
        let client = client.clone();
        Task::perform(
            async move {
                tokio::time::sleep(VERIFY_DELAYS[attempt]).await;
                client.probe_cpu_sensor().await.map(Box::new)
            },
            move |result| RepairMessage::Probed { attempt, result },
        )
    }
}

/// Progress of `Check again`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CheckPhase {
    #[default]
    Idle,
    Checking,
    Checked {
        at_unix_ms: i64,
        summary: String,
    },
    Failed(String),
}

impl CheckPhase {
    pub fn checking(&self) -> bool {
        *self == Self::Checking
    }

    /// The line next to the button with whether it is a failure, `None` before the first check.
    pub fn line(&self, time_of_day: impl Fn(i64) -> String) -> Option<(String, bool)> {
        match self {
            Self::Idle => None,
            Self::Checking => Some(("Checking...".into(), false)),
            Self::Checked {
                at_unix_ms,
                summary,
            } => Some((
                format!("Checked at {}: {summary}", time_of_day(*at_unix_ms)),
                false,
            )),
            Self::Failed(message) => Some((message.clone(), true)),
        }
    }

    /// The outcome of a finished probe.
    pub fn of_result(result: &Result<Box<CpuSensorStatus>, Failure>) -> Self {
        match result {
            Ok(status) => Self::Checked {
                at_unix_ms: status.checked_unix_ms,
                summary: if status.state == CpuSensorState::Reading {
                    "the CPU temperature is being read".into()
                } else {
                    status.detail.clone()
                },
            },
            Err(failure) => Self::Failed(failure.message()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = r"ROOT\PAWNIO\0000";

    fn root() -> &'static Path {
        Path::new(r"C:\Windows")
    }

    fn setup() -> Option<PawnIoSetup> {
        Some(PawnIoSetup::at(
            r"C:\Program Files\Arcane Uplink\pawnio\PawnIO_setup.exe",
        ))
    }

    fn action(remedy: &CpuSensorRemedy) -> RemedyAction {
        RemedyAction::of_with(remedy, setup(), root())
            .expect("valid")
            .expect("an action")
    }

    fn status(state: CpuSensorState, cause: Option<&str>, remedy: Option<&str>) -> CpuSensorStatus {
        CpuSensorStatus {
            state,
            cause: cause.map(Into::into),
            remedy: remedy.map(Into::into),
            detail: "PawnIO's device is missing.".into(),
            ..CpuSensorStatus::default()
        }
    }

    fn client() -> ResourcesClient {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let ctx = crate::shell::ctx::AppCtx::detached(runtime.handle().clone());
        ResourcesClient::new(ctx.host.clone())
    }

    #[test]
    fn the_installer_remedies_run_the_bundled_setup_silently_and_hidden() {
        for remedy in [
            CpuSensorRemedy::InstallPawnIo,
            CpuSensorRemedy::RepairPawnIo,
        ] {
            let action = action(&remedy);
            assert_eq!(
                action.launch().program(),
                Path::new(r"C:\Program Files\Arcane Uplink\pawnio\PawnIO_setup.exe")
            );
            assert_eq!(action.launch().parameters(), "-install -silent");
            assert!(!action.launch().visible());
        }
        assert_eq!(
            action(&CpuSensorRemedy::InstallPawnIo).label(),
            "Enable CPU temperature"
        );
        assert_eq!(
            action(&CpuSensorRemedy::RepairPawnIo).label(),
            "Repair PawnIO"
        );
    }

    #[test]
    fn the_installer_remedies_have_no_action_without_the_bundled_setup() {
        for remedy in [
            CpuSensorRemedy::InstallPawnIo,
            CpuSensorRemedy::RepairPawnIo,
        ] {
            assert_eq!(RemedyAction::of_with(&remedy, None, root()), Ok(None));
        }
    }

    #[test]
    fn device_remedies_run_pnputil_by_absolute_path_hidden() {
        let enable = action(&CpuSensorRemedy::EnableDevice {
            instance_id: ID.into(),
        });
        assert_eq!(enable.label(), "Turn on PawnIO");
        assert_eq!(
            enable.launch().program(),
            Path::new(r"C:\Windows")
                .join("System32")
                .join("pnputil.exe")
        );
        #[cfg(windows)]
        assert!(enable.launch().program().is_absolute());
        assert_eq!(enable.launch().parameters(), format!("/enable-device {ID}"));
        assert!(!enable.launch().visible());

        let restart = action(&CpuSensorRemedy::RestartDevice {
            instance_id: ID.into(),
        });
        assert_eq!(restart.label(), "Restart PawnIO");
        assert_eq!(
            restart.launch().parameters(),
            format!("/restart-device {ID}")
        );
    }

    #[test]
    fn the_legacy_driver_start_runs_sc_exe_by_absolute_path_hidden() {
        let start = action(&CpuSensorRemedy::StartDriver);
        assert_eq!(start.label(), "Start PawnIO");
        assert_eq!(
            start.launch().program(),
            Path::new(r"C:\Windows").join("System32").join("sc.exe")
        );
        assert_eq!(start.launch().parameters(), "start PawnIO");
        assert!(!start.launch().visible());
    }

    #[test]
    fn restarting_windows_and_reinstalling_the_app_have_no_button() {
        for remedy in [
            CpuSensorRemedy::RestartWindows,
            CpuSensorRemedy::ReinstallArcaneUplink,
        ] {
            assert_eq!(RemedyAction::of_with(&remedy, setup(), root()), Ok(None));
        }
    }

    #[test]
    fn instance_ids_that_could_alter_a_command_line_are_refused() {
        for bad in [
            r#"ROOT\PAWNIO\0000" /x"#,
            r"..\x",
            "",
            r"PCI\VEN_8086\0000",
            r"ROOT\PAWNIO\0000\extra",
            r"ROOT\PAWNIO\00",
            r"ROOT\PAWNIO\000a",
            r"ROOT\\0000",
            r"ROOT\PAW NIO\0000",
        ] {
            assert!(!is_valid_instance_id(bad), "{bad:?}");
            let remedy = CpuSensorRemedy::EnableDevice {
                instance_id: bad.into(),
            };
            let refused = RemedyAction::of_with(&remedy, setup(), root());
            assert!(refused.is_err(), "{bad:?}");
        }
        for good in [ID, r"root\pawnio\0000", r"ROOT\SOFTWAREDEVICE\0001"] {
            assert!(is_valid_instance_id(good), "{good}");
        }
    }

    #[test]
    fn exit_codes_are_read_per_command() {
        let pnputil = action(&CpuSensorRemedy::RestartDevice {
            instance_id: ID.into(),
        });
        assert_eq!(pnputil.outcome_of(0), Ok(RunOutcome::Done));
        assert_eq!(pnputil.outcome_of(3010), Ok(RunOutcome::RestartRequired));
        assert!(pnputil.outcome_of(5).unwrap_err().contains('5'));

        let installer = action(&CpuSensorRemedy::InstallPawnIo);
        assert_eq!(installer.outcome_of(0), Ok(RunOutcome::Done));
        assert_eq!(installer.outcome_of(3010), Ok(RunOutcome::RestartRequired));
        assert!(installer.outcome_of(1603).unwrap_err().contains("1603"));

        let sc = action(&CpuSensorRemedy::StartDriver);
        assert_eq!(sc.outcome_of(0), Ok(RunOutcome::Done));
        assert_eq!(sc.outcome_of(1056), Ok(RunOutcome::Done));
        assert!(sc.outcome_of(1058).unwrap_err().contains("1058"));
        assert!(pnputil.outcome_of(1056).is_err());
    }

    #[test]
    fn a_repeated_remedy_escalates_once() {
        let id = CpuSensorRemedy::RestartDevice {
            instance_id: ID.into(),
        };
        assert_eq!(escalated(&id), CpuSensorRemedy::RepairPawnIo);
        assert_eq!(
            escalated(&CpuSensorRemedy::StartDriver),
            CpuSensorRemedy::RepairPawnIo
        );
        assert_eq!(
            escalated(&CpuSensorRemedy::RepairPawnIo),
            CpuSensorRemedy::RestartWindows
        );
        assert_eq!(
            escalated(&CpuSensorRemedy::InstallPawnIo),
            CpuSensorRemedy::InstallPawnIo
        );
    }

    fn restart_status() -> CpuSensorStatus {
        status(
            CpuSensorState::Waiting,
            Some("device_error=open:2"),
            Some(&format!("restart_device={ID}")),
        )
    }

    #[test]
    fn verification_stops_at_the_first_reading() {
        let client = client();
        let mut repair = CpuSensorRepair::default();
        let before = restart_status();
        let _ = repair.update(RepairMessage::Run, Some(&before), &client);
        assert_eq!(repair.phase(), &RepairPhase::Running);
        let _ = repair.update(RepairMessage::Finished(Ok(RunOutcome::Done)), None, &client);
        assert_eq!(repair.phase(), &RepairPhase::Verifying { attempt: 0 });
        let reading = CpuSensorStatus {
            state: CpuSensorState::Reading,
            ..CpuSensorStatus::default()
        };
        let _ = repair.update(
            RepairMessage::Probed {
                attempt: 0,
                result: Ok(Box::new(reading.clone())),
            },
            None,
            &client,
        );
        assert_eq!(repair.phase(), &RepairPhase::Done(RepairOutcome::Fixed));
        assert_eq!(repair.line(Some(&reading)), Some((FIXED.into(), false)));
        repair.observe(Some(&reading));
        assert_eq!(repair.phase(), &RepairPhase::Idle);
    }

    #[test]
    fn four_unchanged_probes_end_in_still_broken_with_the_escalated_remedy() {
        let client = client();
        let mut repair = CpuSensorRepair::default();
        let before = restart_status();
        let _ = repair.update(RepairMessage::Run, Some(&before), &client);
        let _ = repair.update(RepairMessage::Finished(Ok(RunOutcome::Done)), None, &client);
        for attempt in 0..VERIFY_DELAYS.len() {
            assert_eq!(repair.phase(), &RepairPhase::Verifying { attempt });
            let _ = repair.update(
                RepairMessage::Probed {
                    attempt,
                    result: Ok(Box::new(before.clone())),
                },
                None,
                &client,
            );
        }
        assert_eq!(
            repair.phase(),
            &RepairPhase::Done(RepairOutcome::StillBroken)
        );
        assert_eq!(
            repair.remedy_for(&before),
            Some(CpuSensorRemedy::RepairPawnIo)
        );
        let (line, failed) = repair.line(Some(&before)).unwrap();
        assert!(failed && line.starts_with("Still not working:"), "{line}");
    }

    #[test]
    fn a_new_cause_ends_verification_and_shows_it() {
        let client = client();
        let mut repair = CpuSensorRepair::default();
        let _ = repair.update(RepairMessage::Run, Some(&restart_status()), &client);
        let _ = repair.update(RepairMessage::Finished(Ok(RunOutcome::Done)), None, &client);
        let changed = status(CpuSensorState::Waiting, Some("device_disabled"), None);
        let _ = repair.update(
            RepairMessage::Probed {
                attempt: 0,
                result: Ok(Box::new(changed.clone())),
            },
            None,
            &client,
        );
        assert_eq!(repair.phase(), &RepairPhase::Done(RepairOutcome::Changed));
        assert!(repair
            .line(Some(&changed))
            .unwrap()
            .0
            .contains("device is missing"));
    }

    #[test]
    fn a_declined_prompt_keeps_the_button_available() {
        let client = client();
        let mut repair = CpuSensorRepair::default();
        let before = restart_status();
        let _ = repair.update(RepairMessage::Run, Some(&before), &client);
        let _ = repair.update(RepairMessage::Finished(Err(DECLINED.into())), None, &client);
        assert_eq!(repair.line(None), Some((DECLINED.into(), true)));
        assert!(!repair.busy());
        let _ = repair.update(RepairMessage::Run, Some(&before), &client);
        assert_eq!(repair.phase(), &RepairPhase::Running);
    }

    #[test]
    fn a_stale_probe_reply_is_ignored() {
        let client = client();
        let mut repair = CpuSensorRepair::default();
        let _ = repair.update(
            RepairMessage::Probed {
                attempt: 0,
                result: Ok(Box::default()),
            },
            None,
            &client,
        );
        assert_eq!(repair.phase(), &RepairPhase::Idle);
    }

    #[test]
    fn a_restart_exit_code_adds_the_restart_note() {
        let client = client();
        let mut repair = CpuSensorRepair::default();
        let before = restart_status();
        let _ = repair.update(RepairMessage::Run, Some(&before), &client);
        let _ = repair.update(
            RepairMessage::Finished(Ok(RunOutcome::RestartRequired)),
            None,
            &client,
        );
        for attempt in 0..VERIFY_DELAYS.len() {
            let _ = repair.update(
                RepairMessage::Probed {
                    attempt,
                    result: Ok(Box::new(before.clone())),
                },
                None,
                &client,
            );
        }
        assert!(repair
            .line(Some(&before))
            .unwrap()
            .0
            .ends_with(RESTART_NOTE));
    }

    #[test]
    fn check_again_reports_progress_the_result_and_failures() {
        let time = |ms: i64| format!("t{ms}");
        assert_eq!(CheckPhase::Idle.line(time), None);
        assert_eq!(
            CheckPhase::Checking.line(time),
            Some(("Checking...".into(), false))
        );
        assert!(CheckPhase::Checking.checking());

        let checked = CheckPhase::of_result(&Ok(Box::new(CpuSensorStatus {
            checked_unix_ms: 7,
            detail: "PawnIO's device is missing.".into(),
            ..CpuSensorStatus::default()
        })));
        assert_eq!(
            checked.line(time),
            Some(("Checked at t7: PawnIO's device is missing.".into(), false))
        );

        let failed = CheckPhase::of_result(&Err(Failure::NotConnected));
        let (line, is_failure) = failed.line(time).unwrap();
        assert!(is_failure && line == Failure::NotConnected.message());
    }
}
