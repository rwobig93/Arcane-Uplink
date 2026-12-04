//! Platform integration: renderer backend selection.
//!
//! iced picks wgpu first and falls back to tiny-skia. On a machine whose only
//! adapter is a software rasteriser (WARP, llvmpipe) wgpu burns CPU, so the
//! backend is chosen before iced starts and handed over through the
//! environment variables iced and wgpu read (`ICED_BACKEND`,
//! `WGPU_POWER_PREF`). Variables the user already set are never overwritten.

use std::collections::HashMap;
use std::sync::OnceLock;

use uplink_host::hostlog::HostLog;

use crate::config::{Renderer, UiConfig};

const ICED_BACKEND: &str = "ICED_BACKEND";
const WGPU_POWER_PREF: &str = "WGPU_POWER_PREF";
const ICED_PRESENT_MODE: &str = "ICED_PRESENT_MODE";
const UPLINK_PRESENT_MODE: &str = "UPLINK_PRESENT_MODE";

/// One graphics adapter as the platform probe sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterProbe {
    pub name: String,
    pub software: bool,
}

const MICROSOFT_VENDOR_ID: u32 = 0x1414;
const BASIC_RENDER_DRIVER_DEVICE_ID: u32 = 0x8c;

/// Classifies an adapter as a CPU rasteriser. The DXGI software flag is not always set for
/// WARP, so the Microsoft Basic Render Driver ids and well-known names are matched too.
pub fn is_software_adapter(name: &str, vendor_id: u32, device_id: u32, flagged: bool) -> bool {
    if flagged || (vendor_id == MICROSOFT_VENDOR_ID && device_id == BASIC_RENDER_DRIVER_DEVICE_ID) {
        return true;
    }
    let name = name.to_ascii_lowercase();
    [
        "basic render",
        "basic display",
        "warp",
        "llvmpipe",
        "swiftshader",
        "software",
    ]
    .iter()
    .any(|needle| name.contains(needle))
}

/// What the machine offers, gathered before iced starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Probe {
    pub adapters: Vec<AdapterProbe>,
}

impl Probe {
    /// Enumerates the machine's adapters. An empty list means the platform
    /// could not tell, which is treated as "assume a real GPU".
    pub fn detect() -> Self {
        Self {
            adapters: detect_adapters(),
        }
    }

    /// True only when adapters were found and every one is software.
    pub fn software_only(&self) -> bool {
        !self.adapters.is_empty() && self.adapters.iter().all(|a| a.software)
    }

    /// The adapter wgpu is most likely to use: the first hardware adapter,
    /// else the first adapter.
    pub fn primary(&self) -> Option<&AdapterProbe> {
        self.adapters
            .iter()
            .find(|a| !a.software)
            .or_else(|| self.adapters.first())
    }
}

/// The renderer the shell starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Wgpu { low_power: bool },
    TinySkia,
}

/// Maps the user setting and the probe to a backend.
pub fn decide(setting: Renderer, probe: &Probe) -> Backend {
    match setting {
        Renderer::Software => Backend::TinySkia,
        Renderer::Gpu => Backend::Wgpu { low_power: true },
        Renderer::Auto if probe.software_only() => Backend::TinySkia,
        Renderer::Auto => Backend::Wgpu { low_power: true },
    }
}

/// Read and write access to process environment variables.
pub trait EnvVars {
    fn is_set(&self, key: &str) -> bool;
    fn get(&self, key: &str) -> Option<String>;
    fn set(&mut self, key: &str, value: &str);
}

/// The real process environment.
pub struct ProcessEnv;

impl EnvVars for ProcessEnv {
    fn is_set(&self, key: &str) -> bool {
        std::env::var_os(key).is_some()
    }

    fn get(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }

    fn set(&mut self, key: &str, value: &str) {
        std::env::set_var(key, value);
    }
}

/// In-memory environment for tests.
impl EnvVars for HashMap<String, String> {
    fn is_set(&self, key: &str) -> bool {
        self.contains_key(key)
    }

    fn get(&self, key: &str) -> Option<String> {
        HashMap::get(self, key).cloned()
    }

    fn set(&mut self, key: &str, value: &str) {
        self.insert(key.to_owned(), value.to_owned());
    }
}

/// The renderer in effect, for About and the glass fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererInfo {
    pub backend: Backend,
    pub adapter_name: Option<String>,
    /// Necessary but not sufficient for real glass: wgpu on a hardware
    /// adapter. The surface alpha mode and the window material call still
    /// have to succeed.
    pub glass_capable: bool,
}

impl RendererInfo {
    /// The info recorded by [`apply_before_boot`]; opaque tiny-skia defaults
    /// before it ran.
    pub fn current() -> &'static RendererInfo {
        INFO.get_or_init(|| RendererInfo {
            backend: Backend::TinySkia,
            adapter_name: None,
            glass_capable: false,
        })
    }

    fn describe(backend: Backend, probe: &Probe) -> Self {
        let primary = probe.primary();
        Self {
            backend,
            adapter_name: primary.map(|a| a.name.clone()),
            glass_capable: matches!(backend, Backend::Wgpu { .. })
                && !primary.is_some_and(|a| a.software),
        }
    }

    /// Short label for the About page.
    pub fn backend_label(&self) -> &'static str {
        match self.backend {
            Backend::Wgpu { .. } => "wgpu",
            Backend::TinySkia => "tiny-skia",
        }
    }
}

static INFO: OnceLock<RendererInfo> = OnceLock::new();

/// Decides the backend, exports the environment for it and returns the
/// effective renderer. Variables already present in `env` win.
pub fn apply(setting: Renderer, probe: &Probe, env: &mut dyn EnvVars) -> RendererInfo {
    let decided = decide(setting, probe);

    match decided {
        Backend::TinySkia => {
            if !env.is_set(ICED_BACKEND) {
                env.set(ICED_BACKEND, "tiny-skia");
            }
        }
        Backend::Wgpu { low_power } => {
            if low_power && !env.is_set(WGPU_POWER_PREF) {
                env.set(WGPU_POWER_PREF, "low");
            }
        }
    }

    apply_present_mode_override(env);

    let effective = match env.get(ICED_BACKEND) {
        Some(list) => backend_from_list(&list, decided),
        None => decided,
    };
    RendererInfo::describe(effective, probe)
}

/// Maps `UPLINK_PRESENT_MODE` (`mailbox`, `fifo_relaxed`, `auto`) to the value iced_wgpu reads
/// from `ICED_PRESENT_MODE`. Unset or unknown values change nothing, and an `ICED_PRESENT_MODE`
/// already present is never overwritten.
fn apply_present_mode_override(env: &mut dyn EnvVars) {
    if env.is_set(ICED_PRESENT_MODE) {
        return;
    }
    let Some(requested) = env.get(UPLINK_PRESENT_MODE) else {
        return;
    };
    let mapped = match requested.trim().to_ascii_lowercase().as_str() {
        "mailbox" => "mailbox",
        "fifo_relaxed" => "fifo_relaxed",
        "auto" => "vsync",
        _ => return,
    };
    env.set(ICED_PRESENT_MODE, mapped);
}

/// iced tries the comma-separated candidates in order, so the first one
/// that is a known name is the one in effect.
fn backend_from_list(list: &str, fallback: Backend) -> Backend {
    for candidate in list.split(',').map(str::trim) {
        match candidate {
            "tiny-skia" | "tiny_skia" => return Backend::TinySkia,
            "wgpu" => {
                return match fallback {
                    Backend::Wgpu { .. } => fallback,
                    Backend::TinySkia => Backend::Wgpu { low_power: false },
                }
            }
            _ => {}
        }
    }
    fallback
}

/// Runs before iced starts, so it can set the environment the graphics backend reads.
/// Call it before any other thread reads the environment.
pub fn apply_before_boot(config: &UiConfig) {
    let probe = Probe::detect();
    let info = apply(config.renderer, &probe, &mut ProcessEnv);
    HostLog::record(format_args!(
        "renderer: setting={:?} backend={} adapter={} glass_capable={}",
        config.renderer,
        info.backend_label(),
        info.adapter_name.as_deref().unwrap_or("unknown"),
        info.glass_capable
    ));
    // First call wins; a repeated boot keeps the original decision.
    let _ = INFO.set(info);
}

#[cfg(windows)]
fn detect_adapters() -> Vec<AdapterProbe> {
    dxgi::enumerate()
}

#[cfg(target_os = "linux")]
fn detect_adapters() -> Vec<AdapterProbe> {
    // No GPU device node means the only Vulkan/GL driver is a CPU rasteriser
    // such as llvmpipe.
    let has_gpu_node = std::fs::read_dir("/dev/dri")
        .map(|dir| {
            dir.flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        })
        .unwrap_or(false);
    if has_gpu_node {
        vec![AdapterProbe {
            name: "DRM render node".to_owned(),
            software: false,
        }]
    } else {
        vec![AdapterProbe {
            name: "llvmpipe (software)".to_owned(),
            software: true,
        }]
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn detect_adapters() -> Vec<AdapterProbe> {
    Vec::new()
}

/// DXGI adapter enumeration. Software adapters carry `DXGI_ADAPTER_FLAG_SOFTWARE`, the same
/// check the resource collector uses.
#[cfg(windows)]
mod dxgi {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };

    use super::AdapterProbe;

    pub fn enumerate() -> Vec<AdapterProbe> {
        // SAFETY: plain COM factory creation; the wrapper releases it on drop.
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return Vec::new();
        };
        let mut adapters = Vec::new();
        for index in 0u32.. {
            // SAFETY: `factory` is a live IDXGIFactory1.
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
                break;
            };
            // SAFETY: `adapter` is a live IDXGIAdapter1.
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            let name = decode(&desc.Description);
            let flagged = desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
            adapters.push(AdapterProbe {
                software: super::is_software_adapter(&name, desc.VendorId, desc.DeviceId, flagged),
                name,
            });
        }
        adapters
    }

    fn decode(raw: &[u16; 128]) -> String {
        let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        String::from_utf16_lossy(&raw[..len])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(name: &str, software: bool) -> AdapterProbe {
        AdapterProbe {
            name: name.to_owned(),
            software,
        }
    }

    fn probe(adapters: Vec<AdapterProbe>) -> Probe {
        Probe { adapters }
    }

    fn software() -> Probe {
        probe(vec![adapter("Microsoft Basic Render Driver", true)])
    }

    fn hardware() -> Probe {
        probe(vec![
            adapter("Microsoft Basic Render Driver", true),
            adapter("GPU", false),
        ])
    }

    const WGPU: Backend = Backend::Wgpu { low_power: true };

    #[test]
    fn classifies_software_adapters() {
        assert!(is_software_adapter("anything", 0, 0, true));
        assert!(is_software_adapter(
            "Microsoft Basic Render Driver",
            0x1414,
            0x8c,
            false
        ));
        assert!(is_software_adapter("Renamed", 0x1414, 0x8c, false));
        assert!(is_software_adapter(
            "Microsoft Basic Render Driver",
            0,
            0,
            false
        ));
        assert!(is_software_adapter(
            "Microsoft Basic Display Adapter",
            0x1414,
            0x8d,
            false
        ));
        assert!(is_software_adapter("llvmpipe (LLVM 15)", 0, 0, false));
    }

    #[test]
    fn keeps_hardware_adapters() {
        assert!(!is_software_adapter(
            "NVIDIA GeForce RTX 4070",
            0x10de,
            0x2786,
            false
        ));
        assert!(!is_software_adapter(
            "AMD Radeon(TM) Graphics",
            0x1002,
            0x164e,
            false
        ));
        assert!(!is_software_adapter(
            "Intel(R) UHD Graphics",
            0x8086,
            0x9a49,
            false
        ));
        assert!(!is_software_adapter(
            "Microsoft Hyper-V Video",
            0x1414,
            0x5353,
            false
        ));
    }

    #[test]
    fn auto_picks_tiny_skia_for_software_only() {
        assert_eq!(decide(Renderer::Auto, &software()), Backend::TinySkia);
    }

    #[test]
    fn auto_picks_wgpu_with_hardware_or_unknown() {
        assert_eq!(decide(Renderer::Auto, &hardware()), WGPU);
        assert_eq!(decide(Renderer::Auto, &Probe::default()), WGPU);
    }

    #[test]
    fn gpu_forces_wgpu_everywhere() {
        for p in [software(), hardware(), Probe::default()] {
            assert_eq!(decide(Renderer::Gpu, &p), WGPU);
        }
    }

    #[test]
    fn software_forces_tiny_skia_everywhere() {
        for p in [software(), hardware(), Probe::default()] {
            assert_eq!(decide(Renderer::Software, &p), Backend::TinySkia);
        }
    }

    #[test]
    fn apply_exports_variables_when_unset() {
        let mut env = HashMap::new();
        let info = apply(Renderer::Auto, &software(), &mut env);
        assert_eq!(env.get(ICED_BACKEND).map(String::as_str), Some("tiny-skia"));
        assert_eq!(info.backend, Backend::TinySkia);
        assert!(!info.glass_capable);

        let mut env = HashMap::new();
        let info = apply(Renderer::Auto, &hardware(), &mut env);
        assert_eq!(env.get(WGPU_POWER_PREF).map(String::as_str), Some("low"));
        assert!(!env.contains_key(ICED_BACKEND));
        assert_eq!(info.adapter_name.as_deref(), Some("GPU"));
        assert!(info.glass_capable);
    }

    #[test]
    fn preset_variables_are_respected() {
        let mut env = HashMap::from([
            (ICED_BACKEND.to_owned(), "wgpu".to_owned()),
            (WGPU_POWER_PREF.to_owned(), "high".to_owned()),
        ]);
        let info = apply(Renderer::Software, &software(), &mut env);
        assert_eq!(env.get(ICED_BACKEND).map(String::as_str), Some("wgpu"));
        assert_eq!(env.get(WGPU_POWER_PREF).map(String::as_str), Some("high"));
        assert!(matches!(info.backend, Backend::Wgpu { .. }));
    }

    #[test]
    fn preset_tiny_skia_reflected_in_info() {
        let mut env = HashMap::from([(ICED_BACKEND.to_owned(), "tiny-skia".to_owned())]);
        let info = apply(Renderer::Gpu, &hardware(), &mut env);
        assert_eq!(info.backend, Backend::TinySkia);
        assert!(!info.glass_capable);
    }

    #[test]
    fn gpu_on_software_adapter_is_not_glass_capable() {
        let mut env = HashMap::new();
        let info = apply(Renderer::Gpu, &software(), &mut env);
        assert_eq!(info.backend, WGPU);
        assert!(!info.glass_capable);
    }

    #[test]
    fn present_mode_untouched_without_override() {
        let mut env = HashMap::new();
        apply(Renderer::Auto, &hardware(), &mut env);
        assert!(!env.contains_key(ICED_PRESENT_MODE));
    }

    #[test]
    fn present_mode_override_is_mapped() {
        for (requested, expected) in [
            ("mailbox", "mailbox"),
            ("FIFO_RELAXED", "fifo_relaxed"),
            ("auto", "vsync"),
        ] {
            let mut env = HashMap::from([(UPLINK_PRESENT_MODE.to_owned(), requested.to_owned())]);
            apply(Renderer::Auto, &hardware(), &mut env);
            assert_eq!(
                env.get(ICED_PRESENT_MODE).map(String::as_str),
                Some(expected)
            );
        }
    }

    #[test]
    fn unknown_present_mode_override_is_ignored() {
        let mut env = HashMap::from([(UPLINK_PRESENT_MODE.to_owned(), "bogus".to_owned())]);
        apply(Renderer::Auto, &hardware(), &mut env);
        assert!(!env.contains_key(ICED_PRESENT_MODE));
    }

    #[test]
    fn existing_iced_present_mode_is_never_overwritten() {
        let mut env = HashMap::from([
            (ICED_PRESENT_MODE.to_owned(), "fifo".to_owned()),
            (UPLINK_PRESENT_MODE.to_owned(), "mailbox".to_owned()),
        ]);
        apply(Renderer::Auto, &hardware(), &mut env);
        assert_eq!(env.get(ICED_PRESENT_MODE).map(String::as_str), Some("fifo"));
    }

    #[cfg(windows)]
    #[test]
    fn dxgi_enumeration_does_not_crash() {
        let adapters = dxgi::enumerate();
        assert!(adapters.iter().all(|a| !a.name.is_empty()));
    }
}
