//! Windows named pipe backend: explicit DACL, remote clients rejected, peer
//! identity from the client's impersonation token, and a client-side pipe
//! owner check against pipe squatting.

use std::ffi::{c_void, OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer, PipeMode, ServerOptions};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, ERROR_SUCCESS, HANDLE, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, GetSecurityInfo, SetNamedSecurityInfoW, SetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, GetAce, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, GetTokenInformation, RevertToSelf, TokenUser,
    WinBuiltinAdministratorsSid, WinInteractiveSid, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    DACL_SECURITY_INFORMATION, OBJECT_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    SECURITY_MAX_SID_SIZE, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER, WELL_KNOWN_SID_TYPE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, ImpersonateNamedPipeClient,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
};

use super::policy::{self, EndpointProblem, PIPE_CLIENT_ACCESS, SID_LOCAL_SYSTEM};
use super::{
    Endpoint, Listener, PeerCredentials, ServerConnection, Transport, TransportOptions, WindowsPeer,
};

/// Upper bound on simultaneous pipe instances (connected clients + one
/// pending instance). Must be identical for every instance of the pipe.
pub const MAX_PIPE_INSTANCES: usize = 64;

/// How long `connect` retries while every pipe instance is busy.
const PIPE_BUSY_RETRY_WINDOW: Duration = Duration::from_secs(2);

fn to_wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

fn win_error(err: windows::core::Error) -> io::Error {
    io::Error::from(err)
}

/// Closes a Win32 handle on drop.
struct OwnedWinHandle(HANDLE);

impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by a successful Win32 open call and
        // is closed exactly once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Reverts thread impersonation on drop. Failing to revert would leave a
/// privileged agent thread running as the client, so the process aborts.
struct RevertToSelfGuard;

impl Drop for RevertToSelfGuard {
    fn drop(&mut self) {
        // SAFETY: RevertToSelf has no preconditions.
        if unsafe { RevertToSelf() }.is_err() {
            std::process::abort();
        }
    }
}

/// A well-known SID stored in an owned, stable buffer.
struct WellKnownSid {
    buf: Box<[u8; SECURITY_MAX_SID_SIZE as usize]>,
}

impl WellKnownSid {
    fn new(kind: WELL_KNOWN_SID_TYPE) -> io::Result<Self> {
        let mut buf = Box::new([0u8; SECURITY_MAX_SID_SIZE as usize]);
        let mut size = SECURITY_MAX_SID_SIZE;
        // SAFETY: buffer is SECURITY_MAX_SID_SIZE bytes, matching `size`.
        unsafe {
            CreateWellKnownSid(kind, None, Some(PSID(buf.as_mut_ptr().cast())), &mut size)
                .map_err(win_error)?;
        }
        Ok(Self { buf })
    }

    fn as_psid(&self) -> PSID {
        PSID(self.buf.as_ptr() as *mut c_void)
    }
}

fn sid_to_string(sid: PSID) -> io::Result<String> {
    let mut out = PWSTR::null();
    // SAFETY: `sid` points to a valid SID; the returned string is LocalFree'd.
    unsafe {
        ConvertSidToStringSidW(sid, &mut out).map_err(win_error)?;
        let result = out
            .to_string()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
        let _ = LocalFree(Some(HLOCAL(out.0.cast())));
        result
    }
}

fn token_user_sid(token: HANDLE) -> io::Result<String> {
    let mut len = 0u32;
    // SAFETY: size query with no buffer; failure (insufficient buffer) is
    // expected and only `len` is used.
    unsafe {
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
    }
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 buffer so the TOKEN_USER (which contains pointers) is aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: buffer holds at least `len` bytes and is 8-byte aligned.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )
        .map_err(win_error)?;
        let token_user = &*(buf.as_ptr() as *const TOKEN_USER);
        sid_to_string(token_user.User.Sid)
    }
}

fn token_is_member(token: HANDLE, sid: &WellKnownSid) -> io::Result<bool> {
    let mut is_member = BOOL(0);
    // SAFETY: `token` is an impersonation token opened with TOKEN_QUERY.
    unsafe {
        CheckTokenMembership(Some(token), sid.as_psid(), &mut is_member).map_err(win_error)?;
    }
    Ok(is_member.as_bool())
}

/// String SID of the user the current process runs as.
pub fn current_process_user_sid() -> io::Result<String> {
    let mut token = HANDLE(std::ptr::null_mut());
    // SAFETY: GetCurrentProcess returns a pseudo handle; token is closed by
    // the guard.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(win_error)?;
    }
    let token = OwnedWinHandle(token);
    token_user_sid(token.0)
}

/// Resolves the identity of the client connected to `pipe`.
fn query_pipe_client(pipe: HANDLE) -> io::Result<WindowsPeer> {
    let mut pid = 0u32;
    // SAFETY: `pipe` is a connected server pipe handle owned by the caller.
    unsafe {
        GetNamedPipeClientProcessId(pipe, &mut pid).map_err(win_error)?;
    }

    // Impersonate only long enough to open the thread token; revert before
    // doing anything else. No `.await` can happen in this block.
    let token = {
        // SAFETY: see above; impersonation is reverted by the guard even on
        // early return.
        unsafe { ImpersonateNamedPipeClient(pipe).map_err(win_error)? };
        let guard = RevertToSelfGuard;
        let mut token = HANDLE(std::ptr::null_mut());
        // OpenAsSelf = true: the access check for opening the token uses the
        // agent's own identity. Fails for anonymous-level clients, which are
        // therefore rejected.
        // SAFETY: GetCurrentThread returns a pseudo handle.
        let opened = unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token) };
        drop(guard);
        opened.map_err(win_error)?;
        OwnedWinHandle(token)
    };

    let user_sid = token_user_sid(token.0)?;
    let admins = WellKnownSid::new(WinBuiltinAdministratorsSid)?;
    let interactive = WellKnownSid::new(WinInteractiveSid)?;
    Ok(WindowsPeer {
        pid,
        is_local_system: user_sid == SID_LOCAL_SYSTEM,
        is_elevated_admin: token_is_member(token.0, &admins)?,
        is_interactive: token_is_member(token.0, &interactive)?,
        user_sid,
    })
}

/// One ACE as read back from a security descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AceSummary {
    /// 0 = access allowed, 1 = access denied, others as defined by Win32.
    pub ace_type: u8,
    pub flags: u8,
    pub mask: u32,
    pub sid: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaclSummary {
    pub protected: bool,
    pub aces: Vec<AceSummary>,
}

/// Reads the DACL of a security descriptor. A missing or NULL DACL (which
/// would grant everyone full access) is reported as an error.
///
/// # Safety
/// `psd` must point to a valid security descriptor.
unsafe fn summarize_dacl(psd: PSECURITY_DESCRIPTOR) -> io::Result<DaclSummary> {
    let mut present = BOOL(0);
    let mut defaulted = BOOL(0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    GetSecurityDescriptorDacl(psd, &mut present, &mut dacl, &mut defaulted).map_err(win_error)?;
    if !present.as_bool() || dacl.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "security descriptor has no DACL (everyone would have full access)",
        ));
    }
    let mut control = 0u16;
    let mut revision = 0u32;
    GetSecurityDescriptorControl(psd, &mut control, &mut revision).map_err(win_error)?;

    let mut aces = Vec::new();
    for index in 0..u32::from((*dacl).AceCount) {
        let mut ace: *mut c_void = std::ptr::null_mut();
        GetAce(dacl, index, &mut ace).map_err(win_error)?;
        let header = &*(ace as *const ACE_HEADER);
        // Allowed (0) and denied (1) ACEs share the ACCESS_ALLOWED_ACE layout.
        let (mask, sid) = if header.AceType <= 1 {
            let allowed = &*(ace as *const ACCESS_ALLOWED_ACE);
            let sid_ptr = PSID(std::ptr::addr_of!(allowed.SidStart) as *mut c_void);
            (allowed.Mask, sid_to_string(sid_ptr)?)
        } else {
            (0, String::new())
        };
        aces.push(AceSummary {
            ace_type: header.AceType,
            flags: header.AceFlags,
            mask,
            sid,
        });
    }
    Ok(DaclSummary {
        protected: control & SE_DACL_PROTECTED.0 != 0,
        aces,
    })
}

/// Queries owner and/or DACL of a kernel object handle.
fn query_handle_security(
    handle: HANDLE,
    info: OBJECT_SECURITY_INFORMATION,
) -> io::Result<(Option<String>, Option<DaclSummary>)> {
    let mut owner = PSID(std::ptr::null_mut());
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut psd = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
    let wants_owner = info.0 & OWNER_SECURITY_INFORMATION.0 != 0;
    let wants_dacl = info.0 & DACL_SECURITY_INFORMATION.0 != 0;
    // SAFETY: out-pointers are valid; the returned descriptor is LocalFree'd.
    unsafe {
        let status = GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            info,
            wants_owner.then_some(&mut owner as *mut PSID),
            None,
            wants_dacl.then_some(&mut dacl as *mut *mut ACL),
            None,
            Some(&mut psd as *mut PSECURITY_DESCRIPTOR),
        );
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status.0 as i32));
        }
        let result = (|| {
            let owner = if wants_owner {
                Some(sid_to_string(owner)?)
            } else {
                None
            };
            let dacl = if wants_dacl {
                Some(summarize_dacl(psd)?)
            } else {
                None
            };
            Ok((owner, dacl))
        })();
        let _ = LocalFree(Some(HLOCAL(psd.0)));
        result
    }
}

/// Self-relative security descriptor built from SDDL, freed on drop.
pub struct SecurityDescriptor {
    psd: PSECURITY_DESCRIPTOR,
    sddl: String,
}

// SAFETY: the descriptor is immutable after construction and only read by
// Win32 calls.
unsafe impl Send for SecurityDescriptor {}
// SAFETY: as above.
unsafe impl Sync for SecurityDescriptor {}

impl SecurityDescriptor {
    /// The agent pipe descriptor ([`policy::pipe_sddl`]) for this process.
    pub fn for_current_process() -> io::Result<Self> {
        let sid = current_process_user_sid()?;
        Self::from_sddl(&policy::pipe_sddl(Some(&sid))?)
    }

    pub fn from_sddl(sddl: &str) -> io::Result<Self> {
        let wide = to_wide(OsStr::new(sddl));
        let mut psd = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        // SAFETY: `wide` is NUL-terminated; `psd` receives a LocalAlloc'd
        // descriptor freed in Drop.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                SDDL_REVISION_1,
                &mut psd,
                None,
            )
            .map_err(win_error)?;
        }
        Ok(Self {
            psd,
            sddl: sddl.to_string(),
        })
    }

    pub fn sddl(&self) -> &str {
        &self.sddl
    }

    pub fn dacl(&self) -> io::Result<DaclSummary> {
        // SAFETY: `psd` is valid for the lifetime of `self`.
        unsafe { summarize_dacl(self.psd) }
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.psd.0)));
        }
    }
}

impl SecurityDescriptor {
    /// Raw pointer for Win32 calls; valid for the lifetime of `self`.
    pub fn as_raw(&self) -> PSECURITY_DESCRIPTOR {
        self.psd
    }

    /// Raw DACL pointer inside the descriptor; valid for the lifetime of
    /// `self`.
    pub fn raw_dacl(&self) -> io::Result<*mut ACL> {
        let mut present = BOOL(0);
        let mut defaulted = BOOL(0);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: `psd` is valid for the lifetime of `self`.
        unsafe {
            GetSecurityDescriptorDacl(self.psd, &mut present, &mut dacl, &mut defaulted)
                .map_err(win_error)?;
        }
        if !present.as_bool() || dacl.is_null() {
            return Err(io::Error::other("security descriptor has no DACL"));
        }
        Ok(dacl)
    }
}

/// Owner SID and DACL of a file or directory.
pub fn file_security(path: &Path) -> io::Result<(String, DaclSummary)> {
    let wide = to_wide(path.as_os_str());
    let mut owner = PSID(std::ptr::null_mut());
    let mut psd = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
    // SAFETY: out-pointers are valid; the returned descriptor is LocalFree'd.
    unsafe {
        let status = GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner as *mut PSID),
            None,
            None,
            None,
            &mut psd,
        );
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status.0 as i32));
        }
        let result = sid_to_string(owner).and_then(|owner| Ok((owner, summarize_dacl(psd)?)));
        let _ = LocalFree(Some(HLOCAL(psd.0)));
        result
    }
}

/// Replaces the DACL of a file or directory with `descriptor`'s DACL and
/// blocks inheritance from the parent.
pub fn set_protected_dacl(path: &Path, descriptor: &SecurityDescriptor) -> io::Result<()> {
    let wide = to_wide(path.as_os_str());
    let dacl = descriptor.raw_dacl()?;
    // SAFETY: `wide` is NUL-terminated and `dacl` lives as long as `descriptor`.
    let status = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl as *const ACL),
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status.0 as i32));
    }
    Ok(())
}

/// Owner SID of an open file or directory. The handle needs `READ_CONTROL`.
pub fn open_file_owner(file: &File) -> io::Result<String> {
    query_handle_security(HANDLE(file.as_raw_handle()), OWNER_SECURITY_INFORMATION)?
        .0
        .ok_or_else(|| io::Error::other("the file has no owner"))
}

/// [`set_protected_dacl`] on an open file or directory, so that the change
/// cannot land on something else that took over its path. Existing children
/// inherit the new entries as they do there. The handle needs `WRITE_DAC` and
/// `READ_CONTROL`.
pub fn set_open_file_protected_dacl(
    file: &File,
    descriptor: &SecurityDescriptor,
) -> io::Result<()> {
    let dacl = descriptor.raw_dacl()?;
    // SAFETY: the handle is open for as long as `file` is borrowed and `dacl`
    // lives as long as `descriptor`.
    let status = unsafe {
        SetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl as *const ACL),
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status.0 as i32));
    }
    Ok(())
}

fn create_pipe_instance(
    name: &OsStr,
    security: &SecurityDescriptor,
    first: bool,
) -> io::Result<NamedPipeServer> {
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.psd.0,
        bInheritHandle: BOOL(0),
    };
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true)
        .pipe_mode(PipeMode::Byte)
        .access_inbound(true)
        .access_outbound(true)
        .max_instances(MAX_PIPE_INSTANCES);
    // SAFETY: `attributes` and the descriptor it points to outlive the call;
    // the kernel copies the descriptor into the pipe object.
    unsafe {
        options.create_with_security_attributes_raw(
            name,
            (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
        )
    }
}

/// Accepts connections on the agent pipe. Always keeps one unconnected
/// instance alive, so the pipe name never disappears (which would let another
/// process create it).
pub struct NamedPipeListener {
    name: OsString,
    security: SecurityDescriptor,
    pending: NamedPipeServer,
}

impl NamedPipeListener {
    /// Creates the first pipe instance with `FILE_FLAG_FIRST_PIPE_INSTANCE`,
    /// so binding fails if any other process already owns the name, with
    /// [`io::ErrorKind::AddrInUse`].
    pub fn bind(name: &OsStr) -> io::Result<Self> {
        let security = SecurityDescriptor::for_current_process()?;
        let pending = create_pipe_instance(name, &security, true).map_err(|err| {
            let taken = [ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY]
                .iter()
                .any(|code| err.raw_os_error() == Some(code.0 as i32));
            io::Error::new(
                if taken {
                    io::ErrorKind::AddrInUse
                } else {
                    err.kind()
                },
                format!(
                    "failed to create pipe {} (already in use by another process?): {err}",
                    name.to_string_lossy()
                ),
            )
        })?;
        Ok(Self {
            name: name.to_os_string(),
            security,
            pending,
        })
    }

    /// DACL actually applied to the live pipe object.
    pub fn live_dacl(&self) -> io::Result<DaclSummary> {
        let handle = HANDLE(self.pending.as_raw_handle().cast());
        query_handle_security(handle, DACL_SECURITY_INFORMATION)?
            .1
            .ok_or_else(|| io::Error::other("no DACL returned"))
    }

    pub fn security(&self) -> &SecurityDescriptor {
        &self.security
    }
}

#[async_trait]
impl Listener for NamedPipeListener {
    type Connection = NamedPipeServerConnection;

    async fn accept(&mut self) -> io::Result<Self::Connection> {
        let connected = self.pending.connect().await;
        // Create the replacement before releasing the current instance.
        let replacement = create_pipe_instance(&self.name, &self.security, false)?;
        let instance = std::mem::replace(&mut self.pending, replacement);
        connected?;
        Ok(NamedPipeServerConnection { pipe: instance })
    }
}

pub struct NamedPipeServerConnection {
    pipe: NamedPipeServer,
}

impl ServerConnection for NamedPipeServerConnection {
    fn peer_credentials(&self) -> io::Result<PeerCredentials> {
        let handle = HANDLE(self.pipe.as_raw_handle().cast());
        query_pipe_client(handle).map(PeerCredentials::Windows)
    }
}

impl AsyncRead for NamedPipeServerConnection {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().pipe).poll_read(cx, buf)
    }
}

impl AsyncWrite for NamedPipeServerConnection {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().pipe).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().pipe).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().pipe).poll_shutdown(cx)
    }
}

/// Opens the pipe with least-privilege access ([`PIPE_CLIENT_ACCESS`]) and
/// identification-level impersonation only (the agent can inspect but never
/// act as the client). tokio's `ClientOptions` always requests
/// `GENERIC_WRITE`, which includes `FILE_CREATE_PIPE_INSTANCE` and is not
/// granted to Interactive Users by the DACL.
fn open_client(name: &OsStr) -> io::Result<NamedPipeClient> {
    let wide = to_wide(name);
    // SAFETY: `wide` is NUL-terminated; ownership of the returned overlapped
    // handle is transferred to NamedPipeClient.
    unsafe {
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            PIPE_CLIENT_ACCESS,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        )
        .map_err(win_error)?;
        NamedPipeClient::from_raw_handle(handle.0 as RawHandle)
    }
}

fn verify_pipe_server(client: &NamedPipeClient, options: &TransportOptions) -> io::Result<()> {
    let handle = HANDLE(client.as_raw_handle().cast());
    let owner = query_handle_security(handle, OWNER_SECURITY_INFORMATION)?
        .0
        .ok_or_else(|| io::Error::other("pipe owner not returned"))?;
    let current_user = current_process_user_sid()?;
    if policy::windows_server_owner_trusted(&owner, Some(&current_user), options.server_trust) {
        return Ok(());
    }
    let mut server_pid = 0u32;
    // SAFETY: valid client pipe handle.
    unsafe {
        let _ = GetNamedPipeServerProcessId(handle, &mut server_pid);
    }
    Err(EndpointProblem::Untrusted.into_error(format_args!(
        "refusing agent pipe owned by {owner} (server pid {server_pid}) under {:?}",
        options.server_trust
    )))
}

#[derive(Debug, Clone, Default)]
pub struct NamedPipeTransport {
    options: TransportOptions,
}

impl NamedPipeTransport {
    pub fn new(options: TransportOptions) -> Self {
        Self { options }
    }
}

#[async_trait]
impl Transport for NamedPipeTransport {
    type Listener = NamedPipeListener;
    type ClientStream = NamedPipeClient;

    fn bind(&self, endpoint: &Endpoint) -> io::Result<Self::Listener> {
        NamedPipeListener::bind(endpoint.as_os_str())
    }

    fn name_taken(&self, error: &io::Error) -> bool {
        error.kind() == io::ErrorKind::AddrInUse
    }

    async fn connect(&self, endpoint: &Endpoint) -> io::Result<Self::ClientStream> {
        let deadline = Instant::now() + PIPE_BUSY_RETRY_WINDOW;
        let client = loop {
            match open_client(endpoint.as_os_str()) {
                Ok(client) => break client,
                Err(err)
                    if err.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
                        && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(err) => return Err(err),
            }
        };
        verify_pipe_server(&client, &self.options)?;
        Ok(client)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::policy::{
        FILE_CREATE_PIPE_INSTANCE, PIPE_FULL_ACCESS, SID_BUILTIN_ADMINISTRATORS, SID_INTERACTIVE,
    };
    use crate::transport::ServerTrust;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use windows::Win32::Storage::FileSystem::{
        FILE_ALL_ACCESS, FILE_GENERIC_READ, FILE_WRITE_DATA,
    };

    #[test]
    fn policy_masks_match_win32_constants() {
        assert_eq!(PIPE_FULL_ACCESS, FILE_ALL_ACCESS.0);
        assert_eq!(PIPE_CLIENT_ACCESS, FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0);
    }

    fn expected_aces(process_sid: &str) -> Vec<(String, u32)> {
        let mut expected = vec![
            (SID_LOCAL_SYSTEM.to_string(), PIPE_FULL_ACCESS),
            (SID_BUILTIN_ADMINISTRATORS.to_string(), PIPE_FULL_ACCESS),
            (SID_INTERACTIVE.to_string(), PIPE_CLIENT_ACCESS),
        ];
        if process_sid != SID_LOCAL_SYSTEM {
            expected.push((process_sid.to_string(), PIPE_FULL_ACCESS));
        }
        expected
    }

    fn assert_agent_dacl(dacl: &DaclSummary, process_sid: &str) {
        assert!(dacl.protected, "DACL must be protected from inheritance");
        assert!(dacl.aces.iter().all(|a| a.ace_type == 0 && a.flags == 0));
        let actual: Vec<(String, u32)> =
            dacl.aces.iter().map(|a| (a.sid.clone(), a.mask)).collect();
        assert_eq!(actual, expected_aces(process_sid));
        let interactive = dacl.aces.iter().find(|a| a.sid == SID_INTERACTIVE).unwrap();
        assert_eq!(interactive.mask & FILE_CREATE_PIPE_INSTANCE, 0);
    }

    #[test]
    fn pipe_security_descriptor_has_the_expected_dacl() {
        let sid = current_process_user_sid().unwrap();
        let descriptor = SecurityDescriptor::for_current_process().unwrap();
        assert_agent_dacl(&descriptor.dacl().unwrap(), &sid);
    }

    #[tokio::test]
    async fn live_pipe_carries_the_dacl_and_rejects_duplicate_first_instance() {
        let endpoint = Endpoint::unique("dacl");
        let listener = NamedPipeListener::bind(endpoint.as_os_str()).unwrap();
        let sid = current_process_user_sid().unwrap();
        assert_agent_dacl(&listener.live_dacl().unwrap(), &sid);

        // Squatting guard: a second "first instance" must fail.
        let err = NamedPipeListener::bind(endpoint.as_os_str()).err().unwrap();
        assert!(NamedPipeTransport::default().name_taken(&err), "{err}");
    }

    #[tokio::test]
    async fn client_and_server_exchange_bytes_and_identify_the_peer() {
        let endpoint = Endpoint::unique("peer");
        let transport = NamedPipeTransport::new(TransportOptions {
            server_trust: ServerTrust::PrivilegedOrCurrentUser,
            unix_socket_group: None,
        });
        let mut listener = transport.bind(&endpoint).unwrap();
        let server = tokio::spawn(async move {
            let mut conn = listener.accept().await.unwrap();
            let mut buf = [0u8; 4];
            conn.read_exact(&mut buf).await.unwrap();
            let peer = conn.peer_credentials().unwrap();
            conn.write_all(b"pong").await.unwrap();
            (buf, peer)
        });

        let mut client = transport.connect(&endpoint).await.unwrap();
        client.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"pong");

        let (received, peer) = server.await.unwrap();
        assert_eq!(&received, b"ping");
        match peer {
            PeerCredentials::Windows(peer) => {
                assert_eq!(peer.pid, std::process::id());
                assert_eq!(peer.user_sid, current_process_user_sid().unwrap());
            }
            other => panic!("unexpected peer {other:?}"),
        }
    }

    #[tokio::test]
    async fn privileged_trust_refuses_a_user_owned_pipe_server() {
        let sid = current_process_user_sid().unwrap();
        if sid == SID_LOCAL_SYSTEM {
            return; // Running as SYSTEM: every pipe we create is trusted.
        }
        let endpoint = Endpoint::unique("squat");
        let mut listener = NamedPipeTransport::default().bind(&endpoint).unwrap();
        let _accept = tokio::spawn(async move {
            let _conn = listener.accept().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let err = NamedPipeTransport::new(TransportOptions::default())
            .connect(&endpoint)
            .await
            .unwrap_err();
        // An elevated test run creates Administrators-owned pipes, which are
        // legitimately trusted; only assert when the owner is our user.
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
        assert_eq!(
            EndpointProblem::from_error_text(&err.to_string()),
            Some(EndpointProblem::Untrusted)
        );
    }
}
