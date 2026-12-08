//! Vendor-neutral GPU temperature from the WDDM kernel adapter performance
//! data - the source Task Manager's GPU temperature reads.
//!
//! `D3DKMTQueryAdapterInfo(KMTQAITYPE_ADAPTERPERFDATA)` fills
//! `D3DKMT_ADAPTER_PERFDATA`, whose `Temperature` is in deci-Celsius. A driver
//! that does not report it leaves the field 0, which is unknown, never 0 C.
//! Adapters are addressed by LUID, the same key PDH and DXGI use.

use std::collections::{HashMap, HashSet};
use std::mem::size_of;

use windows::Wdk::Graphics::Direct3D::{
    D3DKMTCloseAdapter, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo, D3DKMT_ADAPTER_PERFDATA,
    D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERYADAPTERINFO,
    KMTQAITYPE_ADAPTERPERFDATA,
};
use windows::Win32::Foundation::LUID;

use super::dxgi::AdapterLuid;

/// Highest plausible GPU die temperature; anything above is a driver glitch.
const MAX_PLAUSIBLE_C: f64 = 150.0;

/// Consecutive failed queries after which the handle is closed and reopened,
/// so a handle invalidated by a driver reset does not fail forever.
const REOPEN_AFTER_FAILURES: u32 = 5;

/// Converts `D3DKMT_ADAPTER_PERFDATA::Temperature` (0.1 C units) to Celsius.
/// 0 means the driver reports no temperature.
pub fn deci_celsius(raw: u32) -> Option<f64> {
    if raw == 0 {
        return None;
    }
    let celsius = f64::from(raw) / 10.0;
    (celsius <= MAX_PLAUSIBLE_C).then_some(celsius)
}

struct OpenAdapter {
    handle: u32,
    failures: u32,
}

impl Drop for OpenAdapter {
    fn drop(&mut self) {
        let close = D3DKMT_CLOSEADAPTER {
            hAdapter: self.handle,
        };
        // SAFETY: `close` is a valid, initialised struct for the duration of
        // the call and `handle` came from a successful open that has not been
        // closed yet.
        let _ = unsafe { D3DKMTCloseAdapter(&close) };
    }
}

/// Opened kernel adapter handles, one per LUID, opened on first use.
#[derive(Default)]
pub struct AdapterPerf {
    open: HashMap<AdapterLuid, OpenAdapter>,
    /// Adapters whose open failed; never retried (no per-tick syscalls for an
    /// adapter the kernel refused).
    refused: HashSet<AdapterLuid>,
    ever_opened: bool,
    disabled: bool,
}

impl AdapterPerf {
    pub fn new() -> Self {
        Self::default()
    }

    /// Temperature in Celsius for every adapter in `luids` that reports one.
    pub fn temperatures(&mut self, luids: &[AdapterLuid]) -> HashMap<AdapterLuid, f64> {
        if self.disabled {
            return HashMap::new();
        }
        let readings = luids
            .iter()
            .filter_map(|&luid| self.temperature_c(luid).map(|c| (luid, c)))
            .collect();
        // Nothing opened and everything refused: the kernel will not talk to
        // this process (for example from the service session), so stop trying.
        if !self.ever_opened
            && !luids.is_empty()
            && luids.iter().all(|luid| self.refused.contains(luid))
        {
            self.disabled = true;
            tracing::debug!("D3DKMT adapter access refused; GPU temperature source disabled");
        }
        readings
    }

    fn temperature_c(&mut self, luid: AdapterLuid) -> Option<f64> {
        if self.refused.contains(&luid) {
            return None;
        }
        if !self.open.contains_key(&luid) {
            match open_adapter(luid) {
                Some(handle) => {
                    self.ever_opened = true;
                    self.open.insert(
                        luid,
                        OpenAdapter {
                            handle,
                            failures: 0,
                        },
                    );
                }
                None => {
                    self.refused.insert(luid);
                    return None;
                }
            }
        }
        let entry = self.open.get_mut(&luid)?;
        match query_temperature(entry.handle) {
            Some(raw) => {
                entry.failures = 0;
                deci_celsius(raw)
            }
            None => {
                entry.failures += 1;
                if entry.failures >= REOPEN_AFTER_FAILURES {
                    self.open.remove(&luid);
                }
                None
            }
        }
    }
}

fn open_adapter(luid: AdapterLuid) -> Option<u32> {
    let mut request = D3DKMT_OPENADAPTERFROMLUID {
        AdapterLuid: LUID {
            LowPart: luid.low,
            HighPart: luid.high,
        },
        hAdapter: 0,
    };
    // SAFETY: `request` is a valid struct that lives across the call; the
    // kernel writes only `hAdapter`.
    let status = unsafe { D3DKMTOpenAdapterFromLuid(&mut request) };
    (status.is_ok() && request.hAdapter != 0).then_some(request.hAdapter)
}

/// Raw `Temperature` from the adapter perf data, or `None` when the query
/// itself failed (unsupported adapter or driver).
fn query_temperature(handle: u32) -> Option<u32> {
    let mut perf = D3DKMT_ADAPTER_PERFDATA {
        PhysicalAdapterIndex: 0,
        ..Default::default()
    };
    let mut query = D3DKMT_QUERYADAPTERINFO {
        hAdapter: handle,
        Type: KMTQAITYPE_ADAPTERPERFDATA,
        pPrivateDriverData: (&mut perf as *mut D3DKMT_ADAPTER_PERFDATA).cast(),
        PrivateDriverDataSize: size_of::<D3DKMT_ADAPTER_PERFDATA>() as u32,
    };
    // SAFETY: `pPrivateDriverData` points at `perf`, which outlives the call,
    // and `PrivateDriverDataSize` is exactly its size, so the kernel cannot
    // write past it. `handle` is an open adapter handle owned by the caller.
    let status = unsafe { D3DKMTQueryAdapterInfo(&mut query) };
    status.is_ok().then_some(perf.Temperature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_is_unknown_not_zero_celsius() {
        assert_eq!(deci_celsius(0), None);
    }

    #[test]
    fn raw_value_is_tenths_of_a_degree() {
        assert_eq!(deci_celsius(452), Some(45.2));
        assert_eq!(deci_celsius(1), Some(0.1));
    }

    #[test]
    fn out_of_range_is_rejected() {
        assert_eq!(deci_celsius(1500), Some(150.0));
        assert_eq!(deci_celsius(1501), None);
        assert_eq!(deci_celsius(u32::MAX), None);
    }

    #[test]
    fn perfdata_layout_matches_the_documented_struct() {
        // u32 + pad, five u64, three u32, u8, padded to 8-byte alignment.
        assert_eq!(size_of::<D3DKMT_ADAPTER_PERFDATA>(), 64);
    }

    /// Prints what this machine's adapters report. Run with
    /// `cargo test -p uplink-collectors --lib d3dkmt::tests::probe -- --ignored --nocapture`.
    #[test]
    #[ignore = "hardware probe, prints only"]
    fn probe_real_adapters() {
        let adapters = super::super::dxgi::DxgiAdapter::enumerate().expect("enumerate");
        let luids: Vec<_> = adapters
            .iter()
            .filter(|a| !a.software)
            .map(|a| a.luid)
            .collect();
        let mut perf = AdapterPerf::new();
        for (luid, c) in perf.temperatures(&luids) {
            println!("{luid:?} {c} C");
        }
    }
}
