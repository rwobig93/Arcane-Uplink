//! Raw PawnIO device IOCTL transport. Mirrors the documented interface in
//! upstream `PawnIO/include/pawnio_um.h` and `PawnIOLib/PawnIOLib.cpp`:
//! `IOCTL_PIO_LOAD_BINARY` takes the signed module blob; `IOCTL_PIO_EXECUTE_FN`
//! takes a 32-byte NUL-padded function name followed by little-endian `u64`
//! arguments and returns `u64` results. One handle holds one loaded module.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::error::SourceError;

/// Win32 path to the NT device `\Device\PawnIO`.
pub const DEVICE_PATH: &str = r"\\?\GLOBALROOT\Device\PawnIO";
pub const FN_NAME_LENGTH: usize = 32;
const DEVICE_TYPE: u32 = 41394;
/// Upper bound on module size - upstream modules are a few KiB.
const MAX_MODULE_BYTES: usize = 16 * 1024 * 1024;

/// `CTL_CODE(type, function, METHOD_BUFFERED, FILE_ANY_ACCESS)`.
const fn ctl_code(device_type: u32, function: u32) -> u32 {
    (device_type << 16) | (function << 2)
}

pub const IOCTL_PIO_LOAD_BINARY: u32 = ctl_code(DEVICE_TYPE, 0x821);
pub const IOCTL_PIO_EXECUTE_FN: u32 = ctl_code(DEVICE_TYPE, 0x841);

/// Executes a function of the module loaded on a PawnIO handle. Abstracted
/// so register readers are testable against recorded responses.
pub trait PawnIoTransport {
    fn execute(
        &mut self,
        function: &str,
        input: &[u64],
        out_len: usize,
    ) -> Result<Vec<u64>, SourceError>;
}

/// Builds the `IOCTL_PIO_EXECUTE_FN` input buffer.
pub fn encode_execute_input(function: &str, input: &[u64]) -> Result<Vec<u8>, SourceError> {
    if !function.is_ascii() || function.contains('\0') || function.len() >= FN_NAME_LENGTH {
        return Err(SourceError::Parse(format!(
            "invalid PawnIO function name {function:?}"
        )));
    }
    let mut buffer = vec![0u8; FN_NAME_LENGTH + input.len() * 8];
    buffer[..function.len()].copy_from_slice(function.as_bytes());
    for (chunk, value) in buffer[FN_NAME_LENGTH..].chunks_exact_mut(8).zip(input) {
        chunk.copy_from_slice(&value.to_le_bytes());
    }
    Ok(buffer)
}

/// Decodes the first `written` bytes of an execute output buffer.
pub fn decode_execute_output(buffer: &[u8], written: usize) -> Vec<u64> {
    buffer[..written.min(buffer.len())]
        .chunks_exact(8)
        .map(|chunk| {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(chunk);
            u64::from_le_bytes(bytes)
        })
        .collect()
}

/// An open handle to the PawnIO device.
pub struct PawnIoDevice {
    file: File,
}

impl PawnIoDevice {
    /// Opens the device. `NotFound` means the driver is not running;
    /// `PermissionDenied` means the process is not elevated.
    pub fn open() -> Result<Self, std::io::Error> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(DEVICE_PATH)?;
        Ok(Self { file })
    }

    /// Loads a signed module blob, passed through unmodified; the driver
    /// rejects unsigned or tampered modules.
    pub fn load_module(&mut self, blob: &[u8]) -> Result<(), SourceError> {
        if blob.is_empty() || blob.len() > MAX_MODULE_BYTES {
            return Err(SourceError::Parse(format!(
                "unexpected PawnIO module size {} bytes",
                blob.len()
            )));
        }
        self.ioctl(
            IOCTL_PIO_LOAD_BINARY,
            blob.as_ptr().cast(),
            blob.len() as u32,
            std::ptr::null_mut(),
            0,
        )
        .map(|_| ())
    }

    fn ioctl(
        &self,
        code: u32,
        input: *const c_void,
        input_len: u32,
        output: *mut c_void,
        output_len: u32,
    ) -> Result<u32, SourceError> {
        let mut returned = 0u32;
        // SAFETY: the handle is owned by `self.file` and open for the call's
        // duration; input/output pointers come from live slices whose lengths
        // are passed alongside; the handle is synchronous so no OVERLAPPED.
        let ok = unsafe {
            DeviceIoControl(
                self.file.as_raw_handle() as _,
                code,
                input,
                input_len,
                output,
                output_len,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(returned)
    }
}

impl PawnIoTransport for PawnIoDevice {
    fn execute(
        &mut self,
        function: &str,
        input: &[u64],
        out_len: usize,
    ) -> Result<Vec<u64>, SourceError> {
        let request = encode_execute_input(function, input)?;
        let mut response = vec![0u8; out_len * 8];
        let written = self.ioctl(
            IOCTL_PIO_EXECUTE_FN,
            request.as_ptr().cast(),
            request.len() as u32,
            response.as_mut_ptr().cast(),
            response.len() as u32,
        )?;
        Ok(decode_execute_output(&response, written as usize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_codes_match_upstream_header() {
        // 41394 << 16 | 0x821 << 2 / 0x841 << 2, as in LibreHardwareMonitor.
        assert_eq!(IOCTL_PIO_LOAD_BINARY, 0xA1B2_2084);
        assert_eq!(IOCTL_PIO_EXECUTE_FN, 0xA1B2_2104);
    }

    #[test]
    fn execute_input_pads_name_and_appends_le_args() {
        let buffer = encode_execute_input("ioctl_read_msr", &[0x19C]).unwrap();
        assert_eq!(buffer.len(), 40);
        assert_eq!(&buffer[..14], b"ioctl_read_msr");
        assert!(buffer[14..32].iter().all(|b| *b == 0));
        assert_eq!(&buffer[32..], &[0x9C, 0x01, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn execute_input_rejects_overlong_or_non_ascii_names() {
        assert!(encode_execute_input(&"x".repeat(32), &[]).is_err());
        assert!(encode_execute_input("ioctl_\u{e9}", &[]).is_err());
        assert!(encode_execute_input(&"x".repeat(31), &[]).is_ok());
    }

    #[test]
    fn execute_output_respects_written_length() {
        let mut buffer = vec![0u8; 16];
        buffer[..8].copy_from_slice(&0x8826_0000u64.to_le_bytes());
        buffer[8..].copy_from_slice(&7u64.to_le_bytes());
        assert_eq!(decode_execute_output(&buffer, 8), vec![0x8826_0000]);
        assert_eq!(decode_execute_output(&buffer, 16), vec![0x8826_0000, 7]);
        assert!(decode_execute_output(&buffer, 0).is_empty());
    }
}
