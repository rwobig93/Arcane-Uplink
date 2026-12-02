//! `NETLINK_KOBJECT_UEVENT` socket subscribed to the kernel's multicast
//! group, read through tokio.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use tokio::io::unix::AsyncFd;

use super::uevent::Uevent;

/// Multicast group the kernel publishes uevents on. Group 2 carries udev's
/// re-broadcast, which is not needed here.
const KERNEL_GROUP: u32 = 1;

/// Uevents are at most a few KiB (the kernel caps the environment).
const RECV_BUFFER: usize = 16 * 1024;

pub struct UeventSocket {
    fd: AsyncFd<OwnedFd>,
}

impl UeventSocket {
    /// Must be called inside a tokio runtime.
    pub fn open() -> io::Result<Self> {
        // SAFETY: plain socket(2); ownership is taken immediately below.
        let raw = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                libc::NETLINK_KOBJECT_UEVENT,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a valid descriptor that nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };

        // SAFETY: sockaddr_nl is plain data; all-zero is a valid value.
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        addr.nl_groups = KERNEL_GROUP;
        // SAFETY: valid fd; `addr` outlives the call and the length matches.
        let bound = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&addr as *const libc::sockaddr_nl).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if bound != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is an `OwnedFd` moved into the registration, so it stays
        // open and unshared for as long as the `AsyncFd` holds it.
        let fd = unsafe { AsyncFd::register(fd) }?;
        Ok(Self { fd })
    }

    /// Waits for the next datagram. `Ok(None)` for one that is not a
    /// kernel-originated uevent. An `ENOBUFS` error means the receive queue
    /// overflowed and events were lost; the socket stays usable.
    pub async fn recv(&self) -> io::Result<Option<Uevent>> {
        let mut buf = vec![0u8; RECV_BUFFER];
        loop {
            let mut guard = self.fd.readable().await?;
            match guard.try_io(|inner| recv_from(inner.as_raw_fd(), &mut buf)) {
                Ok(result) => {
                    let (len, sender_pid) = result?;
                    // Userspace processes can also write to the group; only
                    // the kernel (portid 0) is trusted.
                    if sender_pid != 0 {
                        return Ok(None);
                    }
                    return Ok(Uevent::parse(&buf[..len]));
                }
                Err(_would_block) => continue,
            }
        }
    }
}

fn recv_from(fd: i32, buf: &mut [u8]) -> io::Result<(usize, u32)> {
    // SAFETY: sockaddr_nl is plain data; all-zero is a valid value.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    let mut addr_len = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
    // SAFETY: `buf` and `addr` are valid for the lengths passed.
    let n = unsafe {
        libc::recvfrom(
            fd,
            buf.as_mut_ptr().cast(),
            buf.len(),
            0,
            (&mut addr as *mut libc::sockaddr_nl).cast(),
            &mut addr_len,
        )
    };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok((n as usize, addr.nl_pid))
    }
}
