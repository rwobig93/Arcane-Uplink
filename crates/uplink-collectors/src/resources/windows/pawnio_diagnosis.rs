//! Why PawnIO cannot be opened, and what the user can do about it.
//!
//! PawnIO loads in three ways depending on its version: 2.0.0 is a legacy system-start driver,
//! 2.1.0 a DriverStore driver whose `DriverEntry` creates `\Device\PawnIO`, and 2.2.0 creates the
//! device only in `AddDevice` for the root-enumerated `Root\PawnIO` device node. Its uninstaller
//! removes that device node and leaves the driver package, so a PC another tool "uninstalled"
//! PawnIO from keeps the service key with no device node and the driver never loads.
//!
//! Everything here only reads system state. The remedies it names run exclusively on the user's
//! click in the app.

use std::ffi::c_void;
use std::fmt;
use std::path::PathBuf;

use uplink_proto::resources::{CpuSensorFacts, CpuSensorRemedy, CpuTempCause};
use windows::core::{w, HSTRING};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW, CM_Locate_DevNodeW,
    CM_DEVNODE_STATUS_FLAGS, CM_GETIDLIST_FILTER_SERVICE, CM_LOCATE_DEVNODE_NORMAL,
    CM_LOCATE_DEVNODE_PHANTOM, CM_PROB, CR_SUCCESS, DN_HAS_PROBLEM, DN_STARTED,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_HANDLE,
    SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_STATUS_PROCESS,
};

use super::cpu_die_temp::code_integrity_options;

/// Driver service name PawnIO's INF registers; also the SCM name of the driver.
const SERVICE_NAME: &str = "PawnIO";
const SERVICE_KEY: &str = r"SYSTEM\CurrentControlSet\Services\PawnIO";

const SERVICE_STOPPED: u32 = 1;
const SERVICE_START_PENDING: u32 = 2;
const SERVICE_STOP_PENDING: u32 = 3;
const SERVICE_RUNNING: u32 = 4;

/// `ERROR_SERVICE_MARKED_FOR_DELETE`.
const ERROR_SERVICE_MARKED_FOR_DELETE: u32 = 1072;
/// `ERROR_DRIVER_BLOCKED`.
const ERROR_DRIVER_BLOCKED: u32 = 1275;
/// `ERROR_INVALID_IMAGE_HASH`.
const ERROR_INVALID_IMAGE_HASH: u32 = 577;
const ERROR_ACCESS_DENIED: u32 = 5;

const CM_PROB_NEED_RESTART: u32 = 14;
const CM_PROB_DISABLED: u32 = 22;
const CM_PROB_DRIVER_BLOCKED: u32 = 48;
const CM_PROB_UNSIGNED_DRIVER: u32 = 52;

/// `HVCI_KMCI_ENABLED` of `SYSTEM_CODEINTEGRITY_INFORMATION`: Memory integrity.
const CODEINTEGRITY_HVCI_KMCI_ENABLED: u32 = 0x400;

/// A PawnIO driver version (the driver file's version resource).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DriverVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl DriverVersion {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// The first release that creates its device in `AddDevice`; it is also the version this
    /// build ships.
    pub const BUNDLED: Self = Self::new(2, 2, 0);
    /// Releases older than this are legacy drivers with a different device layout.
    pub const OLDEST_SUPPORTED: Self = Self::new(2, 0, 0);
}

impl fmt::Display for DriverVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// What the service control manager reports for the PawnIO driver service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverService {
    pub state: u32,
    pub exit_code: u32,
    pub specific_exit_code: u32,
}

impl DriverService {
    pub fn stopped(&self) -> bool {
        self.state == SERVICE_STOPPED
    }

    pub fn state_name(&self) -> &'static str {
        match self.state {
            SERVICE_STOPPED => "stopped",
            SERVICE_START_PENDING => "start pending",
            SERVICE_STOP_PENDING => "stop pending",
            SERVICE_RUNNING => "running",
            _ => "other",
        }
    }
}

/// The PawnIO device node as Configuration Manager reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceNode {
    pub instance_id: String,
    /// `false` for a node Windows remembers but that is not currently enumerated.
    pub present: bool,
    pub started: bool,
    /// The Configuration Manager problem code, when the node has a problem.
    pub problem: Option<u32>,
}

/// Why opening PawnIO or loading a module failed, with the Win32 error preserved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceFailure {
    pub step: &'static str,
    pub code: Option<u32>,
    pub detail: String,
}

impl DeviceFailure {
    pub fn new(step: &'static str, code: Option<u32>, detail: impl fmt::Display) -> Self {
        Self {
            step,
            code,
            detail: detail.to_string(),
        }
    }

    /// A failed Win32 call; the code is the Win32 error carried by the `HRESULT`.
    pub fn from_error(step: &'static str, err: &windows::core::Error) -> Self {
        Self::new(step, Some(win32_code(err)), err)
    }
}

impl fmt::Display for DeviceFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.step, self.detail)
    }
}

/// The Win32 error behind an `HRESULT` (`HRESULT_FROM_WIN32` keeps it in the low word).
pub fn win32_code(err: &windows::core::Error) -> u32 {
    let raw = err.code().0 as u32;
    if raw >> 16 == 0x8007 {
        raw & 0xFFFF
    } else {
        raw
    }
}

/// Everything observed about PawnIO's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PawnIoFacts {
    pub service_key: bool,
    pub service: Option<DriverService>,
    pub driver_version: Option<DriverVersion>,
    pub device: Option<DeviceNode>,
    pub memory_integrity: Option<bool>,
}

impl PawnIoFacts {
    /// The facts the app shows, with the failing step.
    pub fn to_status_facts(&self, failure: Option<&DeviceFailure>) -> CpuSensorFacts {
        CpuSensorFacts {
            driver_version: self.driver_version.map(|v| v.to_string()),
            service_state: self.service.map(|s| s.state_name().to_string()),
            service_exit_code: self.service.map(|s| s.exit_code),
            service_specific_exit_code: self.service.map(|s| s.specific_exit_code),
            device_instance_id: self.device.as_ref().map(|d| d.instance_id.clone()),
            device_present: Some(self.device.as_ref().is_some_and(|d| d.present)),
            device_problem_code: self.device.as_ref().and_then(|d| d.problem),
            last_error_code: failure.and_then(|f| f.code),
            last_error_step: failure.map(|f| f.step.to_string()),
            memory_integrity: self.memory_integrity,
        }
    }

    fn present_device(&self) -> Option<&DeviceNode> {
        self.device.as_ref().filter(|d| d.present)
    }
}

/// A cheap summary of the state that decides the diagnosis; a change means something outside the
/// agent (an installer, Device Manager, a restart) altered PawnIO and it is worth probing again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PawnIoFingerprint {
    pub service_key: bool,
    pub service_state: Option<u32>,
    pub exit_code: Option<u32>,
    /// Present, started and problem code of the device node.
    pub device: Option<(bool, bool, Option<u32>)>,
}

/// The diagnosed cause, the single remedy for it and the facts behind both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    pub cause: CpuTempCause,
    pub remedy: Option<CpuSensorRemedy>,
    pub facts: CpuSensorFacts,
}

/// Reads PawnIO's system state; a seam so the classification is testable.
pub trait PawnIoSystem: Send {
    fn service_key_exists(&self) -> bool;
    fn service(&self) -> Option<DriverService>;
    fn driver_version(&self) -> Option<DriverVersion>;
    fn device(&self) -> Option<DeviceNode>;
    fn memory_integrity(&self) -> Option<bool>;
}

/// Gathers [`PawnIoFacts`] and turns them into a [`Diagnosis`].
pub struct PawnIoDiagnosis<S: PawnIoSystem = WindowsPawnIo> {
    system: S,
}

impl PawnIoDiagnosis<WindowsPawnIo> {
    pub fn windows() -> Self {
        Self::new(WindowsPawnIo)
    }
}

impl<S: PawnIoSystem> PawnIoDiagnosis<S> {
    pub fn new(system: S) -> Self {
        Self { system }
    }

    /// Whether PawnIO's driver service is registered.
    pub fn installed(&self) -> bool {
        self.system.service_key_exists()
    }

    pub fn facts(&self) -> PawnIoFacts {
        PawnIoFacts {
            service_key: self.system.service_key_exists(),
            service: self.system.service(),
            driver_version: self.system.driver_version(),
            device: self.system.device(),
            memory_integrity: self.system.memory_integrity(),
        }
    }

    /// One registry read, one SCM query and one Configuration Manager status read.
    pub fn fingerprint(&self) -> PawnIoFingerprint {
        let service = self.system.service();
        PawnIoFingerprint {
            service_key: self.system.service_key_exists(),
            service_state: service.map(|s| s.state),
            exit_code: service.map(|s| s.exit_code),
            device: self
                .system
                .device()
                .map(|d| (d.present, d.started, d.problem)),
        }
    }

    pub fn diagnose(&self, failure: Option<&DeviceFailure>) -> Diagnosis {
        let facts = self.facts();
        let (cause, remedy) = Self::classify(&facts, failure);
        Diagnosis {
            cause,
            remedy,
            facts: facts.to_status_facts(failure),
        }
    }

    /// The cause and remedy for `facts` after `failure` (`None` when only the state is known).
    pub fn classify(
        facts: &PawnIoFacts,
        failure: Option<&DeviceFailure>,
    ) -> (CpuTempCause, Option<CpuSensorRemedy>) {
        if !facts.service_key {
            return (
                CpuTempCause::PawnioMissing,
                Some(CpuSensorRemedy::InstallPawnIo),
            );
        }
        if let Some(device) = facts.present_device() {
            if let Some(problem) = device.problem {
                return Self::from_problem(problem, device);
            }
        }
        let exit_code = facts.service.map(|s| s.exit_code);
        if facts
            .service
            .is_some_and(|s| s.state == SERVICE_STOP_PENDING)
            || exit_code == Some(ERROR_SERVICE_MARKED_FOR_DELETE)
        {
            return (
                CpuTempCause::RestartPending,
                Some(CpuSensorRemedy::RestartWindows),
            );
        }
        if let Some(code) =
            exit_code.filter(|c| [ERROR_DRIVER_BLOCKED, ERROR_INVALID_IMAGE_HASH].contains(c))
        {
            return (CpuTempCause::DriverBlocked { code }, None);
        }
        if let Some(version) = facts
            .driver_version
            .filter(|v| *v < DriverVersion::OLDEST_SUPPORTED)
        {
            return (
                CpuTempCause::DriverOutdated {
                    version: version.to_string(),
                },
                Some(CpuSensorRemedy::RepairPawnIo),
            );
        }
        let step = failure.map_or("open", |f| f.step);
        let code = failure.and_then(|f| f.code);
        let old_driver = facts
            .driver_version
            .is_some_and(|v| v < DriverVersion::BUNDLED);
        match facts.present_device() {
            None if old_driver && facts.service.is_some_and(|s| s.stopped()) => (
                CpuTempCause::DriverNotRunning { exit_code },
                Some(CpuSensorRemedy::StartDriver),
            ),
            // An old driver that runs without a device node cannot be restarted through one.
            None if old_driver => (
                CpuTempCause::DeviceError {
                    step: step.to_string(),
                    code,
                },
                Some(CpuSensorRemedy::RepairPawnIo),
            ),
            None => (
                CpuTempCause::DeviceMissing,
                Some(CpuSensorRemedy::RepairPawnIo),
            ),
            Some(_) if code == Some(ERROR_ACCESS_DENIED) => (CpuTempCause::AccessDenied, None),
            Some(_) if step == "module load" && old_driver => (
                CpuTempCause::DriverOutdated {
                    version: facts
                        .driver_version
                        .map_or_else(String::new, |v| v.to_string()),
                },
                Some(CpuSensorRemedy::RepairPawnIo),
            ),
            Some(device) => (
                CpuTempCause::DeviceError {
                    step: step.to_string(),
                    code,
                },
                Some(CpuSensorRemedy::RestartDevice {
                    instance_id: device.instance_id.clone(),
                }),
            ),
        }
    }

    fn from_problem(problem: u32, device: &DeviceNode) -> (CpuTempCause, Option<CpuSensorRemedy>) {
        let id = || device.instance_id.clone();
        match problem {
            CM_PROB_DISABLED => (
                CpuTempCause::DeviceDisabled,
                Some(CpuSensorRemedy::EnableDevice { instance_id: id() }),
            ),
            CM_PROB_NEED_RESTART => (
                CpuTempCause::RestartPending,
                Some(CpuSensorRemedy::RestartWindows),
            ),
            CM_PROB_DRIVER_BLOCKED | CM_PROB_UNSIGNED_DRIVER => {
                (CpuTempCause::DriverBlocked { code: problem }, None)
            }
            _ => (
                CpuTempCause::DeviceProblem { code: problem },
                Some(CpuSensorRemedy::RestartDevice { instance_id: id() }),
            ),
        }
    }
}

/// Resolves a driver service `ImagePath` (`\SystemRoot\...`, `System32\...` or `\??\C:\...`) to a
/// file path.
pub fn resolve_image_path(raw: &str, system_root: &str) -> PathBuf {
    let raw = raw.trim().trim_matches('"');
    if let Some(rest) = raw.strip_prefix(r"\??\") {
        return PathBuf::from(rest);
    }
    let root = PathBuf::from(system_root);
    let starts_with = |prefix: &str| {
        raw.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if starts_with(r"\SystemRoot\") {
        return root.join(&raw[r"\SystemRoot\".len()..]);
    }
    if starts_with(r"System32\") {
        return root.join(raw);
    }
    PathBuf::from(raw)
}

/// The real system.
pub struct WindowsPawnIo;

impl WindowsPawnIo {
    fn image_path() -> Option<PathBuf> {
        let key = windows_registry::LOCAL_MACHINE.open(SERVICE_KEY).ok()?;
        let raw = key.get_string("ImagePath").ok()?;
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        Some(resolve_image_path(&raw, &root))
    }

    /// File version resource of `path`.
    fn file_version(path: &std::path::Path) -> Option<DriverVersion> {
        let name = HSTRING::from(path.to_string_lossy().as_ref());
        // SAFETY: `name` is a nul-terminated wide string that outlives the call.
        let size = unsafe { GetFileVersionInfoSizeW(&name, None) };
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        // SAFETY: `data` holds `size` writable bytes.
        unsafe { GetFileVersionInfoW(&name, None, size, data.as_mut_ptr().cast()) }.ok()?;
        let mut block: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: `data` is the block just filled; on success `block` points into it.
        let found = unsafe { VerQueryValueW(data.as_ptr().cast(), w!("\\"), &mut block, &mut len) };
        if !found.as_bool() || block.is_null() || (len as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        // SAFETY: the query returned a `VS_FIXEDFILEINFO` inside `data`; it is read unaligned.
        let info = unsafe { std::ptr::read_unaligned(block.cast::<VS_FIXEDFILEINFO>()) };
        (info.dwSignature == 0xFEEF_04BD).then(|| {
            DriverVersion::new(
                info.dwFileVersionMS >> 16,
                info.dwFileVersionMS & 0xFFFF,
                info.dwFileVersionLS >> 16,
            )
        })
    }

    /// Instance ids of devices the PawnIO service controls, including nodes that are not present.
    fn device_ids() -> Vec<String> {
        let filter = HSTRING::from(SERVICE_NAME);
        let mut len = 0u32;
        // SAFETY: `len` is a writable u32 and `filter` a nul-terminated wide string.
        let sized =
            unsafe { CM_Get_Device_ID_List_SizeW(&mut len, &filter, CM_GETIDLIST_FILTER_SERVICE) };
        if sized != CR_SUCCESS || len <= 1 {
            return Vec::new();
        }
        let mut buffer = vec![0u16; len as usize];
        // SAFETY: `buffer` has the length the size query reported.
        let listed =
            unsafe { CM_Get_Device_ID_ListW(&filter, &mut buffer, CM_GETIDLIST_FILTER_SERVICE) };
        if listed != CR_SUCCESS {
            return Vec::new();
        }
        buffer
            .split(|&unit| unit == 0)
            .filter(|id| !id.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    }

    fn node(instance_id: &str) -> DeviceNode {
        let id = HSTRING::from(instance_id);
        let mut devinst = 0u32;
        // SAFETY: `devinst` is writable and `id` a nul-terminated wide string.
        let present = unsafe { CM_Locate_DevNodeW(&mut devinst, &id, CM_LOCATE_DEVNODE_NORMAL) }
            == CR_SUCCESS;
        let mut node = DeviceNode {
            instance_id: instance_id.to_string(),
            present,
            started: false,
            problem: None,
        };
        if !present {
            // Confirms the node is only remembered, not gone.
            // SAFETY: as above.
            let _ = unsafe { CM_Locate_DevNodeW(&mut devinst, &id, CM_LOCATE_DEVNODE_PHANTOM) };
            return node;
        }
        let mut status = CM_DEVNODE_STATUS_FLAGS(0);
        let mut problem = CM_PROB(0);
        // SAFETY: both out pointers are writable and `devinst` was just located.
        if unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, devinst, 0) } == CR_SUCCESS {
            node.started = status.0 & DN_STARTED.0 != 0;
            node.problem = (status.0 & DN_HAS_PROBLEM.0 != 0).then_some(problem.0);
        }
        node
    }
}

impl PawnIoSystem for WindowsPawnIo {
    fn service_key_exists(&self) -> bool {
        windows_registry::LOCAL_MACHINE.open(SERVICE_KEY).is_ok()
    }

    fn service(&self) -> Option<DriverService> {
        struct Handle(SC_HANDLE);
        impl Drop for Handle {
            fn drop(&mut self) {
                // SAFETY: a handle returned by the SCM and closed once.
                let _ = unsafe { CloseServiceHandle(self.0) };
            }
        }
        // SAFETY: plain Win32 calls; every handle is closed by `Handle`.
        let scm = unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }
            .map(Handle)
            .ok()?;
        // SAFETY: `scm` is an open SCM handle.
        let service =
            unsafe { OpenServiceW(scm.0, &HSTRING::from(SERVICE_NAME), SERVICE_QUERY_STATUS) }
                .map(Handle)
                .ok()?;
        let mut status = SERVICE_STATUS_PROCESS::default();
        // SAFETY: the byte view covers exactly `status`.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
                size_of::<SERVICE_STATUS_PROCESS>(),
            )
        };
        let mut needed = 0u32;
        // SAFETY: `service` is open with query access and `bytes` is a writable buffer.
        unsafe {
            QueryServiceStatusEx(service.0, SC_STATUS_PROCESS_INFO, Some(bytes), &mut needed)
        }
        .ok()?;
        Some(DriverService {
            state: status.dwCurrentState.0,
            exit_code: status.dwWin32ExitCode,
            specific_exit_code: status.dwServiceSpecificExitCode,
        })
    }

    fn driver_version(&self) -> Option<DriverVersion> {
        Self::file_version(&Self::image_path()?)
    }

    fn device(&self) -> Option<DeviceNode> {
        let nodes: Vec<DeviceNode> = Self::device_ids().iter().map(|id| Self::node(id)).collect();
        let present = nodes.iter().position(|n| n.present);
        nodes.into_iter().nth(present.unwrap_or(0))
    }

    fn memory_integrity(&self) -> Option<bool> {
        code_integrity_options().map(|options| options & CODEINTEGRITY_HVCI_KMCI_ENABLED != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = r"ROOT\PAWNIO\0000";

    fn service(state: u32, exit_code: u32) -> Option<DriverService> {
        Some(DriverService {
            state,
            exit_code,
            specific_exit_code: 0,
        })
    }

    fn node(present: bool, problem: Option<u32>) -> Option<DeviceNode> {
        Some(DeviceNode {
            instance_id: ID.to_string(),
            present,
            started: problem.is_none(),
            problem,
        })
    }

    fn facts(
        service: Option<DriverService>,
        version: Option<DriverVersion>,
        device: Option<DeviceNode>,
    ) -> PawnIoFacts {
        PawnIoFacts {
            service_key: true,
            service,
            driver_version: version,
            device,
            memory_integrity: Some(false),
        }
    }

    fn classify(
        facts: &PawnIoFacts,
        failure: Option<&DeviceFailure>,
    ) -> (CpuTempCause, Option<CpuSensorRemedy>) {
        PawnIoDiagnosis::<FakeSystem>::classify(facts, failure)
    }

    fn open_failure(code: u32) -> DeviceFailure {
        DeviceFailure::new("open", Some(code), "failed")
    }

    const V22: Option<DriverVersion> = Some(DriverVersion::new(2, 2, 0));
    const V21: Option<DriverVersion> = Some(DriverVersion::new(2, 1, 0));

    #[test]
    fn no_service_key_means_pawnio_is_missing() {
        let mut facts = facts(None, None, None);
        facts.service_key = false;
        assert_eq!(
            classify(&facts, None),
            (
                CpuTempCause::PawnioMissing,
                Some(CpuSensorRemedy::InstallPawnIo)
            )
        );
    }

    #[test]
    fn a_driver_left_without_its_device_needs_a_repair() {
        // The reported PC: PawnIO 2.2.0, service running, device node removed by another tool.
        let facts = facts(service(SERVICE_RUNNING, 0), V22, None);
        let expected = (
            CpuTempCause::DeviceMissing,
            Some(CpuSensorRemedy::RepairPawnIo),
        );
        assert_eq!(classify(&facts, Some(&open_failure(2))), expected);
        let unknown_version = self::facts(service(SERVICE_RUNNING, 0), None, None);
        assert_eq!(classify(&unknown_version, Some(&open_failure(2))), expected);
        let phantom = self::facts(service(SERVICE_STOPPED, 1077), V22, node(false, None));
        assert_eq!(classify(&phantom, None), expected);
    }

    #[test]
    fn an_old_stopped_driver_is_started() {
        let facts = facts(service(SERVICE_STOPPED, 1077), V21, None);
        assert_eq!(
            classify(&facts, Some(&open_failure(2))),
            (
                CpuTempCause::DriverNotRunning {
                    exit_code: Some(1077)
                },
                Some(CpuSensorRemedy::StartDriver)
            )
        );
    }

    #[test]
    fn an_old_running_driver_without_a_device_is_repaired() {
        let facts = facts(service(SERVICE_RUNNING, 0), V21, None);
        assert_eq!(
            classify(&facts, Some(&open_failure(2))),
            (
                CpuTempCause::DeviceError {
                    step: "open".into(),
                    code: Some(2)
                },
                Some(CpuSensorRemedy::RepairPawnIo)
            )
        );
    }

    #[test]
    fn a_disabled_device_is_turned_on() {
        let facts = facts(service(SERVICE_STOPPED, 1077), V22, node(true, Some(22)));
        assert_eq!(
            classify(&facts, Some(&open_failure(2))),
            (
                CpuTempCause::DeviceDisabled,
                Some(CpuSensorRemedy::EnableDevice {
                    instance_id: ID.into()
                })
            )
        );
    }

    #[test]
    fn pending_restarts_ask_for_a_windows_restart() {
        let restart = (
            CpuTempCause::RestartPending,
            Some(CpuSensorRemedy::RestartWindows),
        );
        let problem = facts(service(SERVICE_STOPPED, 0), V22, node(true, Some(14)));
        assert_eq!(classify(&problem, None), restart);
        let stopping = facts(service(SERVICE_STOP_PENDING, 0), V22, node(true, None));
        assert_eq!(classify(&stopping, None), restart);
        let deleted = facts(service(SERVICE_STOPPED, 1072), V22, node(true, None));
        assert_eq!(classify(&deleted, None), restart);
    }

    #[test]
    fn a_blocked_driver_has_no_remedy() {
        for problem in [48, 52] {
            let facts = facts(service(SERVICE_STOPPED, 0), V22, node(true, Some(problem)));
            assert_eq!(
                classify(&facts, None),
                (CpuTempCause::DriverBlocked { code: problem }, None)
            );
        }
        for exit in [1275, 577] {
            let facts = facts(service(SERVICE_STOPPED, exit), V22, node(true, None));
            assert_eq!(
                classify(&facts, None),
                (CpuTempCause::DriverBlocked { code: exit }, None)
            );
        }
    }

    #[test]
    fn other_problem_codes_restart_the_device() {
        let facts = facts(service(SERVICE_STOPPED, 0), V22, node(true, Some(10)));
        assert_eq!(
            classify(&facts, None),
            (
                CpuTempCause::DeviceProblem { code: 10 },
                Some(CpuSensorRemedy::RestartDevice {
                    instance_id: ID.into()
                })
            )
        );
    }

    #[test]
    fn a_started_device_that_cannot_be_opened_is_a_device_error() {
        let facts = facts(service(SERVICE_RUNNING, 0), V22, node(true, None));
        assert_eq!(
            classify(&facts, Some(&open_failure(2))),
            (
                CpuTempCause::DeviceError {
                    step: "open".into(),
                    code: Some(2)
                },
                Some(CpuSensorRemedy::RestartDevice {
                    instance_id: ID.into()
                })
            )
        );
    }

    #[test]
    fn access_denied_has_no_remedy() {
        let facts = facts(service(SERVICE_RUNNING, 0), V22, node(true, None));
        assert_eq!(
            classify(&facts, Some(&open_failure(5))),
            (CpuTempCause::AccessDenied, None)
        );
    }

    #[test]
    fn a_driver_older_than_two_is_outdated() {
        let facts = facts(
            service(SERVICE_RUNNING, 0),
            Some(DriverVersion::new(1, 0, 0)),
            None,
        );
        assert_eq!(
            classify(&facts, None),
            (
                CpuTempCause::DriverOutdated {
                    version: "1.0.0".into()
                },
                Some(CpuSensorRemedy::RepairPawnIo)
            )
        );
    }

    #[test]
    fn a_module_load_failure_on_an_older_driver_is_outdated_and_on_a_current_one_a_device_error() {
        let load = DeviceFailure::new("module load", Some(1), "failed");
        let old = facts(service(SERVICE_RUNNING, 0), V21, node(true, None));
        assert_eq!(
            classify(&old, Some(&load)),
            (
                CpuTempCause::DriverOutdated {
                    version: "2.1.0".into()
                },
                Some(CpuSensorRemedy::RepairPawnIo)
            )
        );
        let current = facts(service(SERVICE_RUNNING, 0), V22, node(true, None));
        assert_eq!(
            classify(&current, Some(&load)),
            (
                CpuTempCause::DeviceError {
                    step: "module load".into(),
                    code: Some(1)
                },
                Some(CpuSensorRemedy::RestartDevice {
                    instance_id: ID.into()
                })
            )
        );
    }

    #[test]
    fn image_paths_resolve_against_the_windows_directory() {
        let root = r"C:\Windows";
        assert_eq!(
            resolve_image_path(r"\SystemRoot\System32\drivers\PawnIO.sys", root),
            PathBuf::from(r"C:\Windows").join(r"System32\drivers\PawnIO.sys")
        );
        assert_eq!(
            resolve_image_path(r"System32\drivers\PawnIO.sys", root),
            PathBuf::from(r"C:\Windows").join(r"System32\drivers\PawnIO.sys")
        );
        assert_eq!(
            resolve_image_path(r"\??\C:\Windows\System32\DriverStore\x\PawnIO.sys", root),
            PathBuf::from(r"C:\Windows\System32\DriverStore\x\PawnIO.sys")
        );
    }

    #[test]
    fn driver_versions_order_by_release() {
        assert!(DriverVersion::new(2, 1, 9) < DriverVersion::BUNDLED);
    }

    #[test]
    fn win32_errors_are_unwrapped_from_their_hresult() {
        let err = windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_0005u32 as i32));
        assert_eq!(win32_code(&err), 5);
    }

    struct FakeSystem(PawnIoFacts);

    impl PawnIoSystem for FakeSystem {
        fn service_key_exists(&self) -> bool {
            self.0.service_key
        }
        fn service(&self) -> Option<DriverService> {
            self.0.service
        }
        fn driver_version(&self) -> Option<DriverVersion> {
            self.0.driver_version
        }
        fn device(&self) -> Option<DeviceNode> {
            self.0.device.clone()
        }
        fn memory_integrity(&self) -> Option<bool> {
            self.0.memory_integrity
        }
    }

    #[test]
    fn a_diagnosis_carries_the_facts_and_the_failing_step() {
        let diagnosis = PawnIoDiagnosis::new(FakeSystem(facts(
            service(SERVICE_RUNNING, 0),
            V22,
            node(true, None),
        )))
        .diagnose(Some(&open_failure(2)));
        assert_eq!(diagnosis.facts.driver_version.as_deref(), Some("2.2.0"));
        assert_eq!(diagnosis.facts.service_state.as_deref(), Some("running"));
        assert_eq!(diagnosis.facts.device_instance_id.as_deref(), Some(ID));
        assert_eq!(diagnosis.facts.device_present, Some(true));
        assert_eq!(diagnosis.facts.last_error_code, Some(2));
        assert_eq!(diagnosis.facts.last_error_step.as_deref(), Some("open"));
        assert_eq!(diagnosis.facts.memory_integrity, Some(false));
    }

    #[test]
    fn the_fingerprint_changes_with_service_and_device_state() {
        let running = PawnIoDiagnosis::new(FakeSystem(facts(
            service(SERVICE_RUNNING, 0),
            V22,
            node(true, None),
        )));
        let disabled = PawnIoDiagnosis::new(FakeSystem(facts(
            service(SERVICE_RUNNING, 0),
            V22,
            node(true, Some(22)),
        )));
        assert_eq!(running.fingerprint(), running.fingerprint());
        assert_ne!(running.fingerprint(), disabled.fingerprint());
    }
}
