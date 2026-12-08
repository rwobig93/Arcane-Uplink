//! Battery pack temperature from the battery class driver
//! (`IOCTL_BATTERY_QUERY_INFORMATION` with `BatteryTemperature`): no driver
//! and no elevation beyond what the service already has.
//!
//! Many battery miniports do not implement the temperature level. A battery
//! that rejects it once is never asked again for the life of the process, so
//! desktops and VMs pay one enumeration at start-up and nothing per tick.

use std::mem::size_of;
use std::time::{Duration, Instant};

use uplink_proto::resources::{TemperatureKind, TemperatureReading};
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Power::{
    BatteryTemperature, BATTERY_QUERY_INFORMATION, GUID_DEVICE_BATTERY,
    IOCTL_BATTERY_QUERY_INFORMATION, IOCTL_BATTERY_QUERY_TAG,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::error::SourceError;

/// A battery's temperature is queried at most this often; the last value is
/// repeated in between.
const QUERY_INTERVAL: Duration = Duration::from_secs(30);

const MIN_PLAUSIBLE_C: f64 = -20.0;
const MAX_PLAUSIBLE_C: f64 = 90.0;

/// Converts the tenths-of-Kelvin value the battery driver reports. `None` for
/// 0 (not provided) and for values outside a plausible pack temperature.
pub fn deci_kelvin_to_celsius(raw: u32) -> Option<f64> {
    if raw == 0 {
        return None;
    }
    let celsius = f64::from(raw) / 10.0 - 273.15;
    (MIN_PLAUSIBLE_C..=MAX_PLAUSIBLE_C)
        .contains(&celsius)
        .then_some(celsius)
}

/// Outcome of one temperature query against a battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemperatureQuery {
    Value(u32),
    /// The cached battery tag is no longer valid (`ERROR_FILE_NOT_FOUND`).
    StaleTag,
    /// The miniport rejects the temperature level.
    Unsupported,
}

/// Per-battery tag, cadence and support bookkeeping, independent of the OS
/// query.
#[derive(Debug)]
struct BatteryState {
    label: String,
    tag: Option<u32>,
    unsupported: bool,
    last_celsius: Option<f64>,
    last_query: Option<Instant>,
}

impl BatteryState {
    fn new(label: String) -> Self {
        Self {
            label,
            tag: None,
            unsupported: false,
            last_celsius: None,
            last_query: None,
        }
    }

    /// Runs the queries when the interval has elapsed and otherwise repeats
    /// the cached value. A stale tag is refreshed and the query retried once.
    fn sample(
        &mut self,
        now: Instant,
        mut query_tag: impl FnMut() -> Option<u32>,
        mut query_temperature: impl FnMut(u32) -> TemperatureQuery,
    ) -> Option<f64> {
        if self.unsupported {
            return None;
        }
        let due = self
            .last_query
            .is_none_or(|at| now.saturating_duration_since(at) >= QUERY_INTERVAL);
        if !due {
            return self.last_celsius;
        }
        self.last_query = Some(now);
        self.last_celsius = None;

        for attempt in 0..2 {
            if self.tag.is_none() {
                self.tag = query_tag();
            }
            let tag = self.tag?;
            match query_temperature(tag) {
                TemperatureQuery::Value(raw) => {
                    self.last_celsius = deci_kelvin_to_celsius(raw);
                    return self.last_celsius;
                }
                TemperatureQuery::StaleTag if attempt == 0 => self.tag = None,
                TemperatureQuery::StaleTag => return None,
                TemperatureQuery::Unsupported => {
                    self.unsupported = true;
                    return None;
                }
            }
        }
        None
    }
}

/// Owns a battery device handle.
struct BatteryHandle(HANDLE);

// The handle is only used from the sampler that owns it.
unsafe impl Send for BatteryHandle {}

impl Drop for BatteryHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl BatteryHandle {
    fn open(path: &[u16]) -> Option<Self> {
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .ok()?;
        Some(Self(handle))
    }

    /// Current battery tag; `None` when no battery is present (tag 0).
    fn tag(&self) -> Option<u32> {
        let wait: u32 = 0;
        let mut tag: u32 = 0;
        let mut returned = 0u32;
        unsafe {
            DeviceIoControl(
                self.0,
                IOCTL_BATTERY_QUERY_TAG,
                Some((&wait as *const u32).cast()),
                size_of::<u32>() as u32,
                Some((&mut tag as *mut u32).cast()),
                size_of::<u32>() as u32,
                Some(&mut returned),
                None,
            )
        }
        .ok()?;
        (tag != 0).then_some(tag)
    }

    fn temperature(&self, tag: u32) -> TemperatureQuery {
        let query = BATTERY_QUERY_INFORMATION {
            BatteryTag: tag,
            InformationLevel: BatteryTemperature,
            AtRate: 0,
        };
        let mut raw: u32 = 0;
        let mut returned = 0u32;
        let result = unsafe {
            DeviceIoControl(
                self.0,
                IOCTL_BATTERY_QUERY_INFORMATION,
                Some((&query as *const BATTERY_QUERY_INFORMATION).cast()),
                size_of::<BATTERY_QUERY_INFORMATION>() as u32,
                Some((&mut raw as *mut u32).cast()),
                size_of::<u32>() as u32,
                Some(&mut returned),
                None,
            )
        };
        match result {
            Ok(()) if returned as usize >= size_of::<u32>() => TemperatureQuery::Value(raw),
            Ok(()) => TemperatureQuery::Unsupported,
            Err(err) if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {
                TemperatureQuery::StaleTag
            }
            Err(_) => TemperatureQuery::Unsupported,
        }
    }
}

struct Battery {
    handle: BatteryHandle,
    state: BatteryState,
}

/// Pack temperature for every battery whose driver reports one.
pub struct BatteryTemperatureSource {
    batteries: Vec<Battery>,
}

impl BatteryTemperatureSource {
    /// Enumerates the battery devices once.
    pub fn open() -> Result<Self, SourceError> {
        let handles: Vec<BatteryHandle> = battery_interface_paths()?
            .iter()
            .filter_map(|path| BatteryHandle::open(path))
            .collect();
        let several = handles.len() > 1;
        let batteries = handles
            .into_iter()
            .enumerate()
            .map(|(index, handle)| {
                let label = if several {
                    format!("Battery {}", index + 1)
                } else {
                    "Battery".to_string()
                };
                Battery {
                    handle,
                    state: BatteryState::new(label),
                }
            })
            .collect();
        Ok(Self { batteries })
    }

    /// Never fails: a battery without a temperature contributes nothing.
    pub fn sample(&mut self) -> Vec<TemperatureReading> {
        let now = Instant::now();
        self.batteries
            .iter_mut()
            .filter_map(|battery| {
                let handle = &battery.handle;
                let celsius =
                    battery
                        .state
                        .sample(now, || handle.tag(), |tag| handle.temperature(tag))?;
                Some(TemperatureReading {
                    label: battery.state.label.clone(),
                    celsius,
                    kind: TemperatureKind::Battery,
                })
            })
            .collect()
    }
}

/// Owns an `HDEVINFO` and destroys it on drop.
struct DeviceInfoSet(HDEVINFO);

impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

/// NUL-terminated device interface paths of every present battery.
fn battery_interface_paths() -> Result<Vec<Vec<u16>>, SourceError> {
    let set = unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVICE_BATTERY),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }
    .map_err(|err| SourceError::Unavailable(format!("SetupDiGetClassDevsW failed: {err}")))?;
    let set = DeviceInfoSet(set);

    let mut paths = Vec::new();
    for index in 0u32.. {
        let mut data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe {
            SetupDiEnumDeviceInterfaces(set.0, None, &GUID_DEVICE_BATTERY, index, &mut data)
        }
        .is_err()
        {
            break;
        }
        if let Some(path) = interface_path(&set, &data) {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn interface_path(set: &DeviceInfoSet, data: &SP_DEVICE_INTERFACE_DATA) -> Option<Vec<u16>> {
    let mut required = 0u32;
    // The sizing call fails with ERROR_INSUFFICIENT_BUFFER by design.
    let _ = unsafe {
        SetupDiGetDeviceInterfaceDetailW(set.0, data, None, 0, Some(&mut required), None)
    };
    if (required as usize) < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() {
        return None;
    }
    // u64 backing keeps the buffer aligned for the detail struct.
    let mut buf = vec![0u64; (required as usize).div_ceil(8)];
    let detail = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
    unsafe {
        (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        SetupDiGetDeviceInterfaceDetailW(set.0, data, Some(detail), required, None, None).ok()?;
        let start = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
        let max = (required as usize
            - std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath))
            / 2;
        let mut len = 0;
        while len < max && start.add(len).read_unaligned() != 0 {
            len += 1;
        }
        let mut path: Vec<u16> = (0..len).map(|i| start.add(i).read_unaligned()).collect();
        path.push(0);
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_deci_kelvin_to_celsius() {
        let celsius = deci_kelvin_to_celsius(2992).unwrap();
        assert!((celsius - 26.05).abs() < 1e-9);
    }

    #[test]
    fn zero_and_out_of_range_values_are_rejected() {
        assert_eq!(deci_kelvin_to_celsius(0), None);
        // 253.0 K = -20.15 C
        assert_eq!(deci_kelvin_to_celsius(2530), None);
        // 364.0 K = 90.85 C
        assert_eq!(deci_kelvin_to_celsius(3640), None);
        assert_eq!(deci_kelvin_to_celsius(u32::MAX), None);
    }

    #[test]
    fn an_unsupported_battery_is_not_queried_again() {
        let mut state = BatteryState::new("Battery".into());
        let mut now = Instant::now();
        assert_eq!(
            state.sample(now, || Some(1), |_| TemperatureQuery::Unsupported),
            None
        );
        now += QUERY_INTERVAL;
        assert_eq!(
            state.sample(
                now,
                || panic!("no tag query"),
                |_| panic!("no temperature query")
            ),
            None
        );
    }

    #[test]
    fn a_stale_tag_triggers_one_requery() {
        let mut state = BatteryState::new("Battery".into());
        let mut now = Instant::now();
        let mut tags = vec![2u32, 1];
        let mut tag_queries = 0;
        let mut seen = Vec::new();
        let celsius = state.sample(
            now,
            || {
                tag_queries += 1;
                tags.pop()
            },
            |tag| {
                seen.push(tag);
                if tag == 1 {
                    TemperatureQuery::StaleTag
                } else {
                    TemperatureQuery::Value(3000)
                }
            },
        );
        assert!((celsius.unwrap() - 26.85).abs() < 1e-9);
        assert_eq!(tag_queries, 2);
        assert_eq!(seen, vec![1, 2]);

        // The refreshed tag is cached for the next query.
        now += QUERY_INTERVAL;
        let celsius = state.sample(
            now,
            || panic!("tag is cached"),
            |tag| {
                assert_eq!(tag, 2);
                TemperatureQuery::Value(3100)
            },
        );
        assert!((celsius.unwrap() - 36.85).abs() < 1e-9);
    }

    #[test]
    fn a_second_stale_tag_gives_up_until_the_next_interval() {
        let mut state = BatteryState::new("Battery".into());
        let now = Instant::now();
        let mut queries = 0;
        let celsius = state.sample(
            now,
            || Some(1),
            |_| {
                queries += 1;
                TemperatureQuery::StaleTag
            },
        );
        assert_eq!(celsius, None);
        assert_eq!(queries, 2);
        assert!(!state.unsupported);
    }

    #[test]
    fn the_cached_value_repeats_between_queries() {
        let mut state = BatteryState::new("Battery".into());
        let start = Instant::now();
        let first = state.sample(start, || Some(1), |_| TemperatureQuery::Value(3000));
        assert!(first.is_some());
        let soon = start + Duration::from_secs(10);
        let repeated = state.sample(soon, || panic!("not due"), |_| panic!("not due"));
        assert_eq!(repeated, first);
    }

    #[test]
    fn a_missing_battery_yields_nothing_without_marking_it_unsupported() {
        let mut state = BatteryState::new("Battery".into());
        let now = Instant::now();
        assert_eq!(
            state.sample(now, || None, |_| panic!("no tag, no query")),
            None
        );
        assert!(!state.unsupported);
    }
}
