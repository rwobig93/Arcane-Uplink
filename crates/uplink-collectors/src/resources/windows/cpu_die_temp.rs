//! CPU package temperature through PawnIO (<https://pawnio.eu>) for PCs whose
//! firmware reports no thermal zone. Windows has no user-mode API for the
//! CPU's digital thermal sensor; PawnIO runs small signed modules in the
//! kernel, and this source talks to it solely through the device IO control
//! interface.
//!
//! The source never runs:
//! - outside the privileged agent: the device ACL admits only SYSTEM and
//!   Administrators, and the sampler only builds it in `Privileged` mode;
//! - in a virtual machine, whose hypervisor does not emulate the thermal MSRs;
//! - unless kernel code integrity is on without test signing or a kernel
//!   debugger - the only way the test-signed "Unrestricted" edition can load;
//! - with a module blob that does not match the SHA-256 pinned below.
//!
//! Device path and IOCTL codes follow PawnIO 2.1+ `pawnio_um.h`, the execute
//! call layout `PawnIOLib.cpp` (`pawnio_execute`), and the module functions
//! PawnIO.Modules `IntelMSR.p` (`ioctl_read_msr`) and `AMDFamily17.p`
//! (`ioctl_read_smn`).

use std::ffi::c_void;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use uplink_proto::resources::{CpuTempCause, TemperatureKind, TemperatureReading};
use windows::core::{w, HSTRING};
use windows::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemCodeIntegrityInformation,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GENERIC_READ, GENERIC_WRITE, HANDLE,
    WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_HANDLE,
    SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_STATUS_PROCESS,
    SERVICE_STOPPED,
};
use windows::Win32::System::Threading::{
    OpenMutexW, ReleaseMutex, WaitForSingleObject, MUTEX_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::System::WindowsProgramming::{
    CODEINTEGRITY_OPTION_DEBUGMODE_ENABLED, CODEINTEGRITY_OPTION_ENABLED,
    CODEINTEGRITY_OPTION_TESTSIGN, SYSTEM_CODEINTEGRITY_INFORMATION,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::resources::common::virt::VirtualMachine;

pub const LABEL: &str = "CPU package";

/// Driver service name PawnIO's INF registers; also the SCM name of the driver.
const SERVICE_NAME: &str = "PawnIO";
/// Driver service PawnIO's INF registers (`AddService = PawnIO`).
const SERVICE_KEY: &str = r"SYSTEM\CurrentControlSet\Services\PawnIO";
/// Directory next to the agent executable that holds the module blobs.
const MODULE_DIR: &str = "pawnio";

const DEVICE_TYPE: u32 = 41394;
/// `CTL_CODE(k_device_type, function, METHOD_BUFFERED, FILE_ANY_ACCESS)`.
const fn ctl_code(function: u32) -> u32 {
    (DEVICE_TYPE << 16) | (function << 2)
}
const IOCTL_PIO_LOAD_BINARY: u32 = ctl_code(0x821);
const IOCTL_PIO_EXECUTE_FN: u32 = ctl_code(0x841);
const IOCTL_PIO_VERSION: u32 = ctl_code(0x861);
/// A module function name travels as a zero-padded prefix of this length.
const FN_NAME_LENGTH: usize = 32;

const MSR_IA32_TEMPERATURE_TARGET: u64 = 0x1A2;
const MSR_IA32_PACKAGE_THERM_STATUS: u64 = 0x1B1;
/// `THM_TCON_CUR_TMP`, the Tctl register of AMD Family 17h to 1Ah.
const SMN_THM_TCON_CUR_TMP: u64 = 0x0005_9800;
/// How long a sample waits for another hardware monitor to release the PCI
/// bus mutex before it skips the read.
const PCI_BUS_WAIT_MS: u32 = 50;

const MIN_PLAUSIBLE_C: f64 = 1.0;
const MAX_PLAUSIBLE_C: f64 = 150.0;

/// While PawnIO is missing or its driver stopped, it is checked this often so a fresh install
/// or a driver the user just started is picked up without restarting the agent.
const MISSING_PROBE_INTERVAL: Duration = Duration::from_secs(5);
/// A device or module failure is retried this often.
const RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// A blob, signing-mode or similar cause is re-checked this slowly: the user fixes it with a
/// reinstall or a restart, never within seconds.
const SLOW_REPROBE_INTERVAL: Duration = Duration::from_secs(300);
/// Consecutive failed reads after which the device is reopened.
const MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// A signed PawnIO module this source loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuModule {
    IntelMsr,
    AmdFamily17,
}

impl CpuModule {
    pub fn file_name(self) -> &'static str {
        match self {
            Self::IntelMsr => "IntelMSR.bin",
            Self::AmdFamily17 => "AMDFamily17.bin",
        }
    }

    /// SHA-256 of the signed blob in PawnIO.Modules release 0.2.12;
    /// `scripts/ci/Build-Windows.ps1` pins the same digests when staging them.
    pub fn sha256_hex(self) -> &'static str {
        match self {
            Self::IntelMsr => "30a5a302283de1e080dfee99e686eca91d7e53e911095cb91a320fb961f1ce12",
            Self::AmdFamily17 => "dae74615761b78bdf064dfb3e136252ddcc6fc727d88f14738d0e5800d427a91",
        }
    }
}

/// The CPU as CPUID reports it, which picks the module to load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuIdentity {
    Intel,
    Amd { family: u32, brand: String },
    Other,
}

impl CpuIdentity {
    pub fn current() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            let vendor = cpuid(0);
            let mut name = [0u8; 12];
            name[..4].copy_from_slice(&vendor.ebx.to_le_bytes());
            name[4..8].copy_from_slice(&vendor.edx.to_le_bytes());
            name[8..].copy_from_slice(&vendor.ecx.to_le_bytes());
            match &name {
                b"GenuineIntel" => Self::Intel,
                b"AuthenticAMD" => Self::Amd {
                    family: family_from_signature(cpuid(1).eax),
                    brand: brand_string(),
                },
                _ => Self::Other,
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            Self::Other
        }
    }

    /// The module that reads this CPU's package temperature, if any.
    pub fn module(&self) -> Option<CpuModule> {
        match self {
            Self::Intel => Some(CpuModule::IntelMsr),
            Self::Amd { family, .. } if (0x17..=0x1A).contains(family) => {
                Some(CpuModule::AmdFamily17)
            }
            _ => None,
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn cpuid(leaf: u32) -> std::arch::x86_64::CpuidResult {
    // SAFETY: CPUID exists on every x86_64 CPU and has no side effects.
    #[allow(unused_unsafe)]
    let result = unsafe { std::arch::x86_64::__cpuid(leaf) };
    result
}

/// The processor brand string (CPUID leaves 0x80000002 to 0x80000004).
#[cfg(target_arch = "x86_64")]
fn brand_string() -> String {
    if cpuid(0x8000_0000).eax < 0x8000_0004 {
        return String::new();
    }
    let bytes: Vec<u8> = (0x8000_0002..=0x8000_0004u32)
        .flat_map(|leaf| {
            let r = cpuid(leaf);
            [r.eax, r.ebx, r.ecx, r.edx]
        })
        .flat_map(u32::to_le_bytes)
        .take_while(|&b| b != 0)
        .collect();
    String::from_utf8_lossy(&bytes).trim().to_string()
}

/// Display family from the CPUID leaf 1 signature: the extended family is
/// added only when the base family is 0xF.
pub fn family_from_signature(eax: u32) -> u32 {
    let base = (eax >> 8) & 0xF;
    if base == 0xF {
        base + ((eax >> 20) & 0xFF)
    } else {
        base
    }
}

fn plausible(celsius: f64) -> Option<f64> {
    (MIN_PLAUSIBLE_C..=MAX_PLAUSIBLE_C)
        .contains(&celsius)
        .then_some(celsius)
}

/// Intel package temperature (SDM vol. 4): `IA32_TEMPERATURE_TARGET[23:16]`
/// is TjMax and `IA32_PACKAGE_THERM_STATUS[23:16]` the digital readout in
/// degrees below it, valid only while bit 31 is set. Recent CPUs use the
/// full byte, older ones leave bit 23 clear, so the same mask fits both.
pub fn intel_package_celsius(tjmax_msr: u64, status_msr: u64) -> Option<f64> {
    let tjmax = (tjmax_msr >> 16) & 0xFF;
    if tjmax == 0 || status_msr & (1 << 31) == 0 {
        return None;
    }
    let readout = (status_msr >> 16) & 0xFF;
    plausible(tjmax as f64 - readout as f64)
}

/// AMD Family 17h to 1Ah Tctl from `THM_TCON_CUR_TMP`: `CurTmp[31:21]` in
/// 0.125 C steps, shifted down 49 C when `CUR_TEMP_RANGE_SEL` (bit 19) is set
/// or both `CUR_TEMP_TJ_SEL` bits (17:16) are set.
pub fn amd_tctl_celsius(register: u32) -> Option<f64> {
    let mut celsius = f64::from(register >> 21) * 0.125;
    if register & (1 << 19) != 0 || (register >> 16) & 0b11 == 0b11 {
        celsius -= 49.0;
    }
    plausible(celsius)
}

/// Degrees some early Zen parts add to Tctl over the die temperature (Tdie);
/// every later part reports Tdie directly.
pub fn amd_tdie_offset(family: u32, brand: &str) -> f64 {
    const OFFSETS: [(&str, f64); 6] = [
        ("AMD Ryzen 5 1600X", 20.0),
        ("AMD Ryzen 7 1700X", 20.0),
        ("AMD Ryzen 7 1800X", 20.0),
        ("AMD Ryzen 7 2700X", 10.0),
        ("AMD Ryzen Threadripper 19", 27.0),
        ("AMD Ryzen Threadripper 29", 27.0),
    ];
    if family != 0x17 {
        return 0.0;
    }
    OFFSETS
        .iter()
        .find(|(name, _)| brand.contains(name))
        .map_or(0.0, |&(_, offset)| offset)
}

/// Whether the kernel only loads properly signed drivers: code integrity on,
/// test signing off and no kernel debugger allowing unsigned code. Hypervisor-enforced
/// code integrity (Memory integrity) sets its own `HVCI_*` bits on top of
/// `CODEINTEGRITY_OPTION_ENABLED`, so it needs no separate check and never counts against it.
pub fn kernel_signing_enforced(options: u32) -> bool {
    options & CODEINTEGRITY_OPTION_ENABLED != 0
        && options & (CODEINTEGRITY_OPTION_TESTSIGN | CODEINTEGRITY_OPTION_DEBUGMODE_ENABLED) == 0
}

fn code_integrity_options() -> Option<u32> {
    let size = std::mem::size_of::<SYSTEM_CODEINTEGRITY_INFORMATION>() as u32;
    let mut info = SYSTEM_CODEINTEGRITY_INFORMATION {
        Length: size,
        CodeIntegrityOptions: 0,
    };
    let mut returned = 0u32;
    // SAFETY: `info` is a writable buffer of `size` bytes with `Length` set, as the class needs.
    let status = unsafe {
        NtQuerySystemInformation(
            SystemCodeIntegrityInformation,
            (&mut info as *mut SYSTEM_CODEINTEGRITY_INFORMATION).cast(),
            size,
            &mut returned,
        )
    };
    status.is_ok().then_some(info.CodeIntegrityOptions)
}

fn sha256_hex(data: &[u8]) -> Option<String> {
    let mut digest = [0u8; 32];
    // SAFETY: the SHA-256 pseudo-handle needs no setup; both buffers outlive the call.
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut digest) };
    status
        .is_ok()
        .then(|| digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// Why the source could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    VirtualMachine,
    UnsupportedCpu,
    /// The module blob is missing or unreadable (a development build).
    ModuleUnavailable(String),
    ModuleMismatch,
    /// Test signing or a kernel debugger is on, so an unofficial PawnIO edition could be loaded.
    UntrustedKernelSigning,
    NotInstalled,
    /// Installed, but the driver service is stopped so the device does not exist.
    DriverNotRunning {
        exit_code: Option<u32>,
    },
    Device {
        step: &'static str,
        detail: String,
    },
}

impl OpenError {
    /// When to try again; `None` for causes no retry can fix.
    fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::NotInstalled | Self::DriverNotRunning { .. } => Some(MISSING_PROBE_INTERVAL),
            Self::Device { .. } => Some(RETRY_INTERVAL),
            Self::ModuleUnavailable(_) | Self::ModuleMismatch | Self::UntrustedKernelSigning => {
                Some(SLOW_REPROBE_INTERVAL)
            }
            Self::VirtualMachine | Self::UnsupportedCpu => None,
        }
    }

    /// The cause the app is told about; `None` on a virtual machine, which has its own reason.
    pub fn cause(&self) -> Option<CpuTempCause> {
        Some(match self {
            Self::VirtualMachine => return None,
            Self::UnsupportedCpu => CpuTempCause::UnsupportedCpu,
            Self::ModuleUnavailable(_) => CpuTempCause::ModuleMissing,
            Self::ModuleMismatch => CpuTempCause::ModuleMismatch,
            Self::UntrustedKernelSigning => CpuTempCause::KernelSigningUntrusted,
            Self::NotInstalled => CpuTempCause::PawnioMissing,
            Self::DriverNotRunning { exit_code } => CpuTempCause::DriverNotRunning {
                exit_code: *exit_code,
            },
            Self::Device { step, .. } => CpuTempCause::DeviceError {
                step: (*step).to_string(),
            },
        })
    }

    fn device(step: &'static str, detail: impl fmt::Display) -> Self {
        Self::Device {
            step,
            detail: detail.to_string(),
        }
    }
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VirtualMachine => f.write_str("virtual machine"),
            Self::UnsupportedCpu => f.write_str("no PawnIO module for this CPU"),
            Self::ModuleUnavailable(detail) => write!(f, "module unavailable: {detail}"),
            Self::ModuleMismatch => f.write_str("module does not match its pinned SHA-256"),
            Self::UntrustedKernelSigning => {
                f.write_str("kernel test signing or debugging is enabled")
            }
            Self::NotInstalled => f.write_str("PawnIO is not installed"),
            Self::DriverNotRunning { exit_code } => match exit_code {
                Some(code) => write!(f, "PawnIO driver is not running (exit code {code})"),
                None => f.write_str("PawnIO driver is not running"),
            },
            Self::Device { step, detail } => write!(f, "PawnIO device {step}: {detail}"),
        }
    }
}

/// Refuses a module blob whose SHA-256 differs from the pinned digest.
pub fn verify_module(blob: &[u8], module: CpuModule) -> Result<(), OpenError> {
    match sha256_hex(blob) {
        Some(digest) if digest == module.sha256_hex() => Ok(()),
        _ => Err(OpenError::ModuleMismatch),
    }
}

/// The verified blob of `module` from `dir`.
pub fn load_module_blob(dir: &Path, module: CpuModule) -> Result<Vec<u8>, OpenError> {
    let path = dir.join(module.file_name());
    let blob = std::fs::read(&path)
        .map_err(|err| OpenError::ModuleUnavailable(format!("{}: {err}", path.display())))?;
    verify_module(&blob, module)?;
    Ok(blob)
}

/// `pawnio\` next to the running executable.
fn default_module_dir() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join(MODULE_DIR))
}

/// Input of `IOCTL_PIO_EXECUTE_FN`: the function name zero-padded to
/// [`FN_NAME_LENGTH`] bytes, then the arguments as little-endian u64 cells.
pub fn execute_input(function: &str, args: &[u64]) -> Option<Vec<u8>> {
    let name = function.as_bytes();
    if name.len() >= FN_NAME_LENGTH {
        return None;
    }
    let mut input = vec![0u8; FN_NAME_LENGTH];
    input[..name.len()].copy_from_slice(name);
    input.extend(args.iter().flat_map(|arg| arg.to_le_bytes()));
    Some(input)
}

/// Cheap presence check for PawnIO, used to pick up a fresh install.
pub struct PawnIoProbe;

impl PawnIoProbe {
    /// Whether PawnIO's driver service is registered.
    pub fn is_installed() -> bool {
        windows_registry::LOCAL_MACHINE.open(SERVICE_KEY).is_ok()
    }
}

/// What the service control manager reports for the PawnIO driver service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverService {
    pub stopped: bool,
    pub exit_code: u32,
}

impl DriverService {
    /// The service's current state, `None` when it cannot be queried.
    fn query() -> Option<Self> {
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
                std::mem::size_of::<SERVICE_STATUS_PROCESS>(),
            )
        };
        let mut needed = 0u32;
        // SAFETY: `service` is open with query access and `bytes` is a writable buffer.
        unsafe {
            QueryServiceStatusEx(service.0, SC_STATUS_PROCESS_INFO, Some(bytes), &mut needed)
        }
        .ok()?;
        Some(Self {
            stopped: status.dwCurrentState == SERVICE_STOPPED,
            exit_code: status.dwWin32ExitCode,
        })
    }
}

/// Why the device could not be opened. A missing device node with a stopped driver service means
/// the driver was never loaded, which the user can fix; anything else is a plain device error.
fn open_failure(device_missing: bool, service: Option<DriverService>, detail: &str) -> OpenError {
    match service {
        Some(service) if device_missing && service.stopped => OpenError::DriverNotRunning {
            exit_code: Some(service.exit_code),
        },
        _ => OpenError::device("open", detail),
    }
}

/// A handle to `\Device\PawnIO`; one module is loaded per handle.
struct PawnIoDevice(HANDLE);

// The handle is only used by the sampler thread that owns the source.
unsafe impl Send for PawnIoDevice {}

impl Drop for PawnIoDevice {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by `open` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl PawnIoDevice {
    fn open() -> Result<Self, OpenError> {
        // SAFETY: the path is a static nul-terminated wide string.
        let handle = unsafe {
            CreateFileW(
                w!(r"\\?\GLOBALROOT\Device\PawnIO"),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|err| {
            let missing = [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
                .iter()
                .any(|code| err.code() == code.to_hresult());
            let service = missing.then(DriverService::query).flatten();
            open_failure(missing, service, &err.to_string())
        })?;
        Ok(Self(handle))
    }

    fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> windows::core::Result<()> {
        let mut returned = 0u32;
        // SAFETY: both buffers outlive the synchronous call and their lengths are passed.
        unsafe {
            DeviceIoControl(
                self.0,
                code,
                (!input.is_empty()).then_some(input.as_ptr().cast::<c_void>()),
                input.len() as u32,
                (!output.is_empty()).then_some(output.as_mut_ptr().cast::<c_void>()),
                output.len() as u32,
                Some(&mut returned),
                None,
            )
        }
    }

    /// Driver version as `major << 16 | minor << 8 | patch`.
    fn version(&self) -> Option<u32> {
        let mut out = [0u8; 4];
        self.ioctl(IOCTL_PIO_VERSION, &[], &mut out).ok()?;
        Some(u32::from_le_bytes(out))
    }

    fn load(&self, blob: &[u8]) -> Result<(), OpenError> {
        self.ioctl(IOCTL_PIO_LOAD_BINARY, blob, &mut [])
            .map_err(|err| OpenError::device("module load", err))
    }

    /// Calls a one-argument, one-result module function.
    fn call(&self, function: &str, arg: u64) -> Option<u64> {
        let input = execute_input(function, &[arg])?;
        let mut out = [0u8; 8];
        self.ioctl(IOCTL_PIO_EXECUTE_FN, &input, &mut out).ok()?;
        Some(u64::from_le_bytes(out))
    }

    fn read_msr(&self, msr: u64) -> Option<u64> {
        self.call("ioctl_read_msr", msr)
    }

    fn read_smn(&self, address: u64) -> Option<u32> {
        self.call("ioctl_read_smn", address).map(|v| v as u32)
    }
}

/// `Global\Access_PCI`, the named mutex hardware monitors (LibreHardwareMonitor
/// among them) hold around PCI config index/data accesses such as an SMN read.
/// It is only opened, never created: when no other monitor created it there is
/// nobody to coordinate with.
#[derive(Default)]
struct PciBusLock(Option<HANDLE>);

// Only used by the sampler thread that owns the source.
unsafe impl Send for PciBusLock {}

impl Drop for PciBusLock {
    fn drop(&mut self) {
        if let Some(mutex) = self.0 {
            // SAFETY: opened by `with` and closed once.
            let _ = unsafe { CloseHandle(mutex) };
        }
    }
}

impl PciBusLock {
    /// Runs `read` while holding the mutex when it exists; `None` when another
    /// monitor holds it for longer than [`PCI_BUS_WAIT_MS`].
    fn with<T>(&mut self, read: impl FnOnce() -> T) -> Option<T> {
        if self.0.is_none() {
            // SAFETY: the name is a static nul-terminated wide string.
            self.0 = unsafe {
                OpenMutexW(
                    SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE,
                    false,
                    w!(r"Global\Access_PCI"),
                )
            }
            .ok();
        }
        let Some(mutex) = self.0 else {
            return Some(read());
        };
        // SAFETY: `mutex` is an open mutex handle owned by `self`.
        let wait = unsafe { WaitForSingleObject(mutex, PCI_BUS_WAIT_MS) };
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            return None;
        }
        let value = read();
        // SAFETY: this thread acquired the mutex above.
        let _ = unsafe { ReleaseMutex(mutex) };
        Some(value)
    }
}

enum PackageSensor {
    Intel {
        tjmax_msr: u64,
    },
    Amd {
        tdie_offset: f64,
        pci_bus: PciBusLock,
    },
}

/// A reading source the sampler polls; a seam so the retry logic is testable.
pub trait Thermometer: Send {
    fn read_celsius(&mut self) -> Option<f64>;
}

/// The CPU package sensor read through an open PawnIO device.
pub struct CpuDieTemperatureSource {
    device: PawnIoDevice,
    sensor: PackageSensor,
}

impl CpuDieTemperatureSource {
    /// Opens the sensor for this machine, using the module blobs next to the
    /// running executable.
    pub fn open(vm: Option<VirtualMachine>) -> Result<Self, OpenError> {
        let dir = default_module_dir()
            .ok_or_else(|| OpenError::ModuleUnavailable("executable path unknown".into()))?;
        Self::open_with(vm, &CpuIdentity::current(), &dir)
    }

    /// Checks run cheapest and least privileged first, so a virtual machine,
    /// an unsupported CPU or a bad module never touches PawnIO.
    pub fn open_with(
        vm: Option<VirtualMachine>,
        cpu: &CpuIdentity,
        module_dir: &Path,
    ) -> Result<Self, OpenError> {
        if vm.is_some() {
            return Err(OpenError::VirtualMachine);
        }
        let module = cpu.module().ok_or(OpenError::UnsupportedCpu)?;
        let blob = load_module_blob(module_dir, module)?;
        if !PawnIoProbe::is_installed() {
            return Err(OpenError::NotInstalled);
        }
        if !code_integrity_options().is_some_and(kernel_signing_enforced) {
            return Err(OpenError::UntrustedKernelSigning);
        }
        let device = PawnIoDevice::open()?;
        device.load(&blob)?;
        let sensor = match (module, cpu) {
            (CpuModule::IntelMsr, _) => {
                let tjmax_msr = device
                    .read_msr(MSR_IA32_TEMPERATURE_TARGET)
                    .ok_or_else(|| OpenError::device("tjmax read", "no value returned"))?;
                if (tjmax_msr >> 16) & 0xFF == 0 {
                    return Err(OpenError::UnsupportedCpu);
                }
                PackageSensor::Intel { tjmax_msr }
            }
            (CpuModule::AmdFamily17, CpuIdentity::Amd { family, brand }) => PackageSensor::Amd {
                tdie_offset: amd_tdie_offset(*family, brand),
                pci_bus: PciBusLock::default(),
            },
            (CpuModule::AmdFamily17, _) => return Err(OpenError::UnsupportedCpu),
        };
        tracing::info!(
            module = module.file_name(),
            driver_version = ?device.version(),
            "PawnIO CPU package sensor opened"
        );
        Ok(Self { device, sensor })
    }
}

impl Thermometer for CpuDieTemperatureSource {
    fn read_celsius(&mut self) -> Option<f64> {
        let device = &self.device;
        match &mut self.sensor {
            PackageSensor::Intel { tjmax_msr } => {
                let status = device.read_msr(MSR_IA32_PACKAGE_THERM_STATUS)?;
                intel_package_celsius(*tjmax_msr, status)
            }
            PackageSensor::Amd {
                tdie_offset,
                pci_bus,
            } => {
                let register = pci_bus.with(|| device.read_smn(SMN_THM_TCON_CUR_TMP))??;
                plausible(amd_tctl_celsius(register)? - *tdie_offset)
            }
        }
    }
}

/// What [`CpuDieTemperature`] opens; a seam so the retry logic is testable.
pub trait ThermometerHost: Send {
    fn installed(&self) -> bool;
    fn open(&mut self) -> Result<Box<dyn Thermometer>, OpenError>;
}

/// The real host: PawnIO on this machine.
pub struct PawnIoHost {
    vm: Option<VirtualMachine>,
}

impl ThermometerHost for PawnIoHost {
    fn installed(&self) -> bool {
        PawnIoProbe::is_installed()
    }

    fn open(&mut self) -> Result<Box<dyn Thermometer>, OpenError> {
        CpuDieTemperatureSource::open(self.vm).map(|s| Box::new(s) as Box<dyn Thermometer>)
    }
}

enum ProbeState {
    Reading {
        thermometer: Box<dyn Thermometer>,
        failures: u32,
        last: Option<f64>,
    },
    Waiting {
        cause: OpenError,
        retry_at: Instant,
    },
    /// Nothing a retry can fix; the cause stays for the app to explain.
    Off(OpenError),
}

/// Keeps the CPU package sensor open for the sampler: re-probes while PawnIO
/// is missing, stopped or its device failed (slowly for causes only a reinstall
/// or restart fixes), and stops for good on anything else. Logs each distinct
/// cause once at info level.
pub struct CpuDieTemperature<H: ThermometerHost = PawnIoHost> {
    host: H,
    state: ProbeState,
    /// The cause last logged, so a retry that fails the same way stays quiet.
    reported: Option<OpenError>,
}

impl CpuDieTemperature<PawnIoHost> {
    pub fn new(vm: Option<VirtualMachine>) -> Self {
        Self::with_host(PawnIoHost { vm }, Instant::now())
    }
}

impl<H: ThermometerHost> CpuDieTemperature<H> {
    pub fn with_host(host: H, now: Instant) -> Self {
        let mut probe = Self {
            host,
            // Replaced by the first probe below.
            state: ProbeState::Off(OpenError::NotInstalled),
            reported: None,
        };
        probe.try_open(now);
        probe
    }

    fn try_open(&mut self, now: Instant) {
        self.state = match self.host.open() {
            Ok(thermometer) => {
                self.reported = None;
                ProbeState::Reading {
                    thermometer,
                    failures: 0,
                    last: None,
                }
            }
            Err(cause) => {
                self.report(&cause);
                match cause.retry_after() {
                    Some(delay) => ProbeState::Waiting {
                        cause,
                        retry_at: now + delay,
                    },
                    None => ProbeState::Off(cause),
                }
            }
        };
    }

    fn report(&mut self, cause: &OpenError) {
        if self.reported.as_ref() == Some(cause) {
            return;
        }
        match cause.retry_after() {
            Some(delay) => tracing::info!(
                %cause,
                retry_secs = delay.as_secs(),
                "CPU package sensor unavailable; will retry"
            ),
            None => tracing::info!(%cause, "CPU package sensor off"),
        }
        self.reported = Some(cause.clone());
    }

    /// Why the sensor is not reading, `None` while it reads.
    pub fn cause(&self) -> Option<&OpenError> {
        match &self.state {
            ProbeState::Waiting { cause, .. } | ProbeState::Off(cause) => Some(cause),
            ProbeState::Reading { .. } => None,
        }
    }

    /// This tick's reading. A failed read repeats the last value until
    /// [`MAX_CONSECUTIVE_FAILURES`] in a row, then the device is reopened.
    pub fn sample(&mut self, now: Instant) -> Option<TemperatureReading> {
        if let ProbeState::Waiting { cause, retry_at } = &mut self.state {
            if now < *retry_at {
                return None;
            }
            if *cause == OpenError::NotInstalled && !self.host.installed() {
                *retry_at = now + MISSING_PROBE_INTERVAL;
                return None;
            }
            self.try_open(now);
        }
        let ProbeState::Reading {
            thermometer,
            failures,
            last,
        } = &mut self.state
        else {
            return None;
        };
        match thermometer.read_celsius() {
            Some(celsius) => {
                *failures = 0;
                *last = Some(celsius);
            }
            None => {
                *failures += 1;
                if *failures >= MAX_CONSECUTIVE_FAILURES {
                    let cause = OpenError::device("reads", "reads keep failing");
                    self.report(&cause);
                    self.state = ProbeState::Waiting {
                        cause,
                        retry_at: now + RETRY_INTERVAL,
                    };
                    return None;
                }
            }
        }
        last.map(|celsius| TemperatureReading {
            label: LABEL.to_string(),
            celsius,
            kind: TemperatureKind::Cpu,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use super::*;

    #[test]
    fn ioctl_codes_match_the_pawnio_header() {
        assert_eq!(IOCTL_PIO_LOAD_BINARY, 0xA1B2_2084);
        assert_eq!(IOCTL_PIO_EXECUTE_FN, 0xA1B2_2104);
        assert_eq!(IOCTL_PIO_VERSION, 0xA1B2_2184);
    }

    #[test]
    fn execute_input_pads_the_name_and_appends_little_endian_cells() {
        let input = execute_input("ioctl_read_msr", &[0x1B1]).unwrap();
        assert_eq!(input.len(), FN_NAME_LENGTH + 8);
        assert_eq!(&input[..14], b"ioctl_read_msr");
        assert!(input[14..FN_NAME_LENGTH].iter().all(|&b| b == 0));
        assert_eq!(&input[FN_NAME_LENGTH..], &0x1B1u64.to_le_bytes());
        assert_eq!(execute_input(&"x".repeat(FN_NAME_LENGTH), &[]), None);
    }

    #[test]
    fn intel_package_temperature_is_tjmax_minus_the_readout() {
        let tjmax = 100u64 << 16;
        let status = (1u64 << 31) | (35 << 16);
        assert_eq!(intel_package_celsius(tjmax, status), Some(65.0));
    }

    #[test]
    fn intel_readings_without_the_valid_bit_or_tjmax_are_dropped() {
        let tjmax = 100u64 << 16;
        assert_eq!(intel_package_celsius(tjmax, 35 << 16), None);
        assert_eq!(intel_package_celsius(0, (1 << 31) | (35 << 16)), None);
        // A readout above TjMax would be below freezing for a running CPU.
        assert_eq!(intel_package_celsius(tjmax, (1 << 31) | (120 << 16)), None);
    }

    #[test]
    fn intel_readout_uses_bits_23_to_16() {
        let tjmax = (105u64 << 16) | 0xFF00_0000;
        let status = (1u64 << 31) | (40 << 16) | 0x7F;
        assert_eq!(intel_package_celsius(tjmax, status), Some(65.0));
    }

    #[test]
    fn amd_tctl_decodes_eighth_degree_steps() {
        // 400 * 0.125 = 50 C.
        assert_eq!(amd_tctl_celsius(400 << 21), Some(50.0));
        assert_eq!(amd_tctl_celsius((401 << 21) | 0x1FFFF), Some(50.125));
    }

    #[test]
    fn amd_range_select_or_both_tj_select_bits_shift_down_49() {
        let raw = 800u32 << 21; // 100 C before the shift
        assert_eq!(amd_tctl_celsius(raw | (1 << 19)), Some(51.0));
        assert_eq!(amd_tctl_celsius(raw | (0b11 << 16)), Some(51.0));
        assert_eq!(amd_tctl_celsius(raw | (0b01 << 16)), Some(100.0));
    }

    #[test]
    fn amd_zero_or_out_of_range_registers_are_dropped() {
        assert_eq!(amd_tctl_celsius(0), None);
        assert_eq!(amd_tctl_celsius(0x7FF << 21), None);
    }

    #[test]
    fn only_early_zen_parts_carry_a_tdie_offset() {
        assert_eq!(
            amd_tdie_offset(0x17, "AMD Ryzen 7 1800X Eight-Core Processor"),
            20.0
        );
        assert_eq!(
            amd_tdie_offset(0x17, "AMD Ryzen 7 2700X Eight-Core Processor"),
            10.0
        );
        assert_eq!(
            amd_tdie_offset(0x17, "AMD Ryzen Threadripper 1950X 16-Core"),
            27.0
        );
        assert_eq!(
            amd_tdie_offset(0x17, "AMD Ryzen 7 3700X 8-Core Processor"),
            0.0
        );
        assert_eq!(amd_tdie_offset(0x19, "AMD Ryzen 7 1800X"), 0.0);
    }

    #[test]
    fn family_adds_the_extended_family_only_for_base_f() {
        // Zen 3 (family 19h): base F, extended 0Ah.
        assert_eq!(family_from_signature(0x00A2_0F10), 0x19);
        // Intel family 6 ignores the extended field.
        assert_eq!(family_from_signature(0x0009_06A3), 6);
    }

    #[test]
    fn module_follows_vendor_and_family() {
        assert_eq!(CpuIdentity::Intel.module(), Some(CpuModule::IntelMsr));
        let amd = |family| CpuIdentity::Amd {
            family,
            brand: String::new(),
        };
        assert_eq!(amd(0x17).module(), Some(CpuModule::AmdFamily17));
        assert_eq!(amd(0x1A).module(), Some(CpuModule::AmdFamily17));
        assert_eq!(amd(0x15).module(), None);
        assert_eq!(CpuIdentity::Other.module(), None);
    }

    #[test]
    fn signing_must_be_enforced_without_test_signing_or_a_debugger() {
        let on = CODEINTEGRITY_OPTION_ENABLED;
        assert!(kernel_signing_enforced(on));
        assert!(!kernel_signing_enforced(0));
        assert!(!kernel_signing_enforced(on | CODEINTEGRITY_OPTION_TESTSIGN));
        assert!(!kernel_signing_enforced(
            on | CODEINTEGRITY_OPTION_DEBUGMODE_ENABLED
        ));
    }

    #[test]
    fn sha256_matches_a_known_digest() {
        assert_eq!(
            sha256_hex(b"abc").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn a_module_blob_that_differs_from_its_pin_is_refused() {
        assert_eq!(
            verify_module(b"not a module", CpuModule::IntelMsr),
            Err(OpenError::ModuleMismatch)
        );
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("uplink-cpu-die-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn open_refuses_a_virtual_machine_before_anything_else() {
        let dir = scratch_dir("vm");
        let opened = CpuDieTemperatureSource::open_with(
            Some(VirtualMachine::Qemu),
            &CpuIdentity::Intel,
            &dir,
        );
        assert_eq!(opened.err(), Some(OpenError::VirtualMachine));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn open_refuses_a_module_that_does_not_match_its_pin() {
        let dir = scratch_dir("mismatch");
        std::fs::write(dir.join(CpuModule::IntelMsr.file_name()), b"tampered").unwrap();
        let opened = CpuDieTemperatureSource::open_with(None, &CpuIdentity::Intel, &dir);
        assert_eq!(opened.err(), Some(OpenError::ModuleMismatch));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn open_reports_a_missing_module_and_an_unsupported_cpu() {
        let dir = scratch_dir("missing");
        let opened = CpuDieTemperatureSource::open_with(None, &CpuIdentity::Intel, &dir);
        assert!(matches!(
            opened.err(),
            Some(OpenError::ModuleUnavailable(_))
        ));
        let opened = CpuDieTemperatureSource::open_with(None, &CpuIdentity::Other, &dir);
        assert_eq!(opened.err(), Some(OpenError::UnsupportedCpu));
        let _ = std::fs::remove_dir_all(dir);
    }

    struct FakeThermometer(VecDeque<Option<f64>>);

    impl Thermometer for FakeThermometer {
        fn read_celsius(&mut self) -> Option<f64> {
            self.0.pop_front().flatten()
        }
    }

    /// Scripted open results; `installed` flips what the cheap probe reports.
    struct FakeHost {
        installed: Arc<AtomicBool>,
        opens: VecDeque<Result<Vec<Option<f64>>, OpenError>>,
        open_calls: usize,
    }

    impl ThermometerHost for FakeHost {
        fn installed(&self) -> bool {
            self.installed.load(Ordering::SeqCst)
        }

        fn open(&mut self) -> Result<Box<dyn Thermometer>, OpenError> {
            self.open_calls += 1;
            match self.opens.pop_front() {
                Some(Ok(reads)) => Ok(Box::new(FakeThermometer(reads.into()))),
                Some(Err(cause)) => Err(cause),
                None => Err(OpenError::UnsupportedCpu),
            }
        }
    }

    fn host(
        installed: bool,
        opens: Vec<Result<Vec<Option<f64>>, OpenError>>,
    ) -> (FakeHost, Arc<AtomicBool>) {
        let flag = Arc::new(AtomicBool::new(installed));
        (
            FakeHost {
                installed: flag.clone(),
                opens: opens.into(),
                open_calls: 0,
            },
            flag,
        )
    }

    fn celsius(reading: Option<TemperatureReading>) -> Option<f64> {
        reading.map(|r| {
            assert_eq!(r.label, LABEL);
            assert_eq!(r.kind, TemperatureKind::Cpu);
            r.celsius
        })
    }

    #[test]
    fn a_fresh_install_is_picked_up_without_a_restart() {
        let start = Instant::now();
        let (fake, installed) = host(
            false,
            vec![Err(OpenError::NotInstalled), Ok(vec![Some(48.0)])],
        );
        let mut probe = CpuDieTemperature::with_host(fake, start);
        assert_eq!(probe.cause(), Some(&OpenError::NotInstalled));
        assert_eq!(probe.sample(start + MISSING_PROBE_INTERVAL), None);
        assert_eq!(probe.host.open_calls, 1, "absent PawnIO is only probed");

        installed.store(true, Ordering::SeqCst);
        let later = start + MISSING_PROBE_INTERVAL * 2;
        assert_eq!(celsius(probe.sample(later)), Some(48.0));
        assert_eq!(probe.cause(), None);
    }

    fn busy() -> OpenError {
        OpenError::device("open", "busy")
    }

    #[test]
    fn causes_a_retry_cannot_fix_switch_the_source_off_for_good() {
        let start = Instant::now();
        for cause in [OpenError::VirtualMachine, OpenError::UnsupportedCpu] {
            let (fake, _) = host(true, vec![Err(cause.clone())]);
            let mut probe = CpuDieTemperature::with_host(fake, start);
            assert_eq!(probe.cause(), Some(&cause));
            assert_eq!(probe.sample(start + SLOW_REPROBE_INTERVAL * 10), None);
            assert_eq!(probe.host.open_calls, 1, "{cause}");
        }
    }

    #[test]
    fn module_and_signing_causes_are_re_probed_every_five_minutes() {
        let start = Instant::now();
        for cause in [
            OpenError::ModuleUnavailable("pawnio\\IntelMSR.bin: not found".into()),
            OpenError::ModuleMismatch,
            OpenError::UntrustedKernelSigning,
        ] {
            let (fake, _) = host(true, vec![Err(cause.clone()), Ok(vec![Some(50.0)])]);
            let mut probe = CpuDieTemperature::with_host(fake, start);
            assert_eq!(probe.sample(start + SLOW_REPROBE_INTERVAL / 2), None);
            assert_eq!(probe.host.open_calls, 1, "{cause}");
            assert_eq!(
                celsius(probe.sample(start + SLOW_REPROBE_INTERVAL)),
                Some(50.0),
                "{cause}"
            );
        }
    }

    #[test]
    fn a_stopped_driver_is_re_probed_every_five_seconds() {
        let start = Instant::now();
        let stopped = OpenError::DriverNotRunning {
            exit_code: Some(1077),
        };
        let (fake, _) = host(
            true,
            vec![
                Err(stopped.clone()),
                Err(stopped.clone()),
                Ok(vec![Some(47.0)]),
            ],
        );
        let mut probe = CpuDieTemperature::with_host(fake, start);
        assert_eq!(probe.sample(start + Duration::from_secs(4)), None);
        assert_eq!(probe.host.open_calls, 1);
        assert_eq!(probe.sample(start + MISSING_PROBE_INTERVAL), None);
        assert_eq!(probe.host.open_calls, 2);
        assert_eq!(probe.cause(), Some(&stopped));
        assert_eq!(
            celsius(probe.sample(start + MISSING_PROBE_INTERVAL * 2)),
            Some(47.0)
        );
    }

    #[test]
    fn open_causes_map_to_the_causes_the_app_is_told() {
        let stopped = OpenError::DriverNotRunning {
            exit_code: Some(1077),
        };
        assert_eq!(
            stopped.cause(),
            Some(CpuTempCause::DriverNotRunning {
                exit_code: Some(1077)
            })
        );
        assert_eq!(
            OpenError::device("module load", "x").cause(),
            Some(CpuTempCause::DeviceError {
                step: "module load".into()
            })
        );
        assert_eq!(
            OpenError::NotInstalled.cause(),
            Some(CpuTempCause::PawnioMissing)
        );
        assert_eq!(OpenError::VirtualMachine.cause(), None);
    }

    #[test]
    fn a_missing_device_with_a_stopped_service_means_the_driver_is_not_running() {
        let stopped = Some(DriverService {
            stopped: true,
            exit_code: 1077,
        });
        let running = Some(DriverService {
            stopped: false,
            exit_code: 0,
        });
        assert_eq!(
            open_failure(true, stopped, "not found"),
            OpenError::DriverNotRunning {
                exit_code: Some(1077)
            }
        );
        for (missing, service) in [(true, running), (true, None), (false, stopped)] {
            assert!(matches!(
                open_failure(missing, service, "x"),
                OpenError::Device { step: "open", .. }
            ));
        }
    }

    #[test]
    fn hvci_flags_never_count_against_signing_enforcement() {
        // ENABLED | UMCI_ENABLED (0x4) | HVCI_KMCI_ENABLED (0x400) | HVCI_KMCI_STRICTMODE
        // (0x1000) | HVCI_IUM_ENABLED (0x2000): Memory integrity with Secure Boot on.
        assert!(kernel_signing_enforced(0x1 | 0x4 | 0x400 | 0x1000 | 0x2000));
        // TEST_BUILD (0x20) and FLIGHTING_ENABLED (0x200) alone are not test signing.
        assert!(kernel_signing_enforced(0x1 | 0x20 | 0x200));
    }

    #[test]
    fn a_device_failure_is_retried_on_the_slow_cadence() {
        let start = Instant::now();
        let (fake, _) = host(true, vec![Err(busy()), Ok(vec![Some(55.0)])]);
        let mut probe = CpuDieTemperature::with_host(fake, start);
        assert_eq!(probe.cause(), Some(&busy()));
        assert_eq!(probe.sample(start + Duration::from_secs(1)), None);
        assert_eq!(probe.host.open_calls, 1);
        assert_eq!(celsius(probe.sample(start + RETRY_INTERVAL)), Some(55.0));
    }

    #[test]
    fn failed_reads_repeat_the_last_value_then_reopen() {
        let start = Instant::now();
        let (fake, _) = host(
            true,
            vec![Ok(vec![Some(60.0), None, None, None]), Ok(vec![Some(61.0)])],
        );
        let mut probe = CpuDieTemperature::with_host(fake, start);
        assert_eq!(celsius(probe.sample(start)), Some(60.0));
        assert_eq!(celsius(probe.sample(start)), Some(60.0));
        assert_eq!(celsius(probe.sample(start)), Some(60.0));
        assert_eq!(probe.sample(start), None);
        assert_eq!(probe.sample(start + Duration::from_secs(1)), None);
        assert_eq!(celsius(probe.sample(start + RETRY_INTERVAL)), Some(61.0));
    }
}
