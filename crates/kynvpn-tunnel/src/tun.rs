//! A TUN device over a file descriptor someone else opened.

use crate::TunDevice;
use crate::wake::{Ready, Waker, set_nonblocking};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

/// A TUN device over an fd the platform handed us: Android's
/// `ParcelFileDescriptor.detachFd()` from `VpnService.Builder.establish()`,
/// or an iOS utun fd.
pub struct FdTun {
    fd: OwnedFd,
    /// utun (macOS, iOS) prefixes each packet with a 4-byte address family.
    af_header: bool,
    waker: Waker,
}

impl FdTun {
    /// A plain TUN fd (Linux, Android): packets with no header.
    pub fn new(fd: OwnedFd) -> io::Result<Self> {
        Self::make(fd, false)
    }

    /// A utun fd (Darwin): each packet starts with a big-endian
    /// `AF_INET`/`AF_INET6`.
    pub fn with_af_header(fd: OwnedFd) -> io::Result<Self> {
        Self::make(fd, true)
    }

    fn make(fd: OwnedFd, af_header: bool) -> io::Result<Self> {
        // Reads come after poll() says there is a packet, but another reader
        // or a spurious wake-up must not leave us stuck in read().
        set_nonblocking(fd.as_raw_fd())?;
        Ok(Self {
            fd,
            af_header,
            waker: Waker::new()?,
        })
    }
}

impl TunDevice for FdTun {
    fn read(&self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        if self.waker.wait(self.fd.as_raw_fd())? == Ready::Woken {
            return Ok(None);
        }
        let n = if self.af_header {
            let mut hdr = [0u8; 4];
            let mut iov = [
                libc::iovec {
                    iov_base: hdr.as_mut_ptr().cast(),
                    iov_len: 4,
                },
                libc::iovec {
                    iov_base: buf.as_mut_ptr().cast(),
                    iov_len: buf.len(),
                },
            ];
            let n = unsafe { libc::readv(self.fd.as_raw_fd(), iov.as_mut_ptr(), 2) };
            if n >= 0 { (n - 4).max(0) } else { n }
        } else {
            unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) }
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            return match e.kind() {
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(Some(0)),
                _ => Err(e),
            };
        }
        if n == 0 && !self.af_header {
            // A TUN device never reads as empty: the other end is gone.
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(Some(n as usize))
    }

    fn write(&self, packet: &[u8]) -> io::Result<()> {
        let n = if self.af_header {
            let af: u32 = match packet.first().map(|b| b >> 4) {
                Some(6) => libc::AF_INET6 as u32,
                _ => libc::AF_INET as u32,
            };
            let hdr = af.to_be_bytes();
            let iov = [
                libc::iovec {
                    iov_base: hdr.as_ptr() as *mut _,
                    iov_len: 4,
                },
                libc::iovec {
                    iov_base: packet.as_ptr() as *mut _,
                    iov_len: packet.len(),
                },
            ];
            unsafe { libc::writev(self.fd.as_raw_fd(), iov.as_ptr(), 2) }
        } else {
            unsafe { libc::write(self.fd.as_raw_fd(), packet.as_ptr().cast(), packet.len()) }
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            return match e.kind() {
                // The device's queue is full, or it refused this one packet
                // (ENOBUFS, EINVAL for a malformed one): drop it, as a
                // network would, rather than take the tunnel down.
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(()),
                _ if matches!(e.raw_os_error(), Some(libc::ENOBUFS | libc::EINVAL)) => Ok(()),
                _ => Err(e),
            };
        }
        Ok(())
    }

    fn wake(&self) {
        self.waker.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    /// A datagram socket pair stands in for the device: one packet per read.
    fn pair() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_DGRAM, 0, fds.as_mut_ptr()) },
            0
        );
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    fn send(fd: &OwnedFd, data: &[u8]) {
        let n = unsafe { libc::write(fd.as_raw_fd(), data.as_ptr().cast(), data.len()) };
        assert_eq!(n, data.len() as isize);
    }

    fn recv(fd: &OwnedFd) -> Vec<u8> {
        let mut buf = [0u8; 256];
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        buf[..n as usize].to_vec()
    }

    #[test]
    fn plain_packets_and_wake() {
        let (ours, theirs) = pair();
        let tun = FdTun::new(ours).unwrap();
        send(&theirs, &[0x45, 1, 2, 3]);
        let mut buf = [0u8; 64];
        assert_eq!(tun.read(&mut buf).unwrap(), Some(4));
        assert_eq!(&buf[..4], &[0x45, 1, 2, 3]);
        tun.write(&[0x60, 9]).unwrap();
        assert_eq!(recv(&theirs), [0x60, 9]);
        tun.wake();
        assert_eq!(tun.read(&mut buf).unwrap(), None);
    }

    #[test]
    fn utun_header_is_added_and_stripped() {
        let (ours, theirs) = pair();
        let tun = FdTun::with_af_header(ours).unwrap();
        let mut framed = (libc::AF_INET as u32).to_be_bytes().to_vec();
        framed.extend([0x45, 7, 7]);
        send(&theirs, &framed);
        let mut buf = [0u8; 64];
        assert_eq!(tun.read(&mut buf).unwrap(), Some(3));
        assert_eq!(&buf[..3], &[0x45, 7, 7]);

        tun.write(&[0x60, 1]).unwrap();
        let mut want = (libc::AF_INET6 as u32).to_be_bytes().to_vec();
        want.extend([0x60, 1]);
        assert_eq!(recv(&theirs), want);
    }
}
