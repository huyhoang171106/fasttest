//! Supervisor signal self-pipe (ADR-003/004): SIGINT/SIGTERM delivered
//! to the supervisor process wake the same `poll` that waits on the
//! child's pidfd. `signal-hook`'s pipe registration performs the
//! wakeup write from the handler; we own the read end and an explicit
//! `unregister` on drop restores prior behaviour as far as the library
//! allows (the default handler is not restored by signal-hook).

use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixDatagram;

use signal_hook::SigId;
use signal_hook::low_level::pipe::register;

pub(crate) struct SignalSource {
    read: UnixDatagram,
    ids: Vec<SigId>,
}

impl SignalSource {
    pub(crate) fn install() -> io::Result<Self> {
        // Datagram socketpair: signal-hook's zero-length `send` wakeup
        // surfaces as a readable empty datagram on the read end.
        let (read, write) = UnixDatagram::pair()?;
        read.set_nonblocking(true)?;
        let mut ids = Vec::with_capacity(2);
        for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            let w = write.try_clone()?;
            match register(sig, w) {
                Ok(id) => ids.push(id),
                Err(e) => {
                    for id in ids {
                        signal_hook::low_level::unregister(id);
                    }
                    return Err(e);
                }
            }
        }
        let src = Self { read, ids };
        // `register` probes each write fd with a zero-length send to
        // test WakeMethod support; on a datagram socket that probe
        // lands as a readable empty datagram here. Drain those
        // registration probes so they are not mistaken for signals.
        src.drain();
        Ok(src)
    }

    pub(crate) fn read_fd(&self) -> BorrowedFd<'_> {
        self.read.as_fd()
    }

    /// Number of wakeups drained (one datagram each, possibly
    /// coalesced by the kernel under signal bursts).
    pub(crate) fn drain(&self) -> u32 {
        let mut buf = [0u8; 64];
        let mut n = 0u32;
        while self.read.recv(&mut buf).is_ok() {
            n += 1;
        }
        n
    }
}

impl Drop for SignalSource {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[cfg(target_os = "linux")]
    #[test]
    fn sigint_wakes_self_pipe() {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        use rustix::process::{Signal, getpid, kill_process};

        let src = match SignalSource::install() {
            Ok(s) => s,
            Err(e) => panic!("install: {e}"),
        };
        let th = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            let _ = kill_process(getpid(), Signal::INT);
        });
        let fd = src.read_fd();
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        let timeout = Timespec {
            tv_sec: 3,
            tv_nsec: 0,
        };
        let n = match poll(&mut fds, Some(&timeout)) {
            Ok(n) => n,
            Err(e) => panic!("poll: {e}"),
        };
        let joined = th.join();
        assert!(joined.is_ok());
        assert!(n >= 1, "self-pipe did not wake on SIGINT");
        assert!(src.drain() >= 1);
    }
}
