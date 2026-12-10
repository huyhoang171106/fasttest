//! Orphan sweep (ADR-004 item 6, T7/T8).
//!
//! The supervisor marks itself a child subreaper, so descendants that
//! outlive the run child reparent to it. Candidates are its direct
//! children found via `/proc`. Every kill is PID-reuse safe: open the
//! pidfd *first* (pinning the process), then require `/proc/<pid>/stat`
//! to show the recorded starttime and `ppid == getpid()`, then signal
//! through the pidfd. Without pidfd there is no sweep at all — numeric
//! pids are never signalled blind.
//!
//! Non-Linux platforms have neither subreaper nor `/proc` here and
//! report `OrphanStatus::Unknown` (ADR-019).

use std::collections::HashSet;

#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;

use crate::outcome::OrphanStatus;

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub starttime: u64,
    pub state: char,
}

/// Parse `/proc/<pid>/stat`. `comm` may contain spaces and parens, so
/// fields after it are taken relative to the last `)`: state is field
/// 3 overall, ppid field 4, starttime field 22.
#[cfg(target_os = "linux")]
pub(crate) fn parse_proc_stat(text: &str) -> Option<ProcInfo> {
    let close = text.rfind(')')?;
    let mut head = text[..close].splitn(2, ' ');
    let pid: u32 = head.next()?.parse().ok()?;
    let mut rest = text[close + 2..].split_whitespace();
    let state = rest.next()?.chars().next()?;
    let ppid: u32 = rest.next()?.parse().ok()?;
    // rest[0]=state(3), rest[1]=ppid(4), ..., starttime(22) = rest[19].
    let starttime: u64 = rest.nth(17)?.parse().ok()?;
    Some(ProcInfo {
        pid,
        ppid,
        starttime,
        state,
    })
}

#[cfg(target_os = "linux")]
fn read_proc(pid: u32) -> Option<ProcInfo> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_proc_stat(&text)
}

#[cfg(target_os = "linux")]
fn is_alive(state: char) -> bool {
    // Z (zombie) and X (dead) execute nothing and must never be counted
    // or signalled as live orphans.
    !matches!(state, 'Z' | 'X' | 'x')
}

/// Direct, live children of `ppid` (excluding `exclude_pid` and
/// ourselves). `None` when `/proc` is unavailable.
#[cfg(target_os = "linux")]
pub(crate) fn collect_candidates(ppid: u32, exclude_pid: u32) -> Option<Vec<ProcInfo>> {
    let rd = std::fs::read_dir("/proc").ok()?;
    let me = std::process::id();
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if pid == exclude_pid || pid == me {
            continue;
        }
        if let Some(info) = read_proc(pid)
            && info.ppid == ppid
            && is_alive(info.state)
        {
            out.push(info);
        }
    }
    Some(out)
}

/// T8 identity check: the pidfd (opened by the caller *before* this
/// check) pins the process; require the recorded starttime and an
/// unchanged parent. Returns false on any doubt — callers must not
/// signal on false.
#[cfg(target_os = "linux")]
pub(crate) fn verify_candidate(
    pidfd: &OwnedFd,
    pid: u32,
    expected_starttime: u64,
    expected_ppid: u32,
) -> bool {
    let _ = pidfd;
    match read_proc(pid) {
        Some(now) => {
            now.starttime == expected_starttime && now.ppid == expected_ppid && is_alive(now.state)
        }
        None => false,
    }
}

/// Reap any zombie children (nobody else waits for reparentees).
#[cfg(target_os = "linux")]
fn reap_zombies() {
    while let Ok(Some(_)) = rustix::process::wait(rustix::process::WaitOptions::NOHANG) {}
}

#[cfg(target_os = "linux")]
fn sweep_round(cands: &[ProcInfo], my_pid: u32) -> Result<(), ()> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

    // Open every pidfd first; a failure to pin means no signal is sent
    // to that candidate (and if pidfd is unavailable entirely the
    // caller degrades to Unknown).
    let mut pinned: Vec<(ProcInfo, OwnedFd)> = Vec::new();
    for c in cands {
        let Some(pid) = Pid::from_raw(c.pid as i32) else {
            continue;
        };
        match pidfd_open(pid, PidfdFlags::empty()) {
            Ok(fd) => pinned.push((*c, fd)),
            Err(rustix::io::Errno::SRCH) => continue,
            Err(_) => return Err(()),
        }
    }
    for stage in [Signal::TERM, Signal::KILL] {
        let mut any = false;
        for (c, fd) in &pinned {
            if verify_candidate(fd, c.pid, c.starttime, my_pid) {
                let _ = pidfd_send_signal(fd, stage);
                any = true;
            }
        }
        if !any {
            break;
        }
        // Brief grace for the stage to take effect before escalating.
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 250_000_000,
        };
        let mut fds: Vec<PollFd<'_>> = pinned
            .iter()
            .map(|(_, fd)| PollFd::new(fd, PollFlags::IN))
            .collect();
        let _ = poll(&mut fds, Some(&timeout));
        reap_zombies();
    }
    Ok(())
}

/// Sweep live reparentees of the supervisor until none remain (bounded
/// rounds; each round rescans so grandchildren reparented by a killed
/// daemon are found next round). Returns `(status, killed, remaining)`.
pub(crate) fn sweep_orphans(child_pid: u32) -> (OrphanStatus, u32, u32) {
    #[cfg(target_os = "linux")]
    {
        let my_pid = std::process::id();
        let mut ever: HashSet<u32> = HashSet::new();
        for _round in 0..16 {
            let Some(cands) = collect_candidates(my_pid, child_pid) else {
                return (OrphanStatus::Unknown, 0, 0);
            };
            if cands.is_empty() {
                break;
            }
            ever.extend(cands.iter().map(|c| c.pid));
            if sweep_round(&cands, my_pid).is_err() {
                // pidfd unavailable: no sweep (T8), count only.
                let remaining = collect_candidates(my_pid, child_pid).map_or(0, |v| v.len() as u32);
                return (OrphanStatus::Unknown, 0, remaining);
            }
        }
        reap_zombies();
        let remaining = match collect_candidates(my_pid, child_pid) {
            Some(v) => v,
            None => return (OrphanStatus::Unknown, 0, 0),
        };
        let alive: HashSet<u32> = remaining.iter().map(|c| c.pid).collect();
        let killed = ever.difference(&alive).count() as u32;
        (OrphanStatus::Swept, killed, remaining.len() as u32)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = child_pid;
        (OrphanStatus::Unknown, 0, 0)
    }
}

/// Zombie direct children of `ppid` (excluding `exclude_pid`):
/// reparentees that already died — under cgroup isolation these
/// are members systemd killed during scope teardown, before any
/// post-exit `cgroup.procs` read could see them alive. Linux only;
/// empty elsewhere/unavailable.
#[cfg(target_os = "linux")]
pub(crate) fn zombie_children(ppid: u32, exclude_pid: u32) -> Vec<u32> {
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let me = std::process::id();
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if pid == exclude_pid || pid == me {
            continue;
        }
        if let Some(info) = read_proc(pid)
            && info.ppid == ppid
            && !is_alive(info.state)
        {
            out.push(pid);
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn zombie_children(_ppid: u32, _exclude_pid: u32) -> Vec<u32> {
    Vec::new()
}

/// Count-only after a clean exit (ADR-004 item 6).
pub(crate) fn count_orphans(child_pid: u32) -> (OrphanStatus, u32) {
    #[cfg(target_os = "linux")]
    {
        let my_pid = std::process::id();
        match collect_candidates(my_pid, child_pid) {
            Some(v) => (OrphanStatus::Counted, v.len() as u32),
            None => (OrphanStatus::Unknown, 0),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = child_pid;
        (OrphanStatus::Unknown, 0)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn parse_stat_handles_spaces_and_parens_in_comm() {
        // pid (comm with ) paren) state ppid ... starttime at field 22.
        let mut fields = vec!["99".to_string()];
        let rest: Vec<String> = (0..20)
            .map(|i| match i {
                0 => "S".to_string(),
                1 => "42".to_string(),
                19 => "123456".to_string(),
                _ => "0".to_string(),
            })
            .collect();
        fields.push("(weird ) comm)".to_string());
        fields.extend(rest);
        let line = fields.join(" ");
        let info = parse_proc_stat(&line);
        let info = match info {
            Some(i) => i,
            None => panic!("parse failed: {line}"),
        };
        assert_eq!(info.pid, 99);
        assert_eq!(info.ppid, 42);
        assert_eq!(info.starttime, 123456);
        assert_eq!(info.state, 'S');
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn verify_candidate_rejects_recycled_pid() {
        // VAL-EXEC-007: a candidate whose recorded starttime no longer
        // matches (pid recycled) must verify false and never be
        // signalled; a genuine child verifies true.
        use rustix::process::{Pid, PidfdFlags, pidfd_open};

        let mut child = match std::process::Command::new("sleep")
            .arg("30")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => panic!("spawn sleep: {e}"),
        };
        let pid = child.id();
        let info = match read_proc(pid) {
            Some(i) => i,
            None => panic!("no /proc for spawned child"),
        };
        let rpid = match Pid::from_raw(pid as i32) {
            Some(p) => p,
            None => panic!("bad pid"),
        };
        let pidfd = match pidfd_open(rpid, PidfdFlags::empty()) {
            Ok(f) => f,
            Err(e) => panic!("pidfd_open: {e}"),
        };
        let me = std::process::id();
        assert!(verify_candidate(&pidfd, pid, info.starttime, me));
        // Recycled-pid simulation: same pid, wrong starttime.
        assert!(!verify_candidate(&pidfd, pid, info.starttime + 1, me));
        // Wrong parent simulation.
        assert!(!verify_candidate(&pidfd, pid, info.starttime, me + 1));
        let _ = child.kill();
        let _ = child.wait();
    }
}
