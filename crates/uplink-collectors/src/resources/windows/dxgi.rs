//! DXGI adapter enumeration: the stable identity, display name and dedicated
//! VRAM capacity of every graphics adapter on the machine.
//!
//! PDH names its GPU counter instances by adapter LUID
//! (`luid_0x<high>_0x<low>_phys_<n>`), which is Windows' stable identity for
//! a graphics adapter, but PDH exposes neither a name nor a capacity. DXGI is
//! the API that maps that LUID to both, for every vendor - NVML only ever
//! covers NVIDIA.
//!
//! Deliberately **not** used here: `IDXGIAdapter3::QueryVideoMemoryInfo`.
//! Microsoft documents it as informing "the process of the current budget and
//! process usage", so `CurrentUsage` on `DXGI_MEMORY_SEGMENT_GROUP_LOCAL` is
//! the *calling process's* VRAM, not the adapter's. Called from the agent it
//! would report a few MB of its own allocations. System-wide dedicated usage
//! comes from the adapter-wide `\GPU Adapter Memory(*)\Dedicated Usage` PDH
//! counter instead - see [`super::gpu`].

use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE,
};

use crate::error::SourceError;

/// A Windows adapter LUID - locally unique for as long as the machine is
/// running, and the only identity shared by PDH's counter instance names and
/// DXGI's adapter list. Used as the key that keeps `gpus[i]` meaning the same
/// physical adapter across ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AdapterLuid {
    pub high: i32,
    pub low: u32,
}

impl AdapterLuid {
    pub const fn new(high: i32, low: u32) -> Self {
        Self { high, low }
    }
}

/// One hardware adapter as DXGI sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DxgiAdapter {
    pub luid: AdapterLuid,
    pub name: String,
    /// Dedicated VRAM capacity - the denominator Task Manager's "Dedicated
    /// GPU memory" uses. `None` rather than `Some(0)` when the adapter
    /// reports nothing: unknown is never a value.
    pub dedicated_video_memory_bytes: Option<u64>,
    pub vendor_id: u32,
    pub device_id: u32,
    /// `true` for WARP / Microsoft Basic Render Driver. These show up in both
    /// DXGI and PDH but are not a GPU anyone wants on a gauge, so the adapter
    /// table drops them.
    pub software: bool,
}

impl DxgiAdapter {
    /// Enumerates every adapter in DXGI order (index 0 is the adapter the
    /// desktop is on). COM objects here are windows-rs interface wrappers:
    /// they `AddRef` on construction and `Release` on `Drop`, so there is no
    /// manual release to get wrong, and DXGI factory creation does not
    /// require `CoInitializeEx`.
    pub fn enumerate() -> Result<Vec<Self>, SourceError> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }
            .map_err(|err| SourceError::Unavailable(format!("CreateDXGIFactory1 failed: {err}")))?;
        let mut adapters = Vec::new();
        for index in 0u32.. {
            // The enumeration ends with DXGI_ERROR_NOT_FOUND; any other error
            // is equally a reason to stop walking the list.
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
                break;
            };
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            adapters.push(Self::from_desc(&desc));
        }
        Ok(adapters)
    }

    fn from_desc(desc: &DXGI_ADAPTER_DESC1) -> Self {
        Self {
            luid: AdapterLuid::new(desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart),
            name: decode_description(&desc.Description),
            dedicated_video_memory_bytes: (desc.DedicatedVideoMemory > 0)
                .then_some(desc.DedicatedVideoMemory as u64),
            vendor_id: desc.VendorId,
            device_id: desc.DeviceId,
            software: desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
        }
    }
}

/// `DXGI_ADAPTER_DESC1::Description` is a fixed 128-wchar buffer padded with
/// NULs, not a length-prefixed string.
fn decode_description(raw: &[u16; 128]) -> String {
    let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    String::from_utf16_lossy(&raw[..len])
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::LUID;

    fn desc(dedicated: usize, flags: u32) -> DXGI_ADAPTER_DESC1 {
        let mut description = [0u16; 128];
        for (slot, ch) in description.iter_mut().zip("Test GPU".encode_utf16()) {
            *slot = ch;
        }
        DXGI_ADAPTER_DESC1 {
            Description: description,
            VendorId: 0x10DE,
            DeviceId: 0x2B85,
            SubSysId: 0,
            Revision: 0,
            DedicatedVideoMemory: dedicated,
            DedicatedSystemMemory: 0,
            SharedSystemMemory: 0,
            AdapterLuid: LUID {
                LowPart: 0x0001_0CA6,
                HighPart: 0,
            },
            Flags: flags,
        }
    }

    #[test]
    fn description_stops_at_the_nul_terminator() {
        let adapter = DxgiAdapter::from_desc(&desc(1024, 0));
        assert_eq!(adapter.name, "Test GPU");
    }

    #[test]
    fn zero_dedicated_video_memory_is_unknown_not_zero() {
        assert_eq!(
            DxgiAdapter::from_desc(&desc(0, 0)).dedicated_video_memory_bytes,
            None
        );
        assert_eq!(
            DxgiAdapter::from_desc(&desc(34_359_738_368, 0)).dedicated_video_memory_bytes,
            Some(34_359_738_368)
        );
    }

    #[test]
    fn software_adapters_are_flagged() {
        assert!(!DxgiAdapter::from_desc(&desc(1024, 0)).software);
        assert!(DxgiAdapter::from_desc(&desc(0, DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)).software);
    }

    /// Diagnostic, not an assertion: prints what this machine's DXGI stack
    /// actually reports. Run with
    /// `cargo test -p uplink-collectors --lib dxgi::tests::probe -- --ignored --nocapture`.
    #[test]
    #[ignore = "hardware probe, prints only"]
    fn probe_real_adapters() {
        for adapter in DxgiAdapter::enumerate().expect("enumerate") {
            println!(
                "{:?} vendor=0x{:04X} device=0x{:04X} software={} dedicated={:?} MB name={}",
                adapter.luid,
                adapter.vendor_id,
                adapter.device_id,
                adapter.software,
                adapter
                    .dedicated_video_memory_bytes
                    .map(|b| b / 1024 / 1024),
                adapter.name
            );
        }
    }
}
