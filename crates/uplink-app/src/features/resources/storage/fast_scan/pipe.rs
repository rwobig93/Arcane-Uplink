//! The Windows pieces of a helper scan: the single-use overlapped pipe
//! server and the UAC launch of `uplink-agent elevated-scan`.

use std::io::{self, Read};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use uplink_osops::scan::CancelToken;
use uplink_proto::elevated::{scan_pipe_name, SCAN_PIPE_CLIENT_ACCESS, SCAN_SUBCOMMAND};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE,
    HLOCAL, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    ReadFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_INBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use super::{HelperStarter, ScanPipeServer, StartedHelper};
use crate::platform::elevated_request::{
    ElevatedActionError, ElevatedHelperLauncher, ElevatedRequestFile, ACTION_WAIT_LIMIT,
};
use crate::platform::elevation::{ElevatedChild, Elevation};

/// Waits are sliced so a cancel is seen within this long.
const SLICE_MS: u32 = 100;
/// Name collisions (another first instance) are retried this many times.
const NAME_ATTEMPTS: usize = 4;

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: owned and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// SAFETY: kernel handles may be used from any thread.
unsafe impl Send for Handle {}

/// An inbound, single-instance, local-only pipe that only the signed-in
/// user and administrators can open for writing.
pub struct OverlappedPipeServer {
    name: String,
    pipe: Handle,
    event: Handle,
    overlapped: Box<OVERLAPPED>,
}

// SAFETY: the handles are kernel handles and the OVERLAPPED is only touched
// by the thread that owns the server.
unsafe impl Send for OverlappedPipeServer {}

impl OverlappedPipeServer {
    pub fn create() -> io::Result<Self> {
        let sid = Elevation::current_user_sid()?;
        Self::create_for(&sid)
    }

    /// [`SCAN_PIPE_CLIENT_ACCESS`] for `sid` and Administrators, nothing for
    /// anyone else.
    pub fn sddl(sid: &str) -> String {
        format!(
            "D:P(A;;0x{SCAN_PIPE_CLIENT_ACCESS:x};;;{sid})(A;;0x{SCAN_PIPE_CLIENT_ACCESS:x};;;BA)"
        )
    }

    pub fn create_for(sid: &str) -> io::Result<Self> {
        let sddl: Vec<u16> = Self::sddl(sid)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: a NUL-terminated SDDL string and an out parameter freed
        // below with LocalFree.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .map_err(io::Error::other)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let mut result = Err(io::Error::other("no pipe name was free"));
        for _ in 0..NAME_ATTEMPTS {
            let name = scan_pipe_name();
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: a NUL-terminated name and live security attributes.
            let pipe = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                    PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    0,
                    1 << 20,
                    0,
                    Some(&attributes),
                )
            };
            if pipe.is_invalid() {
                // A first instance of this name already exists: pick another.
                result = Err(io::Error::last_os_error());
                continue;
            }
            result = Self::with_pipe(name, Handle(pipe));
            break;
        }
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
        result
    }

    fn with_pipe(name: String, pipe: Handle) -> io::Result<Self> {
        // SAFETY: a manual-reset, unnamed event.
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map(Handle)
            .map_err(io::Error::other)?;
        Ok(Self {
            name,
            pipe,
            event,
            overlapped: Box::default(),
        })
    }

    fn fresh_overlapped(&mut self) -> *mut OVERLAPPED {
        *self.overlapped = OVERLAPPED {
            hEvent: self.event.0,
            ..OVERLAPPED::default()
        };
        &mut *self.overlapped
    }

    /// Waits for a pending operation in slices; cancels it on timeout or
    /// cancel. Returns the bytes transferred.
    fn finish_pending(
        &mut self,
        deadline: Option<Instant>,
        cancel: &CancelToken,
    ) -> io::Result<u32> {
        loop {
            // SAFETY: a live event handle.
            if unsafe { WaitForSingleObject(self.event.0, SLICE_MS) } == WAIT_OBJECT_0 {
                break;
            }
            let expired = deadline.is_some_and(|at| Instant::now() >= at);
            if cancel.is_cancelled() || expired {
                // SAFETY: cancels this handle's pending I/O, then waits for
                // the cancellation so the OVERLAPPED is no longer in use.
                unsafe {
                    let _ = CancelIoEx(self.pipe.0, Some(&*self.overlapped));
                    let mut ignored = 0u32;
                    let _ = GetOverlappedResult(self.pipe.0, &*self.overlapped, &mut ignored, true);
                }
                return Err(io::Error::new(io::ErrorKind::TimedOut, "stopped waiting"));
            }
        }
        let mut transferred = 0u32;
        // SAFETY: the operation completed; reads its result.
        unsafe { GetOverlappedResult(self.pipe.0, &*self.overlapped, &mut transferred, false) }
            .map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xFFFF))?;
        Ok(transferred)
    }

    fn read_some(&mut self, buf: &mut [u8], cancel: &CancelToken) -> io::Result<usize> {
        if cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let overlapped = self.fresh_overlapped();
        // SAFETY: the buffer and the boxed OVERLAPPED outlive the operation,
        // which finish_pending waits out.
        let started = unsafe { ReadFile(self.pipe.0, Some(buf), None, Some(overlapped)) };
        match started {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {}
            Err(error) if error.code() == ERROR_BROKEN_PIPE.to_hresult() => return Ok(0),
            Err(error) => return Err(io::Error::other(error)),
        }
        match self.finish_pending(None, cancel) {
            Ok(read) => Ok(read as usize),
            Err(error) if error.raw_os_error() == Some(ERROR_BROKEN_PIPE.0 as i32) => Ok(0),
            Err(error) => Err(error),
        }
    }
}

impl ScanPipeServer for OverlappedPipeServer {
    fn name(&self) -> &str {
        &self.name
    }

    fn accept(&mut self, limit: Duration, cancel: &CancelToken) -> bool {
        let overlapped = self.fresh_overlapped();
        // SAFETY: the boxed OVERLAPPED outlives the operation.
        match unsafe { ConnectNamedPipe(self.pipe.0, Some(overlapped)) } {
            Ok(()) => true,
            Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => true,
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => self
                .finish_pending(Some(Instant::now() + limit), cancel)
                .is_ok(),
            Err(_) => false,
        }
    }

    fn client_pid(&self) -> Option<u32> {
        let mut pid = 0u32;
        // SAFETY: a connected pipe handle and an out parameter.
        unsafe { GetNamedPipeClientProcessId(self.pipe.0, &mut pid) }
            .ok()
            .map(|()| pid)
    }

    fn reader<'a>(&'a mut self, cancel: &'a CancelToken) -> Box<dyn Read + 'a> {
        Box::new(PipeReader {
            server: self,
            cancel,
        })
    }
}

struct PipeReader<'a> {
    server: &'a mut OverlappedPipeServer,
    cancel: &'a CancelToken,
}

impl Read for PipeReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.server.read_some(buf, self.cancel)
    }
}

/// Starts the helper through the UAC prompt and keeps its process.
pub struct UacHelperStarter {
    launcher: ElevatedHelperLauncher,
}

impl UacHelperStarter {
    pub fn beside_this_app() -> Result<Self, ElevatedActionError> {
        Ok(Self {
            launcher: ElevatedHelperLauncher::beside_this_app(ACTION_WAIT_LIMIT)?,
        })
    }
}

impl HelperStarter for UacHelperStarter {
    fn start(
        &self,
        request: &ElevatedRequestFile,
    ) -> Result<Box<dyn StartedHelper>, ElevatedActionError> {
        let child = Elevation::run_elevated(&self.launcher.launch(SCAN_SUBCOMMAND, request))?;
        Ok(Box::new(UacHelper(child)))
    }
}

struct UacHelper(ElevatedChild);

impl StartedHelper for UacHelper {
    fn pid(&self) -> Option<u32> {
        self.0.pid()
    }

    fn wait(self: Box<Self>, limit: Duration) -> Option<u32> {
        let (done, exited) = mpsc::channel();
        let child = self.0;
        std::thread::spawn(move || {
            let _ = done.send(child.wait());
        });
        exited.recv_timeout(limit).ok().flatten()
    }
}
