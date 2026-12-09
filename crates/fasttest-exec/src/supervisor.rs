//! The supervised exec engine (ADR-004): spawn in its own process
//! group with `/dev/null` stdin and file-backed 0600 streams, wait via
//! pidfd + poll + signal self-pipe (50 ms `try_wait` fallback),
//! escalate SIGINT -> SIGTERM -> SIGKILL rechecked before every
//! signal, enforce the combined size cap and the `statvfs` disk guard,
//! sweep orphans after abnormal ends only, and run the same escalation
//! from a drop guard if the supervisor unwinds.

use std::fs::{File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::cancel::CancelToken;
use crate::orphan;
use crate::outcome::{
    ExecError, ExecOutcome, ExitKind, FoundArtifact, LimitReason, Progress, RawFile,
};
use crate::signals::SignalSource;
use crate::spec::{CommandSpec, Grace, Isolation, SweepPolicy};
use crate::{FALLBACK_POLL_INTERVAL, SIZE_POLL_INTERVAL};

#[derive(Clone, Copy, PartialEq, Eq)]
enum EscalationReason {
    Timeout,
    Cancelled,
    OutputLimit(LimitReason),
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// Free bytes on the volume holding `path` via `statvfs` (ADR-004.10).
/// `None` when the syscall fails: the guard then stays inactive rather
/// than killing runs on a guessing basis.
pub(crate) fn free_space(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let st = rustix::fs::statvfs(path).ok()?;
        let frsize = if st.f_frsize == 0 {
            st.f_bsize
        } else {
            st.f_frsize
        };
        Some(st.f_bavail.saturating_mul(frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn open_raw_file(path: &Path) -> Result<File, ExecError> {
    let mut opts = OpenOptions::new();
    opts.write(true).append(true).create(true);
    #[cfg(unix)]
    opts.mode(0o600);
    match opts.open(path) {
        Ok(f) => {
            // Creation mode is umask-filtered and pre-existing files
            // keep their old mode; force 0600 on the open fd.
            #[cfg(unix)]
            {
                use rustix::fs::Mode;
                let _ = rustix::fs::fchmod(&f, Mode::RUSR | Mode::WUSR);
            }
            Ok(f)
        }
        Err(e) => Err(ExecError::Io(e)),
    }
}

fn timespec(d: Duration) -> rustix::event::Timespec {
    rustix::event::Timespec {
        tv_sec: d.as_secs() as i64,
        // subsec_nanos() < 1e9 by construction, always fits.
        tv_nsec: d.subsec_nanos() as i64,
    }
}

/// Escalate against a live child: SIGINT, grace, SIGTERM, grace,
/// SIGKILL — rechecking `try_wait` immediately before every signal so
/// an already-exited child is never signalled (VAL-EXEC-010). A second
/// supervisor-directed SIGINT during escalation jumps straight to
/// SIGKILL (ADR-021 "second Ctrl-C").
fn escalate(
    child: &mut Child,
    pidfd: Option<&std::os::fd::OwnedFd>,
    signals: &SignalSource,
    grace: &Grace,
) -> Result<ExitStatus, ExecError> {
    let stages: [(rustix::process::Signal, Duration); 3] = [
        (rustix::process::Signal::INT, grace.after_interrupt),
        (rustix::process::Signal::TERM, grace.after_term),
        (rustix::process::Signal::KILL, Duration::ZERO),
    ];
    let mut stage = 0usize;
    while stage < stages.len() {
        if let Some(st) = child.try_wait().map_err(ExecError::Io)? {
            return Ok(st);
        }
        let (sig, wait) = stages[stage];
        let _ = rustix::process::kill_process_group(rustix::process::Pid::from_child(child), sig);
        if sig == rustix::process::Signal::KILL {
            break;
        }
        let until = Instant::now() + wait;
        let mut skip_to_kill = false;
        loop {
            if let Some(st) = child.try_wait().map_err(ExecError::Io)? {
                return Ok(st);
            }
            let now = Instant::now();
            if now >= until {
                break;
            }
            let slice = wait.min(until - now).min(Duration::from_millis(20));
            wait_slice(pidfd, signals, slice);
            if signals.drain() > 0 {
                skip_to_kill = true;
                break;
            }
        }
        if skip_to_kill {
            stage = 2;
        } else {
            stage += 1;
        }
    }
    child.wait().map_err(ExecError::Io)
}

/// Sleep/poll one slice in escalation: pidfd readable means the leader
/// exited; signal pipe readable means a fresh supervisor signal.
#[cfg(unix)]
fn wait_slice(pidfd: Option<&std::os::fd::OwnedFd>, signals: &SignalSource, slice: Duration) {
    use rustix::event::{PollFd, PollFlags, poll};
    let sfd = signals.read_fd();
    let mut fds: Vec<PollFd<'_>> = Vec::with_capacity(2);
    if let Some(fd) = pidfd {
        fds.push(PollFd::new(fd, PollFlags::IN));
    }
    fds.push(PollFd::new(&sfd, PollFlags::IN));
    match poll(&mut fds, Some(&timespec(slice))) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
        Err(_) => std::thread::sleep(slice),
    }
}

/// Drop guard: if `execute` unwinds (panic) with the child still
/// running, run the same SIGINT->SIGTERM->SIGKILL escalation against
/// the process group from `drop`. Disarmed once the child is reaped.
struct DropGuard {
    #[cfg(unix)]
    pid: rustix::process::Pid,
    #[cfg(unix)]
    grace: Grace,
    armed: bool,
}

impl DropGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(unix)]
fn group_alive(pid: rustix::process::Pid) -> bool {
    !matches!(
        rustix::process::test_kill_process_group(pid),
        Err(e) if e.kind() == io::ErrorKind::NotFound
    )
}

#[cfg(unix)]
impl Drop for DropGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Confirm the leader is still there before signalling the
        // group id (a live leader pins its pgid).
        #[cfg(target_os = "linux")]
        let pidfd =
            rustix::process::pidfd_open(self.pid, rustix::process::PidfdFlags::empty()).ok();
        #[cfg(not(target_os = "linux"))]
        let pidfd: Option<std::os::fd::OwnedFd> = None;
        if let Some(fd) = &pidfd {
            use rustix::event::{PollFd, PollFlags, poll};
            let zero = timespec(Duration::ZERO);
            let mut fds = [PollFd::new(fd, PollFlags::IN)];
            if let Ok(n) = poll(&mut fds, Some(&zero))
                && n > 0
            {
                return; // leader already exited
            }
        }
        let stages = [
            (rustix::process::Signal::INT, self.grace.after_interrupt),
            (rustix::process::Signal::TERM, self.grace.after_term),
            (rustix::process::Signal::KILL, Duration::ZERO),
        ];
        for (sig, wait) in stages {
            if !group_alive(self.pid) {
                return;
            }
            let _ = rustix::process::kill_process_group(self.pid, sig);
            if wait.is_zero() {
                continue;
            }
            let until = Instant::now() + wait;
            loop {
                let now = Instant::now();
                if now >= until || !group_alive(self.pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[cfg(not(unix))]
impl Drop for DropGuard {
    fn drop(&mut self) {}
}

/// Prepare this process as a detached supervisor (`__supervise`
/// re-exec, ADR-004 item 1): child subreaper + parent-death SIGTERM,
/// with the `getppid` race recheck. In-process CLI mode does not call
/// this (parent-death would kill a foreground CLI with its shell).
pub fn prepare_detached_supervisor() -> Result<(), ExecError> {
    #[cfg(target_os = "linux")]
    {
        let ppid_before = rustix::process::getppid();
        // rustix passes the pid through as prctl arg2 (nonzero = set);
        // Some(own pid) is the documented way to set the attribute on
        // the calling process (None would clear it).
        rustix::process::set_child_subreaper(Some(rustix::process::getpid()))
            .map_err(|e| ExecError::Io(io::Error::from(e)))?;
        rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::TERM))
            .map_err(|e| ExecError::Io(io::Error::from(e)))?;
        if rustix::process::getppid() != ppid_before {
            return Err(ExecError::ParentChanged);
        }
    }
    Ok(())
}

/// Prepare an MCP-detached `__supervise` process (ADR-004 item 1 as
/// amended by CONTRACTS §3): child subreaper — via
/// `set_child_subreaper(Some(getpid()))`, since `None` would clear
/// the attribute (ADR-003 probe note) — but deliberately **no**
/// parent-death signal. A detached run must survive `fasttest mcp`
/// shutdown (VAL-MCP-006), so PDEATHSIG would kill exactly the runs
/// it must preserve; the spawner instead puts this process in its
/// own process group. Signal wakeups still go through
/// `SignalSource::install` in [`execute`], which drains the
/// zero-length registration probes so they are never mistaken for
/// a cancel signal.
pub fn prepare_supervisor_session() -> Result<(), ExecError> {
    #[cfg(target_os = "linux")]
    {
        rustix::process::set_child_subreaper(Some(rustix::process::getpid()))
            .map_err(|e| ExecError::Io(io::Error::from(e)))?;
    }
    Ok(())
}

fn artifact_fresh(
    source: &Path,
    before: &std::collections::HashMap<PathBuf, Option<(u64, Option<std::time::SystemTime>)>>,
) -> bool {
    let now = std::fs::metadata(source).ok().filter(|m| m.is_file());
    let Some(now) = now else { return false };
    match before.get(source) {
        // Absent before the run: anything present now is fresh.
        Some(None) | None => true,
        // Present before: accept only if the child changed it
        // (mtime or size). Comparing against a pre-spawn snapshot
        // instead of the wall clock is immune to coarse
        // filesystem timestamps, which made a pure
        // `mtime >= start` check flaky (VAL-ADAPT1-014).
        Some(Some((len, modified))) => now.len() != *len || now.modified().ok() != *modified,
    }
}

fn collect_artifacts(
    spec: &CommandSpec,
    run_dir: &Path,
    before: &std::collections::HashMap<PathBuf, Option<(u64, Option<std::time::SystemTime>)>>,
) -> Vec<FoundArtifact> {
    let mut out = Vec::with_capacity(spec.artifacts.len());
    for art in &spec.artifacts {
        let source = if art.source.is_absolute() {
            art.source.clone()
        } else {
            spec.cwd.join(&art.source)
        };
        // Stale artifacts (T10, VAL-ADAPT1-014): a fixed-path
        // report left untouched by this run is never current.
        let meta = std::fs::metadata(&source)
            .ok()
            .filter(|m| m.is_file() && artifact_fresh(&source, before));
        let (stored, present, bytes) = match meta {
            Some(m) => {
                let dest_dir = run_dir.join("artifacts");
                if std::fs::create_dir_all(&dest_dir).is_ok() {
                    let dest = dest_dir.join(&art.name);
                    match std::fs::copy(&source, &dest) {
                        Ok(_) => (Some(dest), true, m.len()),
                        Err(_) => (None, false, m.len()),
                    }
                } else {
                    (None, false, m.len())
                }
            }
            None => (None, false, 0),
        };
        out.push(FoundArtifact {
            name: art.name.clone(),
            source,
            stored,
            bytes,
            present,
        });
    }
    out
}

/// One path segment glob match: `*` (any run, incl. empty) and
/// `?` (one char) within the segment.
fn segment_matches(pattern: &str, value: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    fn go(p: &[char], v: &[char]) -> bool {
        if p.is_empty() {
            return v.is_empty();
        }
        match p[0] {
            '*' => {
                for skip in 0..=v.len() {
                    if go(&p[1..], &v[skip..]) {
                        return true;
                    }
                }
                false
            }
            '?' => !v.is_empty() && go(&p[1..], &v[1..]),
            c => !v.is_empty() && v[0] == c && go(&p[1..], &v[1..]),
        }
    }
    go(&p, &v)
}

/// Full relative-path match: pattern segments vs path segments,
/// `**` spanning zero or more segments.
fn glob_matches(pattern: &[String], path: &[String]) -> bool {
    if pattern.is_empty() {
        return path.is_empty();
    }
    if pattern[0] == "**" {
        for skip in 0..=path.len() {
            if glob_matches(&pattern[1..], &path[skip..]) {
                return true;
            }
        }
        return false;
    }
    !path.is_empty()
        && segment_matches(&pattern[0], &path[0])
        && glob_matches(&pattern[1..], &path[1..])
}

/// Expand one artifact glob under `cwd` (bounded walk: depth 16,
/// 20_000 visited entries, `.git`/`node_modules` pruned).
/// Absolute patterns and `..` segments never match.
fn expand_glob(cwd: &Path, pattern: &str) -> Vec<PathBuf> {
    const MAX_DEPTH: usize = 16;
    const MAX_VISITED: usize = 20_000;
    if pattern.starts_with('/') || pattern.is_empty() {
        return Vec::new();
    }
    let segs: Vec<String> = pattern
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if segs.is_empty() || segs.iter().any(|s| s == "..") {
        return Vec::new();
    }
    // Literal prefix dir before the first wildcard segment.
    let mut base = cwd.to_path_buf();
    let mut literal = 0usize;
    for seg in &segs {
        if seg.contains('*') || seg.contains('?') {
            break;
        }
        base.push(seg);
        literal += 1;
    }
    if !base.is_dir() {
        return Vec::new();
    }
    let mut out: Vec<PathBuf> = Vec::new();
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(base, literal)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_VISITED {
                break;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name == ".git" || name == "node_modules" {
                    continue;
                }
                stack.push((path, depth + 1));
            } else if ft.is_file() {
                let Ok(rel) = path.strip_prefix(cwd) else {
                    continue;
                };
                let rel_segs: Vec<String> = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                if glob_matches(&segs, &rel_segs) {
                    out.push(path);
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Collect glob-discovered artifacts with the same freshness
/// rule as fixed artifacts (T10): a matched file present before
/// the run and untouched by it is stale and dropped.
fn collect_glob_artifacts(
    spec: &CommandSpec,
    run_dir: &Path,
    before: &std::collections::HashMap<PathBuf, Option<(u64, Option<std::time::SystemTime>)>>,
) -> Vec<FoundArtifact> {
    let mut out = Vec::new();
    for (idx, glob) in spec.artifact_globs.iter().enumerate() {
        for source in expand_glob(&spec.cwd, &glob.pattern) {
            if !artifact_fresh(&source, before) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&source) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let rel_name = source
                .strip_prefix(&spec.cwd)
                .unwrap_or(&source)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("__");
            let name = format!("g{idx}__{rel_name}");
            let dest_dir = run_dir.join("artifacts");
            let (stored, present) = if std::fs::create_dir_all(&dest_dir).is_ok() {
                match std::fs::copy(&source, dest_dir.join(&name)) {
                    Ok(_) => (Some(dest_dir.join(&name)), true),
                    Err(_) => (None, false),
                }
            } else {
                (None, false)
            };
            out.push(FoundArtifact {
                name,
                source,
                stored,
                bytes: meta.len(),
                present,
            });
        }
    }
    out
}

/// Run `spec` under supervision, writing raw streams into `run_dir`
/// (`stdout`, `stderr`, `artifacts/`). See module docs / ADR-004.
pub fn execute(
    spec: &CommandSpec,
    run_dir: &Path,
    cancel: &CancelToken,
    progress: &dyn Fn(Progress),
) -> Result<ExecOutcome, ExecError> {
    if spec.argv.is_empty() {
        return Err(ExecError::InvalidSpec("argv is empty"));
    }
    if spec.isolate == Isolation::Cgroup {
        return Err(ExecError::IsolationUnsupported);
    }
    std::fs::create_dir_all(run_dir).map_err(ExecError::Io)?;
    let stdout_path = run_dir.join("stdout");
    let stderr_path = run_dir.join("stderr");
    let stdout_file = open_raw_file(&stdout_path)?;
    let stderr_file = open_raw_file(&stderr_path)?;
    let initial_stdout = file_len(&stdout_path);
    let initial_stderr = file_len(&stderr_path);

    // Handlers first: a SIGINT landing before spawn must cancel the run,
    // not kill the supervisor with raw output unwritten.
    let signals = SignalSource::install().map_err(ExecError::Io)?;

    #[cfg(target_os = "linux")]
    {
        // Subreaper so escapees reparent to us (best effort: failure
        // degrades the sweep to Unknown, never the run itself).
        let _ = rustix::process::set_child_subreaper(Some(rustix::process::getpid()));
    }

    // Pre-spawn artifact snapshot for the stale check (T10).
    let mut artifact_before: std::collections::HashMap<
        PathBuf,
        Option<(u64, Option<std::time::SystemTime>)>,
    > = std::collections::HashMap::new();
    for art in &spec.artifacts {
        let source = if art.source.is_absolute() {
            art.source.clone()
        } else {
            spec.cwd.join(&art.source)
        };
        let entry = std::fs::metadata(&source)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| (m.len(), m.modified().ok()));
        artifact_before.insert(source, entry);
    }
    for glob in &spec.artifact_globs {
        for source in expand_glob(&spec.cwd, &glob.pattern) {
            let entry = std::fs::metadata(&source)
                .ok()
                .filter(|m| m.is_file())
                .map(|m| (m.len(), m.modified().ok()));
            artifact_before.entry(source).or_insert(entry);
        }
    }
    let mut cmd = Command::new(&spec.argv[0]);
    cmd.args(&spec.argv[1..])
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file.try_clone().map_err(ExecError::Io)?));
    if spec.env.clear {
        cmd.env_clear();
    }
    for (k, v) in &spec.env.set {
        cmd.env(k, v);
    }
    for k in &spec.env.remove {
        cmd.env_remove(k);
    }
    if spec.merge_streams {
        let merged = stdout_file.try_clone().map_err(ExecError::Io)?;
        cmd.stderr(Stdio::from(merged));
    } else {
        cmd.stderr(Stdio::from(stderr_file.try_clone().map_err(ExecError::Io)?));
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(ExecError::SpawnFailed)?;
    let child_pid = child.id();
    #[cfg(unix)]
    let child_rpid = rustix::process::Pid::from_child(&child);

    // pidfd pins the child (no reuse). Fallback: try_wait polling.
    #[cfg(target_os = "linux")]
    let pidfd: Option<std::os::fd::OwnedFd> = if spec.force_fallback_wait {
        None
    } else {
        rustix::process::pidfd_open(child_rpid, rustix::process::PidfdFlags::empty()).ok()
    };
    #[cfg(not(target_os = "linux"))]
    let pidfd: Option<std::os::fd::OwnedFd> = None;
    let use_pidfd = pidfd.is_some();

    #[cfg(unix)]
    let mut guard = DropGuard {
        pid: child_rpid,
        grace: spec.grace,
        armed: true,
    };
    #[cfg(not(unix))]
    let mut guard = DropGuard { armed: true };

    let start = Instant::now();
    let deadline = start + spec.wall;
    let emit = |progress: &dyn Fn(Progress), start: Instant, out_b: u64, err_b: u64| {
        progress(Progress {
            stdout_bytes: out_b,
            stderr_bytes: err_b,
            elapsed: start.elapsed(),
            approximate: true,
        });
    };
    emit(
        progress,
        start,
        file_len(&stdout_path),
        file_len(&stderr_path),
    );

    let mut reason: Option<EscalationReason> = None;
    let mut last_check = start.checked_sub(SIZE_POLL_INTERVAL).unwrap_or(start);

    let status: ExitStatus = 'wait: loop {
        if let Some(st) = child.try_wait().map_err(ExecError::Io)? {
            break 'wait st;
        }
        let now = Instant::now();
        if now >= last_check + SIZE_POLL_INTERVAL {
            last_check = now;
            let out_b = file_len(&stdout_path);
            let err_b = file_len(&stderr_path);
            emit(progress, start, out_b, err_b);
            if reason.is_none() {
                let delta =
                    (out_b - initial_stdout.min(out_b)) + (err_b - initial_stderr.min(err_b));
                if delta > spec.max_raw_bytes {
                    reason = Some(EscalationReason::OutputLimit(LimitReason::MaxRawBytes));
                } else if let Some(free) = free_space(run_dir)
                    && free < spec.min_free_bytes
                {
                    reason = Some(EscalationReason::OutputLimit(LimitReason::LowDisk));
                }
            }
        }
        if reason.is_none() && now >= deadline {
            reason = Some(EscalationReason::Timeout);
        }
        if reason.is_none() && cancel.is_cancelled() {
            reason = Some(EscalationReason::Cancelled);
        }
        if reason.is_some() {
            break 'wait escalate(&mut child, pidfd.as_ref(), &signals, &spec.grace)?;
        }
        // Wakeup slice: pidfd (exit), signal pipe, cancel pipe in one
        // poll; fallback mode polls signals only and try_wait above
        // runs every FALLBACK_POLL_INTERVAL.
        #[cfg(unix)]
        {
            use rustix::event::{PollFd, PollFlags, poll};
            let sfd = signals.read_fd();
            let cfd = cancel.read_fd();
            let slice = if use_pidfd {
                Duration::from_millis(50)
            } else {
                FALLBACK_POLL_INTERVAL
            };
            let mut fds: Vec<PollFd<'_>> = Vec::with_capacity(3);
            if let Some(fd) = &pidfd {
                fds.push(PollFd::new(fd, PollFlags::IN));
            }
            fds.push(PollFd::new(&sfd, PollFlags::IN));
            fds.push(PollFd::new(&cfd, PollFlags::IN));
            match poll(&mut fds, Some(&timespec(slice))) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue 'wait,
                Err(_) => std::thread::sleep(slice),
            }
            if fds[fds.len() - 2].revents().contains(PollFlags::IN)
                && signals.drain() > 0
                && reason.is_none()
            {
                reason = Some(EscalationReason::Cancelled);
            }
            if fds[fds.len() - 1].revents().contains(PollFlags::IN) {
                cancel.drain();
                if reason.is_none() && cancel.is_cancelled() {
                    reason = Some(EscalationReason::Cancelled);
                }
            }
        }
        #[cfg(not(unix))]
        {
            std::thread::sleep(FALLBACK_POLL_INTERVAL);
        }
    };

    let duration = start.elapsed();
    guard.disarm();

    let exit = match reason {
        Some(EscalationReason::Timeout) => ExitKind::TimedOut,
        Some(EscalationReason::Cancelled) => ExitKind::Cancelled,
        Some(EscalationReason::OutputLimit(_)) => ExitKind::OutputLimit,
        None => match status.code() {
            Some(code) => ExitKind::Code(code),
            None => {
                #[cfg(unix)]
                {
                    ExitKind::Signal(status.signal().unwrap_or(0))
                }
                #[cfg(not(unix))]
                {
                    ExitKind::Signal(0)
                }
            }
        },
    };

    let final_stdout = file_len(&stdout_path);
    let final_stderr = file_len(&stderr_path);
    let combined_delta = (final_stdout - initial_stdout.min(final_stdout))
        + (final_stderr - initial_stderr.min(final_stderr));
    let overshoot_bytes = if matches!(
        reason,
        Some(EscalationReason::OutputLimit(LimitReason::MaxRawBytes))
    ) {
        combined_delta.saturating_sub(spec.max_raw_bytes)
    } else {
        0
    };
    let limit_reason = match reason {
        Some(EscalationReason::OutputLimit(r)) => Some(r),
        _ => None,
    };

    let abnormal = matches!(
        exit,
        ExitKind::TimedOut | ExitKind::Cancelled | ExitKind::OutputLimit | ExitKind::Signal(_)
    );
    let (orphans_status, orphans_killed, orphans_remaining) =
        if spec.sweep == SweepPolicy::Always || abnormal {
            orphan::sweep_orphans(child_pid)
        } else {
            let (st, remaining) = orphan::count_orphans(child_pid);
            (st, 0, remaining)
        };

    let mut artifacts = collect_artifacts(spec, run_dir, &artifact_before);
    artifacts.extend(collect_glob_artifacts(spec, run_dir, &artifact_before));

    Ok(ExecOutcome {
        exit,
        duration,
        stdout: RawFile {
            path: stdout_path,
            bytes: final_stdout,
        },
        stderr: RawFile {
            path: stderr_path,
            bytes: final_stderr,
        },
        artifacts,
        orphans_killed,
        orphans_remaining,
        orphans: orphans_status,
        overshoot_bytes,
        limit_reason,
        child_pid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_of_existing_dir() {
        let free = free_space(Path::new("."));
        assert!(free.is_some_and(|f| f > 0), "statvfs free space: {free:?}");
    }
}
