#![expect(
    unsafe_code,
    reason = "the inherited control socket arrives as a raw fd; checking its peer, adopting and reading it takes getppid/geteuid, fcntl, from_raw_fd, getsockopt and recv, each block documented"
)]

use super::*;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixDatagram;
use std::time::Duration;

pub(super) struct Channel {
    #[cfg(not(test))]
    socket: UnixDatagram,
    #[cfg(test)]
    socket: tests::CountedSocket,
    protocol: Protocol,
    armed: bool,
    failed: bool,
}

impl Channel {
    pub(super) fn open(fd: i32, token: String, storm: bool) -> io::Result<Self> {
        // SAFETY: these process identity queries have no pointer arguments.
        Self::with_peer(fd, token, storm, unsafe { libc::getppid() }, unsafe {
            libc::geteuid()
        })
    }

    // Re-checks the fd and token although `Config` validated them: defence in
    // depth at the fd boundary (see the exception on `Config`).
    fn with_peer(
        fd: i32,
        token: String,
        storm: bool,
        pid: libc::pid_t,
        uid: libc::uid_t,
    ) -> io::Result<Self> {
        if fd < 3 || !valid_token(&token) {
            return Err(invalid("invalid descriptor/token"));
        }
        // Check open before taking ownership. The caller relinquishes this FD;
        // there must be no concurrent close/reuse by another owner.
        // SAFETY: F_GETFD takes no pointer and fails cleanly on a closed fd.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CLI explicitly transfers this open, non-stdio descriptor.
        let socket = unsafe { UnixDatagram::from_raw_fd(fd) };
        /// # Safety
        /// Every bit pattern of the type is a valid value, so getsockopt may
        /// fill it with whatever the kernel writes.
        unsafe trait PlainOption: Copy {}
        // SAFETY: integers have no invalid bit patterns.
        unsafe impl PlainOption for i32 {}
        // SAFETY: ucred is three integers with no padding.
        unsafe impl PlainOption for libc::ucred {}
        fn option<T: PlainOption>(fd: i32, name: i32, mut value: T) -> io::Result<T> {
            let mut size = std::mem::size_of::<T>() as libc::socklen_t;
            // SAFETY: value/size are valid writable buffers of the declared size.
            let result = unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    name,
                    (&mut value as *mut T).cast(),
                    &mut size,
                )
            };
            if result < 0 {
                return Err(io::Error::last_os_error());
            }
            if size as usize != std::mem::size_of::<T>() {
                return Err(invalid("socket option size"));
            }
            Ok(value)
        }
        if option(fd, libc::SO_DOMAIN, 0i32)? != libc::AF_UNIX
            || option(fd, libc::SO_TYPE, 0i32)? != libc::SOCK_DGRAM
        {
            return Err(invalid("requires AF_UNIX SOCK_DGRAM"));
        }
        socket.peer_addr()?;
        let peer = option(
            fd,
            libc::SO_PEERCRED,
            libc::ucred {
                pid: 0,
                uid: 0,
                gid: 0,
            },
        )?;
        if peer.pid != pid || peer.uid != uid {
            return Err(invalid("peer PID/UID mismatch"));
        }
        // SAFETY: F_SETFD takes no pointer; `socket` owns the open fd.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        socket.set_nonblocking(true)?;
        Ok(Self {
            #[cfg(not(test))]
            socket,
            #[cfg(test)]
            socket: tests::CountedSocket::new(socket),
            protocol: Protocol::new(token, storm),
            armed: false,
            failed: false,
        })
    }

    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        if self.failed {
            return Err(invalid("channel previously failed"));
        }
        match self.socket.send(frame) {
            Ok(count) if count == frame.len() => Ok(()),
            Ok(_) => {
                self.failed = true;
                Err(invalid("short datagram send"))
            }
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    fn receive(&self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        // MSG_TRUNC returns the complete datagram length even if the fixed
        // receive buffer is too small; a matching truncated prefix cannot pass.
        // SAFETY: the kernel writes at most `buffer.len()` bytes into `buffer`.
        let count = unsafe {
            libc::recv(
                self.socket.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_DONTWAIT | libc::MSG_TRUNC,
            )
        };
        if count >= 0 {
            return Ok(Some(count as usize));
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(error)
        }
    }

    fn no_control(&mut self) -> io::Result<()> {
        if self.failed {
            return Err(invalid("channel previously failed"));
        }
        // Any pending input, including zero-length/oversized input, is invalid.
        match self.receive(&mut [0u8; 1]) {
            Ok(None) => Ok(()),
            Ok(Some(_)) => {
                self.failed = true;
                Err(invalid("unexpected/duplicate control input"))
            }
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    pub(super) async fn start(&mut self, addresses: &[SocketAddr]) -> io::Result<()> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(2000);
        let ready = self.protocol.ready(
            addresses,
            std::process::id(),
            crate::latency_probe::monotonic_ns(),
        )?;
        self.send(&ready)?;
        let mut expected = b"ARMED\n".to_vec();
        expected.extend_from_slice(&ready);
        // On the heap: a 16 KiB array held across the await below would make
        // this future, and every future that awaits it, 16 KiB larger.
        let mut buffer = vec![0u8; MAX_ACK];
        loop {
            if tokio::time::Instant::now() >= deadline {
                self.failed = true;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "receiver diagnostic: ACK timeout",
                ));
            }
            if let Some(count) = self.receive(&mut buffer)? {
                if count != expected.len() || count > buffer.len() || buffer[..count] != expected {
                    self.failed = true;
                    return Err(invalid("nonidentical/truncated ACK"));
                }
                self.no_control()?;
                // Recheck after input validation; never accept a late ACK.
                if tokio::time::Instant::now() >= deadline {
                    self.failed = true;
                    return Err(invalid("ACK deadline exceeded"));
                }
                self.armed = true;
                return Ok(());
            }
            tokio::time::sleep_until(
                (tokio::time::Instant::now() + Duration::from_millis(1)).min(deadline),
            )
            .await;
        }
    }

    pub(super) fn boundary<T>(&mut self, name: &str, change: impl FnOnce() -> T) -> io::Result<T> {
        if !self.armed {
            return Err(invalid("boundary before ACK"));
        }
        self.no_control()?;
        let before = crate::latency_probe::monotonic_ns();
        let result = change();
        let after = crate::latency_probe::monotonic_ns();
        let frame = self.protocol.phase(name, before, after)?;
        self.send(&frame)?;
        Ok(result)
    }

    pub(super) fn end(&mut self) -> io::Result<()> {
        if !self.armed {
            return Err(invalid("END before ACK"));
        }
        self.no_control()?;
        let frame = self.protocol.end(crate::latency_probe::monotonic_ns())?;
        self.send(&frame)
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
