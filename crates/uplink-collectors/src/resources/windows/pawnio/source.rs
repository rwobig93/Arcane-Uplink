//! [`PawnIoTemperatureSource`]: probes CPU vendor, PawnIO installation,
//! module presence and device access in that order, and reports the first
//! absence as a [`PawnIoStatus`] instead of failing.

use std::path::PathBuf;

use uplink_proto::resources::TemperatureReading;

use super::affinity::{self, ThreadPinner};
use super::amd::{AmdSmnReader, AMD_FAMILY17_MODULE, SUPPORTED_FAMILIES};
use super::cpu::{CpuIdentity, CpuVendor};
use super::detect::{self, PAWNIO_INSTALLER_URL, PAWNIO_MODULES_URL};
use super::device::PawnIoDevice;
use super::intel::{IntelMsrReader, INTEL_MSR_MODULE};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PawnIoConfig {
    /// Where the user placed upstream module `.bin` files.
    pub modules_dir: PathBuf,
}

impl Default for PawnIoConfig {
    fn default() -> Self {
        Self {
            modules_dir: detect::default_modules_dir(),
        }
    }
}

/// CPU temperature capability state. Only [`PawnIoStatus::Ready`] yields
/// readings; every other variant is a degraded, non-error state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PawnIoStatus {
    /// Neither the Intel DTS nor the AMD Zen SMN path applies.
    UnsupportedCpu(String),
    /// No PawnIO uninstall registry entry.
    NotInstalled,
    /// Installed, but the device could not be opened (driver not running).
    DriverUnavailable(String),
    /// Device exists but this process lacks rights (not elevated).
    AccessDenied(String),
    /// Module `.bin` not present in the configured modules directory.
    ModuleMissing { module: &'static str, path: PathBuf },
    /// Module present but unreadable or rejected by the driver (e.g. bad
    /// signature or incompatible PawnIO version).
    ModuleLoadFailed {
        module: &'static str,
        reason: String,
    },
    /// Processor topology could not be enumerated.
    ProbeFailed(String),
    Ready {
        version: Option<String>,
        module: &'static str,
    },
}

impl PawnIoStatus {
    pub fn temperatures_available(&self) -> bool {
        matches!(self, PawnIoStatus::Ready { .. })
    }

    /// Whether the UI should show the "requires PawnIO" call to action.
    pub fn requires_pawnio_install(&self) -> bool {
        matches!(
            self,
            PawnIoStatus::NotInstalled | PawnIoStatus::DriverUnavailable(_)
        )
    }

    /// Opt-in link for the user to act on, never followed automatically.
    pub fn action_url(&self) -> Option<&'static str> {
        match self {
            PawnIoStatus::NotInstalled | PawnIoStatus::DriverUnavailable(_) => {
                Some(PAWNIO_INSTALLER_URL)
            }
            PawnIoStatus::ModuleMissing { .. } | PawnIoStatus::ModuleLoadFailed { .. } => {
                Some(PAWNIO_MODULES_URL)
            }
            _ => None,
        }
    }

    /// Human-readable reason for health reporting.
    pub fn reason(&self) -> String {
        match self {
            PawnIoStatus::UnsupportedCpu(detail) => {
                format!("CPU temperatures not available: unsupported CPU ({detail})")
            }
            PawnIoStatus::NotInstalled => {
                "CPU temperatures require PawnIO, which is not installed".into()
            }
            PawnIoStatus::DriverUnavailable(err) => {
                format!("PawnIO is installed but its driver is not available: {err}")
            }
            PawnIoStatus::AccessDenied(err) => {
                format!("PawnIO requires the elevated agent: {err}")
            }
            PawnIoStatus::ModuleMissing { module, path } => {
                format!("PawnIO module {module} not found at {}", path.display())
            }
            PawnIoStatus::ModuleLoadFailed { module, reason } => {
                format!("PawnIO module {module} failed to load: {reason}")
            }
            PawnIoStatus::ProbeFailed(err) => format!("CPU temperature probe failed: {err}"),
            PawnIoStatus::Ready { version, module } => format!(
                "PawnIO {} ready with {module}",
                version.as_deref().unwrap_or("(unknown version)")
            ),
        }
    }
}

/// Which upstream module and register path applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModuleChoice {
    IntelMsr { package_thermal: bool },
    AmdFamily17,
}

impl ModuleChoice {
    fn file_name(self) -> &'static str {
        match self {
            ModuleChoice::IntelMsr { .. } => INTEL_MSR_MODULE,
            ModuleChoice::AmdFamily17 => AMD_FAMILY17_MODULE,
        }
    }
}

/// Pure selection: CPU support first (no PawnIO CTA for CPUs we cannot read
/// anyway), then installation.
fn select_module(cpu: Option<&CpuIdentity>, installed: bool) -> Result<ModuleChoice, PawnIoStatus> {
    let Some(cpu) = cpu else {
        return Err(PawnIoStatus::UnsupportedCpu(
            "CPUID unavailable on this architecture".into(),
        ));
    };
    let choice = match &cpu.vendor {
        CpuVendor::Intel if cpu.digital_thermal_sensor => ModuleChoice::IntelMsr {
            package_thermal: cpu.package_thermal,
        },
        CpuVendor::Intel => {
            return Err(PawnIoStatus::UnsupportedCpu(format!(
                "Intel family {:#x} model {:#x} has no digital thermal sensor",
                cpu.family, cpu.model
            )))
        }
        CpuVendor::Amd if SUPPORTED_FAMILIES.contains(&cpu.family) => ModuleChoice::AmdFamily17,
        CpuVendor::Amd => {
            return Err(PawnIoStatus::UnsupportedCpu(format!(
                "AMD family {:#x} model {:#x}",
                cpu.family, cpu.model
            )))
        }
        CpuVendor::Other(vendor) => return Err(PawnIoStatus::UnsupportedCpu(vendor.clone())),
    };
    if !installed {
        return Err(PawnIoStatus::NotInstalled);
    }
    Ok(choice)
}

enum Backend {
    Intel(IntelMsrReader<PawnIoDevice, ThreadPinner>),
    Amd(AmdSmnReader<PawnIoDevice>),
}

pub struct PawnIoTemperatureSource {
    backend: Option<Backend>,
    status: PawnIoStatus,
}

impl PawnIoTemperatureSource {
    /// Detects and, when everything is present, opens the device and loads
    /// the matching upstream module. Never installs or downloads anything.
    pub fn probe(config: &PawnIoConfig) -> Self {
        let cpu = CpuIdentity::detect();
        let version = detect::installed_version();
        let result = select_module(cpu.as_ref(), version.is_some())
            .and_then(|choice| open_backend(choice, cpu.as_ref(), config))
            .map(|(backend, module)| {
                (
                    backend,
                    PawnIoStatus::Ready {
                        version: version.clone(),
                        module,
                    },
                )
            });
        match result {
            Ok((backend, status)) => Self {
                backend: Some(backend),
                status,
            },
            Err(status) => {
                tracing::info!(reason = %status.reason(), "PawnIO CPU temperatures unavailable");
                Self {
                    backend: None,
                    status,
                }
            }
        }
    }

    pub fn status(&self) -> &PawnIoStatus {
        &self.status
    }

    pub fn temperatures_available(&self) -> bool {
        self.backend.is_some()
    }

    /// Test-only seam: a source fixed to `status` with no backend, so
    /// callers can exercise capability-mapping logic without a real PawnIO
    /// device or CPU-specific behaviour.
    #[cfg(test)]
    pub(crate) fn from_status(status: PawnIoStatus) -> Self {
        Self {
            backend: None,
            status,
        }
    }

    /// Current CPU temperatures; empty when unavailable.
    pub fn sample(&mut self) -> Vec<TemperatureReading> {
        match &mut self.backend {
            Some(Backend::Intel(reader)) => reader.sample(),
            Some(Backend::Amd(reader)) => reader.sample(),
            None => Vec::new(),
        }
    }
}

fn open_backend(
    choice: ModuleChoice,
    cpu: Option<&CpuIdentity>,
    config: &PawnIoConfig,
) -> Result<(Backend, &'static str), PawnIoStatus> {
    let module = choice.file_name();
    let path = config.modules_dir.join(module);
    if !path.is_file() {
        return Err(PawnIoStatus::ModuleMissing { module, path });
    }
    let blob = std::fs::read(&path).map_err(|err| PawnIoStatus::ModuleLoadFailed {
        module,
        reason: err.to_string(),
    })?;
    let mut device = PawnIoDevice::open().map_err(|err| match err.kind() {
        std::io::ErrorKind::PermissionDenied => PawnIoStatus::AccessDenied(err.to_string()),
        _ => PawnIoStatus::DriverUnavailable(err.to_string()),
    })?;
    device
        .load_module(&blob)
        .map_err(|err| PawnIoStatus::ModuleLoadFailed {
            module,
            reason: err.to_string(),
        })?;
    let backend = match choice {
        ModuleChoice::IntelMsr { package_thermal } => {
            let cores = affinity::physical_cores()
                .map_err(|err| PawnIoStatus::ProbeFailed(err.to_string()))?;
            let packages = if package_thermal {
                affinity::packages().map_err(|err| PawnIoStatus::ProbeFailed(err.to_string()))?
            } else {
                Vec::new()
            };
            Backend::Intel(IntelMsrReader::new(device, ThreadPinner, cores, packages))
        }
        ModuleChoice::AmdFamily17 => {
            let (family, brand) = cpu.map(|c| (c.family, c.brand.as_str())).unwrap_or((0, ""));
            Backend::Amd(AmdSmnReader::new(device, family, brand))
        }
    };
    Ok((backend, module))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu(vendor: CpuVendor, family: u32, dts: bool) -> CpuIdentity {
        CpuIdentity {
            vendor,
            family,
            model: 0x21,
            brand: String::new(),
            digital_thermal_sensor: dts,
            package_thermal: dts,
        }
    }

    #[test]
    fn selects_module_per_vendor_when_installed() {
        assert_eq!(
            select_module(Some(&cpu(CpuVendor::Intel, 6, true)), true),
            Ok(ModuleChoice::IntelMsr {
                package_thermal: true
            })
        );
        assert_eq!(
            select_module(Some(&cpu(CpuVendor::Amd, 0x19, false)), true),
            Ok(ModuleChoice::AmdFamily17)
        );
    }

    #[test]
    fn unsupported_cpu_wins_over_missing_pawnio() {
        for identity in [
            cpu(CpuVendor::Amd, 0x15, false),
            cpu(CpuVendor::Intel, 6, false),
            cpu(CpuVendor::Other("HygonGenuine".into()), 0x18, false),
        ] {
            let status = select_module(Some(&identity), false).unwrap_err();
            assert!(matches!(status, PawnIoStatus::UnsupportedCpu(_)));
            assert!(!status.requires_pawnio_install());
            assert_eq!(status.action_url(), None);
        }
        assert!(matches!(
            select_module(None, true),
            Err(PawnIoStatus::UnsupportedCpu(_))
        ));
    }

    #[test]
    fn supported_cpu_without_pawnio_surfaces_install_cta() {
        let status = select_module(Some(&cpu(CpuVendor::Amd, 0x1A, false)), false).unwrap_err();
        assert_eq!(status, PawnIoStatus::NotInstalled);
        assert!(status.requires_pawnio_install());
        assert!(!status.temperatures_available());
        assert_eq!(status.action_url(), Some(PAWNIO_INSTALLER_URL));
    }

    #[test]
    fn missing_module_is_reported_with_path_and_modules_link() {
        let dir = std::env::temp_dir().join("uplink-pawnio-test-no-such-dir");
        let config = PawnIoConfig {
            modules_dir: dir.clone(),
        };
        let identity = cpu(CpuVendor::Intel, 6, true);
        let Err(status) = open_backend(
            ModuleChoice::IntelMsr {
                package_thermal: true,
            },
            Some(&identity),
            &config,
        ) else {
            panic!("expected missing module");
        };
        assert_eq!(
            status,
            PawnIoStatus::ModuleMissing {
                module: INTEL_MSR_MODULE,
                path: dir.join(INTEL_MSR_MODULE),
            }
        );
        assert_eq!(status.action_url(), Some(PAWNIO_MODULES_URL));
        assert!(status.reason().contains("IntelMSR.bin"));
    }
}
