//! SSD and NVMe temperatures from the inbox storage stack
//! (`IOCTL_STORAGE_QUERY_PROPERTY` with `StorageDeviceTemperatureProperty`):
//! no driver and no elevation beyond what the service already has.
//!
//! Disks are enumerated through SetupAPI device interfaces so gaps in the
//! `PhysicalDriveN` numbering do not matter. Rotational disks (and disks that
//! cannot say whether they rotate) are never opened for a temperature query,
//! because on some SATA drives the query is a SMART command that can delay
//! spin-down. Virtual disks and some USB bridges reject the property; those
//! drives are dropped quietly after repeated failures.

use std::mem::size_of;
use std::time::{Duration, Instant};

use uplink_proto::resources::{TemperatureKind, TemperatureReading};
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, StorageDeviceSeekPenaltyProperty,
    StorageDeviceTemperatureProperty, GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER,
    IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_ID,
    STORAGE_PROPERTY_QUERY,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::error::SourceError;

/// A drive's temperature is queried at most this often; the last value is
/// repeated in between.
const QUERY_INTERVAL: Duration = Duration::from_secs(30);
/// The disk list is rebuilt this often so hot-plugged drives appear.
const ENUMERATE_INTERVAL: Duration = Duration::from_secs(300);
/// Consecutive failed queries after which a drive is dropped until the next
/// enumeration.
const MAX_CONSECUTIVE_FAILURES: u32 = 3;

const MIN_PLAUSIBLE_C: f64 = -20.0;
const MAX_PLAUSIBLE_C: f64 = 120.0;

/// Offset of `TemperatureInfo[0]` in `STORAGE_TEMPERATURE_DATA_DESCRIPTOR`.
const DESCRIPTOR_INFO_OFFSET: usize = 24;
const DESCRIPTOR_INFO_COUNT_OFFSET: usize = 12;
/// `size_of::<STORAGE_TEMPERATURE_INFO>()`: `Index` then `Temperature` lead it.
#[cfg(test)]
const INFO_LEN: usize = 16;
const INFO_TEMPERATURE_OFFSET: usize = 2;

/// Reads the composite (first) sensor out of a
/// `STORAGE_TEMPERATURE_DATA_DESCRIPTOR` buffer. `None` when the buffer is
/// truncated, reports no sensors, or the value is implausible (drives report
/// `i16::MIN` for "unknown").
pub fn parse_temperature_descriptor(buf: &[u8]) -> Option<f64> {
    let count = u16::from_le_bytes(
        buf.get(DESCRIPTOR_INFO_COUNT_OFFSET..DESCRIPTOR_INFO_COUNT_OFFSET + 2)?
            .try_into()
            .ok()?,
    );
    if count == 0 {
        return None;
    }
    let at = DESCRIPTOR_INFO_OFFSET + INFO_TEMPERATURE_OFFSET;
    let raw = i16::from_le_bytes(buf.get(at..at + 2)?.try_into().ok()?);
    let celsius = f64::from(raw);
    (MIN_PLAUSIBLE_C..=MAX_PLAUSIBLE_C)
        .contains(&celsius)
        .then_some(celsius)
}

/// Product id of a `STORAGE_DEVICE_DESCRIPTOR` buffer, trimmed.
fn parse_product_id(buf: &[u8]) -> Option<String> {
    // `ProductIdOffset` follows Version, Size, DeviceType, DeviceTypeModifier,
    // RemovableMedia, CommandQueueing and VendorIdOffset.
    let offset = u32::from_le_bytes(buf.get(16..20)?.try_into().ok()?) as usize;
    if offset == 0 {
        return None;
    }
    let tail = buf.get(offset..)?;
    let len = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    let name = String::from_utf8_lossy(&tail[..len]).trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// Per-drive cadence and failure bookkeeping, independent of the OS query.
#[derive(Debug)]
struct DriveState {
    label: String,
    last_celsius: Option<f64>,
    last_query: Option<Instant>,
    failures: u32,
}

impl DriveState {
    fn new(label: String) -> Self {
        Self {
            label,
            last_celsius: None,
            last_query: None,
            failures: 0,
        }
    }

    fn dropped(&self) -> bool {
        self.failures >= MAX_CONSECUTIVE_FAILURES
    }

    /// Runs `query` when the interval has elapsed and otherwise repeats the
    /// cached value. A failed query keeps the previous value until the drive
    /// is dropped.
    fn sample(&mut self, now: Instant, query: impl FnOnce() -> Option<f64>) -> Option<f64> {
        if self.dropped() {
            return None;
        }
        let due = self
            .last_query
            .is_none_or(|at| now.saturating_duration_since(at) >= QUERY_INTERVAL);
        if due {
            self.last_query = Some(now);
            match query() {
                Some(celsius) => {
                    self.failures = 0;
                    self.last_celsius = Some(celsius);
                }
                None => {
                    self.failures += 1;
                    if self.dropped() {
                        self.last_celsius = None;
                    }
                }
            }
        }
        self.last_celsius
    }
}

/// Owns a device handle opened with no access rights.
struct DiskHandle(HANDLE);

// The handle is only used from the sampler that owns it.
unsafe impl Send for DiskHandle {}

impl Drop for DiskHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl DiskHandle {
    fn open(path: &[u16]) -> Option<Self> {
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                0,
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

    fn ioctl(&self, code: u32, input: Option<&[u8]>, out: &mut [u8]) -> Option<usize> {
        let mut returned = 0u32;
        unsafe {
            DeviceIoControl(
                self.0,
                code,
                input.map(|b| b.as_ptr().cast()),
                input.map_or(0, |b| b.len() as u32),
                Some(out.as_mut_ptr().cast()),
                out.len() as u32,
                Some(&mut returned),
                None,
            )
        }
        .ok()?;
        Some(returned as usize)
    }

    fn query_property(&self, property: STORAGE_PROPERTY_ID, out: &mut [u8]) -> Option<usize> {
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: property,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let input = unsafe {
            std::slice::from_raw_parts(
                (&query as *const STORAGE_PROPERTY_QUERY).cast::<u8>(),
                size_of::<STORAGE_PROPERTY_QUERY>(),
            )
        };
        self.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, Some(input), out)
    }

    /// `Some(false)` only for a disk that positively reports no seek penalty.
    fn is_solid_state(&self) -> bool {
        let mut buf = [0u8; 16];
        match self.query_property(StorageDeviceSeekPenaltyProperty, &mut buf) {
            // `IncursSeekPenalty` follows Version and Size.
            Some(len) if len > 8 => buf[8] == 0,
            _ => false,
        }
    }

    fn model(&self) -> Option<String> {
        let mut buf = [0u8; 1024];
        let len = self.query_property(StorageDeviceProperty, &mut buf)?;
        parse_product_id(&buf[..len])
    }

    fn device_number(&self) -> Option<u32> {
        let mut buf = [0u8; size_of::<STORAGE_DEVICE_NUMBER>()];
        let len = self.ioctl(IOCTL_STORAGE_GET_DEVICE_NUMBER, None, &mut buf)?;
        // `DeviceNumber` follows `DeviceType`; both are u32.
        (len >= 8).then(|| u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]))
    }

    fn temperature(&self) -> Option<f64> {
        let mut buf = [0u8; 256];
        let len = self.query_property(StorageDeviceTemperatureProperty, &mut buf)?;
        parse_temperature_descriptor(&buf[..len])
    }
}

struct Drive {
    path: Vec<u16>,
    handle: DiskHandle,
    state: DriveState,
}

/// Drive temperatures for every SSD/NVMe disk that answers the query.
pub struct DriveTemperatureSource {
    drives: Vec<Drive>,
    enumerated_at: Instant,
}

impl DriveTemperatureSource {
    pub fn open() -> Result<Self, SourceError> {
        let mut source = Self {
            drives: Vec::new(),
            enumerated_at: Instant::now(),
        };
        source.enumerate()?;
        Ok(source)
    }

    /// Never fails: an unreadable drive just contributes nothing.
    pub fn sample(&mut self) -> Vec<TemperatureReading> {
        let now = Instant::now();
        if now.saturating_duration_since(self.enumerated_at) >= ENUMERATE_INTERVAL {
            if let Err(err) = self.enumerate() {
                tracing::debug!(error = %err, "drive enumeration failed");
            }
        }
        self.drives
            .iter_mut()
            .filter_map(|drive| {
                let handle = &drive.handle;
                let celsius = drive.state.sample(now, || handle.temperature())?;
                Some(TemperatureReading {
                    label: drive.state.label.clone(),
                    celsius,
                    kind: TemperatureKind::Storage,
                })
            })
            .collect()
    }

    /// Rebuilds the disk list. Drives that are still healthy keep their
    /// cadence state; dropped drives are retried from scratch.
    fn enumerate(&mut self) -> Result<(), SourceError> {
        let paths = disk_interface_paths()?;
        let mut previous = std::mem::take(&mut self.drives);
        for (index, path) in paths.into_iter().enumerate() {
            if let Some(at) = previous
                .iter()
                .position(|d| d.path == path && !d.state.dropped())
            {
                self.drives.push(previous.swap_remove(at));
                continue;
            }
            let Some(handle) = DiskHandle::open(&path) else {
                continue;
            };
            if !handle.is_solid_state() {
                continue;
            }
            let number = handle.device_number().unwrap_or(index as u32);
            let label = match handle.model() {
                Some(model) => format!("Drive {number} {model}"),
                None => format!("Drive {number}"),
            };
            self.drives.push(Drive {
                path,
                handle,
                state: DriveState::new(label),
            });
        }
        self.drives
            .sort_by(|a, b| a.state.label.cmp(&b.state.label));
        self.enumerated_at = Instant::now();
        Ok(())
    }
}

/// Owns an `HDEVINFO` and destroys it on drop.
struct DeviceInfoSet(HDEVINFO);

impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

/// NUL-terminated device interface paths of every present disk.
fn disk_interface_paths() -> Result<Vec<Vec<u16>>, SourceError> {
    let set = unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVINTERFACE_DISK),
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
            SetupDiEnumDeviceInterfaces(set.0, None, &GUID_DEVINTERFACE_DISK, index, &mut data)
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

    fn descriptor(info_count: u16, temperature: i16) -> Vec<u8> {
        let mut buf = vec![0u8; DESCRIPTOR_INFO_OFFSET + INFO_LEN];
        buf[0..4].copy_from_slice(&1u32.to_le_bytes());
        let size = buf.len() as u32;
        buf[4..8].copy_from_slice(&size.to_le_bytes());
        buf[8..10].copy_from_slice(&85i16.to_le_bytes());
        buf[10..12].copy_from_slice(&70i16.to_le_bytes());
        buf[12..14].copy_from_slice(&info_count.to_le_bytes());
        let at = DESCRIPTOR_INFO_OFFSET + INFO_TEMPERATURE_OFFSET;
        buf[at..at + 2].copy_from_slice(&temperature.to_le_bytes());
        buf
    }

    #[test]
    fn descriptor_layout_matches_the_windows_bindings() {
        use windows::Win32::System::Ioctl::{
            STORAGE_TEMPERATURE_DATA_DESCRIPTOR, STORAGE_TEMPERATURE_INFO,
        };
        assert_eq!(
            std::mem::offset_of!(STORAGE_TEMPERATURE_DATA_DESCRIPTOR, InfoCount),
            DESCRIPTOR_INFO_COUNT_OFFSET
        );
        assert_eq!(
            std::mem::offset_of!(STORAGE_TEMPERATURE_DATA_DESCRIPTOR, TemperatureInfo),
            DESCRIPTOR_INFO_OFFSET
        );
        assert_eq!(size_of::<STORAGE_TEMPERATURE_INFO>(), INFO_LEN);
        assert_eq!(
            std::mem::offset_of!(STORAGE_TEMPERATURE_INFO, Temperature),
            INFO_TEMPERATURE_OFFSET
        );
    }

    #[test]
    fn parses_the_composite_sensor() {
        assert_eq!(parse_temperature_descriptor(&descriptor(1, 41)), Some(41.0));
    }

    #[test]
    fn zero_info_count_yields_nothing() {
        assert_eq!(parse_temperature_descriptor(&descriptor(0, 41)), None);
    }

    #[test]
    fn truncated_buffers_yield_nothing() {
        let full = descriptor(1, 41);
        assert_eq!(parse_temperature_descriptor(&full[..10]), None);
        assert_eq!(
            parse_temperature_descriptor(&full[..DESCRIPTOR_INFO_OFFSET + 2]),
            None
        );
        assert_eq!(parse_temperature_descriptor(&[]), None);
    }

    #[test]
    fn out_of_range_values_are_rejected() {
        assert_eq!(parse_temperature_descriptor(&descriptor(1, i16::MIN)), None);
        assert_eq!(parse_temperature_descriptor(&descriptor(1, 121)), None);
        assert_eq!(parse_temperature_descriptor(&descriptor(1, -21)), None);
        assert_eq!(
            parse_temperature_descriptor(&descriptor(1, -20)),
            Some(-20.0)
        );
        assert_eq!(
            parse_temperature_descriptor(&descriptor(1, 120)),
            Some(120.0)
        );
    }

    #[test]
    fn product_id_is_trimmed() {
        let mut buf = vec![0u8; 64];
        buf[16..20].copy_from_slice(&40u32.to_le_bytes());
        buf[40..53].copy_from_slice(b"  Samsung X  ");
        assert_eq!(parse_product_id(&buf).as_deref(), Some("Samsung X"));
        assert_eq!(parse_product_id(&buf[..16]), None);
        buf[16..20].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse_product_id(&buf), None);
    }

    #[test]
    fn a_drive_is_dropped_after_three_consecutive_misses() {
        let mut state = DriveState::new("Drive 0 X".into());
        let mut now = Instant::now();
        assert_eq!(state.sample(now, || Some(40.0)), Some(40.0));
        for _ in 0..2 {
            now += QUERY_INTERVAL;
            assert_eq!(state.sample(now, || None), Some(40.0));
            assert!(!state.dropped());
        }
        now += QUERY_INTERVAL;
        assert_eq!(state.sample(now, || None), None);
        assert!(state.dropped());
        now += QUERY_INTERVAL;
        assert_eq!(
            state.sample(now, || panic!("dropped drives are not queried")),
            None
        );
    }

    #[test]
    fn a_success_resets_the_failure_count() {
        let mut state = DriveState::new("Drive 0 X".into());
        let mut now = Instant::now();
        state.sample(now, || None);
        now += QUERY_INTERVAL;
        state.sample(now, || None);
        now += QUERY_INTERVAL;
        state.sample(now, || Some(35.0));
        now += QUERY_INTERVAL;
        state.sample(now, || None);
        assert!(!state.dropped());
    }

    #[test]
    fn the_cached_value_repeats_between_queries() {
        let mut state = DriveState::new("Drive 0 X".into());
        let start = Instant::now();
        assert_eq!(state.sample(start, || Some(40.0)), Some(40.0));
        let soon = start + Duration::from_secs(10);
        assert_eq!(state.sample(soon, || panic!("not due yet")), Some(40.0));
        let due = start + QUERY_INTERVAL;
        assert_eq!(state.sample(due, || Some(42.0)), Some(42.0));
    }
}
