//! Reads a local NTFS volume's `$MFT` through a direct volume handle
//! (administrator rights). The only `unsafe` of the MFT source is the
//! Win32 calls and the aligned read buffer in this file.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crossbeam_channel::{bounded, Receiver};
use windows::core::PCWSTR;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Storage::FileSystem::{
    BusTypeUsb, CreateFileW, ReadFile, FILE_FLAG_NO_BUFFERING, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, FSCTL_GET_NTFS_VOLUME_DATA,
    IOCTL_STORAGE_QUERY_PROPERTY, NTFS_VOLUME_DATA_BUFFER, STORAGE_DEVICE_DESCRIPTOR,
    STORAGE_PROPERTY_QUERY,
};
use windows::Win32::System::IO::{DeviceIoControl, OVERLAPPED};

use super::attr::{self, ATTRIBUTE_LIST, BITMAP, DATA, FILE_NAME};
use super::error::MftError;
use super::facts::{parse_chunk, MftFactBatch};
use super::layout::{check_volume, extents_from_runs, Extent, MftLayout, VolumeData, VolumeFacts};
use super::record::{u16_at, u64_at, FileRecord, Geometry};
use super::runlist::{self, Run};
use crate::scan::options::CancelToken;
use crate::scan::progress::{ProgressFn, ScanProgress, Throttle};
use crate::volumes::Volume;
use crate::win::{self, OwnedHandle};

/// Bytes per read.
pub const CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// The bitmap is at most this large (one bit per record, 64 M records).
const MAX_BITMAP_BYTES: u64 = 8 * 1024 * 1024;

#[repr(C, align(4096))]
#[derive(Clone, Copy)]
struct Block([u8; 4096]);

/// A heap buffer aligned for unbuffered volume reads.
pub struct AlignedBuf {
    blocks: Vec<Block>,
    len: usize,
}

impl AlignedBuf {
    fn new(len: usize) -> Self {
        Self {
            blocks: vec![Block([0; 4096]); len.div_ceil(4096)],
            len,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: `blocks` is contiguous plain bytes at least `len` long.
        unsafe { std::slice::from_raw_parts(self.blocks.as_ptr().cast::<u8>(), self.len) }
    }

    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, borrowed mutably through `self`.
        unsafe { std::slice::from_raw_parts_mut(self.blocks.as_mut_ptr().cast::<u8>(), self.len) }
    }
}

fn io_error(error: &windows::core::Error) -> MftError {
    let code = win::win32_of(error);
    if code == win::ERROR_ACCESS_DENIED {
        MftError::AccessDenied
    } else {
        MftError::Io(std::io::Error::from_raw_os_error(code as i32).to_string())
    }
}

/// Reads `len` bytes at `offset`; both must be sector multiples.
fn read_at(handle: &OwnedHandle, offset: u64, len: usize) -> Result<AlignedBuf, MftError> {
    let mut buf = AlignedBuf::new(len);
    let mut overlapped = OVERLAPPED::default();
    overlapped.Anonymous.Anonymous.Offset = offset as u32;
    overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    let mut read = 0u32;
    // SAFETY: the buffer is aligned, sized `len` and outlives the
    // synchronous call; `overlapped` only carries the offset.
    unsafe {
        ReadFile(
            handle.raw(),
            Some(buf.as_bytes_mut()),
            Some(&mut read),
            Some(&mut overlapped),
        )
    }
    .map_err(|e| io_error(&e))?;
    if read as usize != len {
        return Err(MftError::Io("short read".into()));
    }
    Ok(buf)
}

/// A direct view of one volume's MFT.
pub struct NtfsVolume {
    handle: OwnedHandle,
    layout: MftLayout,
    extents: Vec<Extent>,
    bitmap: Vec<u8>,
    root_path: PathBuf,
    volume_id: String,
}

/// `\\?\Volume{GUID}` (no trailing backslash) from a volume id, else
/// `\\.\C:` from its drive letter.
fn device_path(volume: &Volume) -> Option<String> {
    let guid = volume.id.0.split('#').next().unwrap_or("");
    if guid.starts_with(r"\\?\Volume{") {
        return Some(guid.trim_end_matches('\\').to_string());
    }
    let primary = volume.primary_path()?;
    let bytes = primary.as_bytes();
    (bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic())
        .then(|| format!(r"\\.\{}:", bytes[0] as char))
}

impl NtfsVolume {
    /// Opens a volume for direct reading after checking it is a fixed,
    /// internal NTFS volume.
    pub fn open(volume: &Volume) -> Result<Self, MftError> {
        check_volume(&VolumeFacts {
            fs_type: volume.fs_type.clone(),
            kind: volume.kind,
            usb: false,
        })?;
        let device = device_path(volume).ok_or(MftError::NotFixed)?;
        let root = volume.primary_path().ok_or(MftError::NotFixed)?;
        Self::open_device(&device, Path::new(root), &volume.id.0)
    }

    /// Opens `device` (`\\.\X:` or `\\?\Volume{GUID}`), refusing USB
    /// drives, and reads and checks the MFT layout.
    pub fn open_device(device: &str, root: &Path, volume_id: &str) -> Result<Self, MftError> {
        let wide = win::wide(device);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN,
                None,
            )
        }
        .map_err(|error| match io_error(&error) {
            MftError::Io(message) => MftError::Open(message),
            other => other,
        })?;
        let handle = OwnedHandle::new(handle);
        if bus_is_usb(&handle) {
            return Err(MftError::Usb);
        }
        let data = volume_data(&handle)?;
        let layout = MftLayout::validate(&data)?;
        let geometry = Geometry::new(layout.record_size);

        let mut record0 = read_at(&handle, layout.mft_offset, layout.record_size)?;
        let record = FileRecord::parse(0, record0.as_bytes_mut(), geometry)
            .map_err(|e| MftError::Layout(format!("record 0: {e}")))?;
        let mut is_mft = false;
        let mut runs: Vec<Run> = Vec::new();
        let mut bitmap_attr: Option<(bool, Vec<u8>, u64)> = None;
        let mut list: Option<Vec<u8>> = None;
        for attribute in record.attributes() {
            let attribute = attribute.map_err(|e| MftError::Layout(format!("record 0: {e}")))?;
            match attribute.kind {
                FILE_NAME => {
                    let name = attr::file_name(&attribute)
                        .map_err(|e| MftError::Layout(format!("record 0: {e}")))?;
                    is_mft |= name.name == "$MFT".encode_utf16().collect::<Vec<_>>();
                }
                DATA if !attribute.has_name() && attribute.non_resident => {
                    let start = attr::start_vcn(&attribute).map_err(layout_error)?;
                    let bytes = attr::run_list(&attribute).map_err(layout_error)?;
                    runs.extend(runlist::decode(bytes, start).map_err(layout_error)?);
                }
                BITMAP if !attribute.has_name() => {
                    bitmap_attr = Some(if attribute.non_resident {
                        let bytes = attr::run_list(&attribute).map_err(layout_error)?;
                        let size = attr::data_size(&attribute).map_err(layout_error)?;
                        (true, bytes.to_vec(), size)
                    } else {
                        let value = attribute.resident_value().map_err(layout_error)?;
                        (false, value.to_vec(), value.len() as u64)
                    });
                }
                ATTRIBUTE_LIST if !attribute.non_resident => {
                    list = Some(attribute.resident_value().map_err(layout_error)?.to_vec());
                }
                _ => {}
            }
        }
        if !is_mft {
            return Err(MftError::Layout("record 0 is not the file table".into()));
        }

        let mut volume = Self {
            handle,
            layout,
            extents: Vec::new(),
            bitmap: Vec::new(),
            root_path: root.to_path_buf(),
            volume_id: volume_id.to_string(),
        };
        runs.sort_by_key(|run| run.vcn);
        // A fragmented table keeps later pieces of its data in extension
        // records named by the attribute list.
        if extents_from_runs(&runs, &layout, data.total_clusters).is_err() {
            if let Some(list) = &list {
                volume.extents = partial_extents(&runs, &layout);
                runs.extend(volume.extension_runs(list)?);
                runs.sort_by_key(|run| run.vcn);
                runs.dedup();
            }
        }
        volume.extents = extents_from_runs(&runs, &layout, data.total_clusters)?;
        if let Some((non_resident, bytes, size)) = bitmap_attr {
            volume.bitmap = if non_resident {
                volume.read_stream(&bytes, size.min(MAX_BITMAP_BYTES))?
            } else {
                bytes
            };
        }
        Ok(volume)
    }

    pub fn layout(&self) -> MftLayout {
        self.layout
    }

    pub fn root_path(&self) -> &Path {
        &self.root_path
    }

    pub fn volume_id(&self) -> &str {
        &self.volume_id
    }

    /// `$DATA` runs from extension records listed in `$MFT`'s resident
    /// attribute list.
    fn extension_runs(&self, list: &[u8]) -> Result<Vec<Run>, MftError> {
        let mut runs = Vec::new();
        let mut at = 0usize;
        while at + 0x1A <= list.len() {
            let kind = u32::from_le_bytes([list[at], list[at + 1], list[at + 2], list[at + 3]]);
            let len = usize::from(u16_at(list, at + 4).unwrap_or(0));
            if len < 0x1A {
                break;
            }
            let name_len = list[at + 6];
            let reference = u64_at(list, at + 0x10).unwrap_or(0) & 0x0000_FFFF_FFFF_FFFF;
            if kind == DATA && name_len == 0 && reference != 0 {
                let mut bytes = self.read_records(reference, 1)?;
                let geometry = Geometry::new(self.layout.record_size);
                let record =
                    FileRecord::parse(reference, &mut bytes, geometry).map_err(layout_error)?;
                for attribute in record.attributes() {
                    let attribute = attribute.map_err(layout_error)?;
                    if attribute.kind == DATA && !attribute.has_name() && attribute.non_resident {
                        let start = attr::start_vcn(&attribute).map_err(layout_error)?;
                        let bytes = attr::run_list(&attribute).map_err(layout_error)?;
                        runs.extend(runlist::decode(bytes, start).map_err(layout_error)?);
                    }
                }
            }
            at += len;
        }
        Ok(runs)
    }

    /// Reads a non-resident stream given its run list bytes.
    fn read_stream(&self, run_bytes: &[u8], size: u64) -> Result<Vec<u8>, MftError> {
        let runs = runlist::decode(run_bytes, 0).map_err(layout_error)?;
        let mut out = Vec::with_capacity(size as usize);
        for run in runs {
            if out.len() as u64 >= size {
                break;
            }
            let bytes = run.clusters * self.layout.cluster_size;
            let want = bytes.min(size - out.len() as u64);
            let Some(lcn) = run.lcn else {
                out.resize(out.len() + want as usize, 0);
                continue;
            };
            let aligned = want.next_multiple_of(self.layout.sector_size as u64);
            let buf = read_at(
                &self.handle,
                lcn * self.layout.cluster_size,
                aligned as usize,
            )?;
            out.extend_from_slice(&buf.as_bytes()[..want as usize]);
        }
        Ok(out)
    }

    /// Raw (not fixed-up) bytes of `count` records starting at `first`.
    pub fn read_records(&self, first: u64, count: u64) -> Result<Vec<u8>, MftError> {
        let size = self.layout.record_size as u64;
        let mut out = Vec::with_capacity((count * size) as usize);
        for number in first..first + count {
            let extent = self
                .extents
                .iter()
                .find(|e| number >= e.first_record && number < e.first_record + e.len / size)
                .ok_or_else(|| MftError::Layout(format!("record {number} is outside the table")))?;
            let offset = extent.offset + (number - extent.first_record) * size;
            out.extend_from_slice(read_at(&self.handle, offset, size as usize)?.as_bytes());
        }
        Ok(out)
    }

    /// Streams fact batches; the volume moves to a reader thread.
    pub fn into_facts(mut self, cancel: CancelToken, progress: ProgressFn) -> FactStream {
        let geometry = Geometry::new(self.layout.record_size);
        let total = self.layout.record_count;
        let bitmap = std::mem::take(&mut self.bitmap);
        let (sender, receiver) = bounded::<Result<Chunk, MftError>>(2);
        let reader_cancel = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("uplink-mft-read".into())
            .spawn(move || {
                for extent in &self.extents {
                    let mut done = 0u64;
                    while done < extent.len {
                        if reader_cancel.is_cancelled() {
                            return;
                        }
                        let len = (extent.len - done).min(CHUNK_BYTES as u64) as usize;
                        let first_record =
                            extent.first_record + done / self.layout.record_size as u64;
                        let result = read_at(&self.handle, extent.offset + done, len)
                            .map(|buf| Chunk { first_record, buf });
                        let failed = result.is_err();
                        if sender.send(result).is_err() || failed {
                            return;
                        }
                        done += len as u64;
                    }
                }
            });
        FactStream {
            receiver: spawned.ok().map(|_| receiver),
            geometry,
            bitmap,
            total,
            read: 0,
            bad: 0,
            bad_limit: (total / 100).max(16),
            cancel,
            progress,
            throttle: Throttle::new(),
            started: Instant::now(),
            pending: VecDeque::new(),
            done: false,
        }
    }
}

fn layout_error(error: super::error::RecordError) -> MftError {
    MftError::Layout(error.to_string())
}

/// Extents for the runs known so far, for reading extension records.
fn partial_extents(runs: &[Run], layout: &MftLayout) -> Vec<Extent> {
    let mut extents = Vec::new();
    let mut covered = 0u64;
    for run in runs {
        let Some(lcn) = run.lcn else { break };
        let len = run.clusters * layout.cluster_size;
        extents.push(Extent {
            offset: lcn * layout.cluster_size,
            len,
            first_record: covered / layout.record_size as u64,
        });
        covered += len;
    }
    extents
}

fn volume_data(handle: &OwnedHandle) -> Result<VolumeData, MftError> {
    let mut data = NTFS_VOLUME_DATA_BUFFER::default();
    let mut returned = 0u32;
    // SAFETY: the out buffer is passed with its size.
    unsafe {
        DeviceIoControl(
            handle.raw(),
            FSCTL_GET_NTFS_VOLUME_DATA,
            None,
            0,
            Some((&mut data as *mut NTFS_VOLUME_DATA_BUFFER).cast::<c_void>()),
            size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .map_err(|_| MftError::NotNtfs)?;
    Ok(VolumeData {
        bytes_per_sector: data.BytesPerSector,
        bytes_per_cluster: data.BytesPerCluster,
        bytes_per_record: data.BytesPerFileRecordSegment,
        mft_valid_data_length: u64::try_from(data.MftValidDataLength).unwrap_or(0),
        mft_start_lcn: u64::try_from(data.MftStartLcn).unwrap_or(u64::MAX),
        total_clusters: u64::try_from(data.TotalClusters).unwrap_or(0),
    })
}

fn bus_is_usb(handle: &OwnedHandle) -> bool {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut buffer = vec![0u64; 128];
    let mut returned = 0u32;
    // SAFETY: in and out buffers are passed with their sizes.
    let ok = unsafe {
        DeviceIoControl(
            handle.raw(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&query as *const STORAGE_PROPERTY_QUERY).cast::<c_void>()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            (buffer.len() * 8) as u32,
            Some(&mut returned),
            None,
        )
    };
    if ok.is_err() {
        return false;
    }
    // SAFETY: plain bytes of the stated length.
    let bytes =
        unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len() * 8) };
    let at = offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType);
    bytes
        .get(at..at + 4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        == Some(BusTypeUsb.0)
}

struct Chunk {
    first_record: u64,
    buf: AlignedBuf,
}

/// Fact batches read from a volume, parsed in parallel as chunks arrive.
pub struct FactStream {
    receiver: Option<Receiver<Result<Chunk, MftError>>>,
    geometry: Geometry,
    bitmap: Vec<u8>,
    total: u64,
    read: u64,
    bad: u64,
    bad_limit: u64,
    cancel: CancelToken,
    progress: ProgressFn,
    throttle: Throttle,
    started: Instant,
    pending: VecDeque<MftFactBatch>,
    done: bool,
}

impl FactStream {
    fn fail(&mut self, error: MftError) -> Option<Result<MftFactBatch, MftError>> {
        self.done = true;
        self.receiver = None;
        Some(Err(error))
    }
}

impl Iterator for FactStream {
    type Item = Result<MftFactBatch, MftError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(batch) = self.pending.pop_front() {
                return Some(Ok(batch));
            }
            if self.done {
                return None;
            }
            if self.cancel.is_cancelled() {
                return self.fail(MftError::Cancelled);
            }
            let Some(receiver) = &self.receiver else {
                return self.fail(MftError::Io("the reader could not start".into()));
            };
            let chunk = match receiver.recv() {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(error)) => return self.fail(error),
                Err(_) => {
                    self.done = true;
                    if self.cancel.is_cancelled() {
                        return self.fail(MftError::Cancelled);
                    }
                    return None;
                }
            };
            let mut chunk = chunk;
            let records = (chunk.buf.as_bytes().len() / self.geometry.record_size) as u64;
            let batch = parse_chunk(
                chunk.buf.as_bytes_mut(),
                chunk.first_record,
                self.geometry,
                &self.bitmap,
            );
            self.read += records;
            self.bad += u64::from(batch.corrupt) + u64::from(batch.torn);
            if self.bad > self.bad_limit {
                return self.fail(MftError::TooManyBadRecords {
                    bad: self.bad,
                    total: self.read,
                });
            }
            if self.throttle.due() || self.read >= self.total {
                (self.progress)(&ScanProgress {
                    entries: self.read,
                    elapsed: self.started.elapsed(),
                    records: Some((self.read, self.total)),
                    ..ScanProgress::default()
                });
            }
            self.pending.extend(batch.split_to_fit());
        }
    }
}
