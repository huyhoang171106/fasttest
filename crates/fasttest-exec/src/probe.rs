//! ADR-003 rustix gate probe (P0 task 1, VAL-EXEC-001).
//!
//! Every rustix wrapper the supervisor actually uses is exercised here
//! against a real child process on the pinned rustix version (1.1.6,
//! see Cargo.toml): `kill_process_group`, `pidfd_open`,
//! `pidfd_send_signal`, `set_child_subreaper`, parent-death signal and
//! `statvfs`. There is deliberately no file-size-limit probe: that
//! rlimit is not used (R4-C4, ADR-003/004 item 10). If any wrapper were missing
//! or failing, the ADR-003 fallback (amendment + audited `sys.rs`)
//! triggers instead of silently assuming the API.
//!
//! `unsafe_code = "forbid"` holds in this crate; the probe uses only
//! safe wrappers (`Pid::from_child`, `CommandExt::process_group`) and
//! never the unsafe spawn hook.

#[cfg(unix)]
mod unix {
    use std::fmt::Debug;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Command;

    fn must<T, E: Debug>(r: Result<T, E>, what: &str) -> T {
        match r {
            Ok(v) => v,
            Err(e) => panic!("{what}: {e:?}"),
        }
    }

    fn spawn_sleep() -> std::process::Child {
        must(
            Command::new("sleep")
                .arg("30")
                .process_group(0)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn(),
            "spawn sleep",
        )
    }

    #[test]
    fn probe_kill_process_group() {
        let mut child = spawn_sleep();
        let pid = rustix::process::Pid::from_child(&child);
        must(
            rustix::process::kill_process_group(pid, rustix::process::Signal::TERM),
            "kill_process_group",
        );
        let status = must(child.wait(), "wait");
        assert_eq!(status.signal(), Some(15));
    }

    #[test]
    fn probe_statvfs_free_space() {
        let st = must(rustix::fs::statvfs("."), "statvfs(.)");
        let frsize = if st.f_frsize == 0 {
            st.f_bsize
        } else {
            st.f_frsize
        };
        let free = st.f_bavail.saturating_mul(frsize);
        assert!(free > 0, "statvfs reports no free space");
        let root = must(rustix::fs::statvfs("/"), "statvfs(/)");
        assert!(root.f_bavail > 0 || root.f_bfree > 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_pidfd_open_poll_send_signal() {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        use rustix::process::{PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

        let mut child = spawn_sleep();
        let pid = rustix::process::Pid::from_child(&child);
        let pidfd = must(pidfd_open(pid, PidfdFlags::empty()), "pidfd_open");

        // Not readable while the child lives (0 ms timeout).
        let zero = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut fds = [PollFd::new(&pidfd, PollFlags::IN)];
        let n = must(poll(&mut fds, Some(&zero)), "poll before kill");
        assert_eq!(n, 0, "pidfd readable before exit");

        must(pidfd_send_signal(&pidfd, Signal::KILL), "pidfd_send_signal");
        let two_secs = Timespec {
            tv_sec: 2,
            tv_nsec: 0,
        };
        let mut fds = [PollFd::new(&pidfd, PollFlags::IN)];
        let n = must(poll(&mut fds, Some(&two_secs)), "poll after kill");
        assert!(n >= 1, "pidfd not readable after exit");
        assert!(
            fds[0].revents().contains(PollFlags::IN),
            "pidfd revents {:?}",
            fds[0].revents()
        );
        let status = must(child.wait(), "wait");
        assert_eq!(status.signal(), Some(9));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_set_child_subreaper() {
        // rustix forwards the pid as prctl arg2: Some(own pid) sets the
        // attribute on the calling process, None clears it.
        must(
            rustix::process::set_child_subreaper(Some(rustix::process::getpid())),
            "set_child_subreaper",
        );
        // The getter returns the raw boolean as a Pid (Some(Pid(1)) ==
        // set, None == clear); the attribute is what matters.
        let who = must(rustix::process::child_subreaper(), "child_subreaper");
        assert!(
            who.is_some(),
            "subreaper bit not set on calling process (got {who:?})"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_set_parent_process_death_signal() {
        // Arm and immediately clear: this proves the wrapper runs without
        // leaving the test process armed (its parent is the test runner,
        // which must not be able to SIGTERM it by exiting).
        let ppid_before = rustix::process::getppid();
        must(
            rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::TERM)),
            "set parent death signal",
        );
        must(
            rustix::process::set_parent_process_death_signal(None),
            "clear parent death signal",
        );
        assert_eq!(rustix::process::getppid(), ppid_before);
    }
}
