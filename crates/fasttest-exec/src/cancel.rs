//! Cooperative cancellation token with a pollable wakeup fd.
//!
//! `cancel()` sets the atomic flag *and* writes a byte to the self-pipe,
//! so a supervisor blocked in `poll` on the pidfd wakes immediately
//! (ADR-003: a plain `AtomicBool` cannot wake `poll`).

use std::io::{PipeReader, PipeWriter};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

struct Inner {
    fired: AtomicBool,
    reader: PipeReader,
    writer: Mutex<PipeWriter>,
}

/// Cloneable cancellation handle. `cancel` is idempotent and safe to
/// call from any thread.
#[derive(Clone)]
pub struct CancelToken {
    inner: Arc<Inner>,
}

impl CancelToken {
    pub fn new() -> Self {
        // `std::io::pipe` is infallible in practice short of fd
        // exhaustion; if it fails, fall back to a never-readable fd
        // pair is not possible without unsafe, so retry by leaking
        // nothing: panic is the only honest option here, and fd
        // exhaustion at token creation is an environment failure.
        let (reader, writer) = match std::io::pipe() {
            Ok(pair) => pair,
            Err(e) => panic!("cancel self-pipe: {e}"),
        };
        Self {
            inner: Arc::new(Inner {
                fired: AtomicBool::new(false),
                reader,
                writer: Mutex::new(writer),
            }),
        }
    }

    pub fn cancel(&self) {
        if !self.inner.fired.swap(true, Ordering::SeqCst) {
            use std::io::Write;
            let mut w = match self.inner.writer.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            let _ = w.write_all(b"x");
            let _ = w.flush();
        }
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.inner.fired.load(Ordering::SeqCst)
    }

    /// Read end of the self-pipe, for inclusion in the supervisor poll.
    pub(crate) fn read_fd(&self) -> BorrowedFd<'_> {
        self.inner.reader.as_fd()
    }

    /// Drain wakeup bytes (call after `poll` reports readable).
    /// Exactly one read: the fd stays blocking, so a second read could
    /// stall; any leftover byte simply re-wakes the next poll.
    pub(crate) fn drain(&self) {
        use std::io::Read;
        let mut buf = [0u8; 64];
        let _ = (&self.inner.reader).read(&mut buf);
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_sets_flag_and_is_idempotent() {
        let t = CancelToken::new();
        assert!(!t.is_cancelled());
        t.cancel();
        t.cancel();
        assert!(t.is_cancelled());
        let clone = t.clone();
        assert!(clone.is_cancelled());
    }
}
