//! Waiting on a file descriptor in a way another thread can interrupt.
//!
//! The engine's I/O threads block with no timeout, so an idle tunnel doesn't
//! wake the CPU at all. What ends the wait early (stopping, a new socket) is
//! a byte written to a pipe that is polled along with the descriptor.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// A pipe to interrupt [`Waker::wait`] with.
pub struct Waker {
    rx: OwnedFd,
    tx: OwnedFd,
}

/// Why [`Waker::wait`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ready {
    /// The descriptor is readable (or has an error to report on read).
    Fd,
    /// [`Waker::wake`] was called.
    Woken,
}

impl Waker {
    pub fn new() -> io::Result<Self> {
        let mut fds = [0 as RawFd; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // Owned from here on, so an error below closes both.
        let (rx, tx) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&rx, &tx] {
            set_flags(fd.as_raw_fd())?;
        }
        Ok(Self { rx, tx })
    }

    /// Make the current or the next [`wait`](Self::wait) return [`Ready::Woken`].
    pub fn wake(&self) {
        // A full pipe already holds a wake-up; EAGAIN is fine.
        let _ = unsafe { libc::write(self.tx.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
    }

    /// Block until `fd` is readable or [`wake`](Self::wake) is called. A
    /// wake-up wins when both happened, and is consumed.
    pub fn wait(&self, fd: RawFd) -> io::Result<Ready> {
        let mut fds = [
            libc::pollfd {
                fd: self.rx.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        loop {
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if fds[0].revents != 0 {
                self.drain();
                return Ok(Ready::Woken);
            }
            if fds[1].revents != 0 {
                return Ok(Ready::Fd);
            }
        }
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        while unsafe { libc::read(self.rx.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
    }
}

/// Non-blocking, and not inherited by a child process.
fn set_flags(fd: RawFd) -> io::Result<()> {
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        if fl < 0 || libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd_fl = libc::fcntl(fd, libc::F_GETFD);
        if fd_fl < 0 || libc::fcntl(fd, libc::F_SETFD, fd_fl | libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Put `fd` in non-blocking mode.
pub(crate) fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        if fl < 0 || libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn wake_interrupts_and_is_consumed() {
        let w = Arc::new(Waker::new().unwrap());
        let other = Waker::new().unwrap(); // a descriptor that never becomes readable
        let w2 = w.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            w2.wake();
        });
        let start = Instant::now();
        assert_eq!(w.wait(other.rx.as_raw_fd()).unwrap(), Ready::Woken);
        assert!(start.elapsed() >= Duration::from_millis(40));
        t.join().unwrap();

        // Several wake-ups before a wait are one; then the fd is seen.
        w.wake();
        w.wake();
        other.wake();
        assert_eq!(w.wait(other.rx.as_raw_fd()).unwrap(), Ready::Woken);
        assert_eq!(w.wait(other.rx.as_raw_fd()).unwrap(), Ready::Fd);
    }
}
