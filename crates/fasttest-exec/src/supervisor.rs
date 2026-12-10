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
    ExecError, ExecOutcome, ExitKind, FoundArtifact, LimitReason, OrphanStatus, Progress, RawFile,
};
use crate::signals::SignalSource;
use crate::spec::{CommandSpec, Grace, Isolation, SweepPolicy};
use crate::{FALLBACK_POLL_INTERVAL, SIZE_POLL_INTERVAL};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EscalationReason {
    Timeout,
    Cancelled,
    OutputLimit(LimitReason),
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// Bytes written into one raw stream by this run (the run dir may
/// already hold a prefix from an earlier attempt, so only the delta
/// counts against the cap).
fn stream_delta(path: &Path, initial: u64) -> u64 {
    let now = file_len(path);
    now - initial.min(now)
}

/// Post-exit cap decision (VAL-EXEC-008). Returns
/// `(synthesise_limit, truncate, after_exit)`:
///
/// - `synthesise_limit`: no escalation reason fired yet and the dead
///   child's files are past the cap, so the run is an `OutputLimit`
///   even though the 250 ms poll never saw it.
/// - `truncate`: the files hold more than the cap, so cut them back
///   to keep the persisted artifact bounded (always true past the cap,
///   whatever ended the run — the cap bounds disk, not only verdicts).
/// - `after_exit`: the deciding check ran after the child was gone.
fn post_exit_cap_decision(
    reason: Option<EscalationReason>,
    measured_delta: u64,
    cap: u64,
) -> (bool, bool, bool) {
    let over = measured_delta > cap;
    let synthesise = reason.is_none() && over;
    (synthesise, over, synthesise)
}

/// Split `cap` between stdout and stderr when their combined delta
/// exceeds `cap`, reserving a guaranteed floor (at least 25% of the
/// cap, or 1 byte for `cap >= 2`) for stderr so a stdout flood can
/// never starve a stderr-only diagnosis (VAL-EXEC-008). Any unused
/// share of either stream's budget flows to the other stream.
fn allocate_stream_budgets(stdout_delta: u64, stderr_delta: u64, cap: u64) -> (u64, u64) {
    if stdout_delta.saturating_add(stderr_delta) <= cap {
        return (stdout_delta, stderr_delta);
    }
    let stderr_floor = if cap >= 2 { (cap / 4).max(1) } else { cap };
    let stderr_reserved = stderr_delta.min(stderr_floor);
    let keep_stdout = stdout_delta.min(cap - stderr_reserved);
    let keep_stderr = stderr_delta.min(cap - keep_stdout);
    (keep_stdout, keep_stderr)
}

/// Cut one raw stream's post-`initial` bytes down to `keep_delta`
/// while preserving both the stream head (`keep_delta / 2`) and the
/// stream tail (`keep_delta - head_len`). Keeping the tail preserves
/// SIGINT flush markers (VAL-EXEC-004) and final crash/stderr
/// diagnostics (ADR-008) while keeping the head preserves early
/// output and offset-0 raw reads. Copies in-place in 64 KiB chunks
/// (constant memory, 0600 permissions intact, byte-exact for non-UTF-8).
fn truncate_stream_head_tail(path: &Path, initial: u64, keep_delta: u64) -> Result<(), ExecError> {
    use std::io::{Read, Seek, SeekFrom, Write};

    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(ExecError::Io)?;
    let now = file.metadata().map_err(ExecError::Io)?.len();
    let delta = now.saturating_sub(initial);
    if delta <= keep_delta {
        return Ok(());
    }
    if keep_delta == 0 {
        file.set_len(initial).map_err(ExecError::Io)?;
        return Ok(());
    }
    let head_len = keep_delta / 2;
    let tail_len = keep_delta - head_len;
    let mut read_pos = now - tail_len;
    let mut write_pos = initial + head_len;
    debug_assert!(write_pos < read_pos);
    let mut buf = vec![0u8; 64 * 1024];
    let mut remaining = tail_len;
    while remaining > 0 {
        let to_read = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        file.seek(SeekFrom::Start(read_pos))
            .map_err(ExecError::Io)?;
        file.read_exact(&mut buf[..to_read])
            .map_err(ExecError::Io)?;
        file.seek(SeekFrom::Start(write_pos))
            .map_err(ExecError::Io)?;
        file.write_all(&buf[..to_read]).map_err(ExecError::Io)?;
        let n = to_read as u64;
        read_pos += n;
        write_pos += n;
        remaining -= n;
    }
    file.set_len(initial + keep_delta).map_err(ExecError::Io)?;
    Ok(())
}

/// Final combined-size check (VAL-EXEC-008): the 250 ms poll can be
/// outrun by a child that writes its whole output and exits inside one
/// poll window, so the cap is applied again after the child is gone
/// and before parsing. No signal is sent (the child already exited);
/// the raw files are truncated back to the cap, reserving a stderr
/// floor and preserving both head and tail of each truncated stream,
/// so the persisted artifact stays bounded without destroying SIGINT
/// flush markers (VAL-EXEC-004) or stderr-only diagnoses.
fn truncate_raw_to_cap(
    stdout_path: &Path,
    stderr_path: &Path,
    initial: (u64, u64),
    cap: u64,
) -> Result<(), ExecError> {
    let stdout_delta = stream_delta(stdout_path, initial.0);
    let stderr_delta = stream_delta(stderr_path, initial.1);
    let (keep_stdout_delta, keep_stderr_delta) =
        allocate_stream_budgets(stdout_delta, stderr_delta, cap);
    truncate_stream_head_tail(stdout_path, initial.0, keep_stdout_delta)?;
    truncate_stream_head_tail(stderr_path, initial.1, keep_stderr_delta)?;
    Ok(())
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
    cgroup_path: Option<&Path>,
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
        if sig == rustix::process::Signal::KILL
            && let Some(cg) = cgroup_path
        {
            // Final stage under isolation: SIGKILL the whole cgroup,
            // which also reaches `setsid` escapees outside the group.
            crate::cgroup::kill_cgroup(cg);
        }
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
    /// Scope cgroup under `--isolate=cgroup`: the drop path kills it
    /// wholesale so a panic unwind cannot strand escapees either.
    #[cfg_attr(not(unix), allow(dead_code))]
    cgroup_path: Option<PathBuf>,
    armed: bool,
}

impl DropGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }

    #[cfg(unix)]
    fn kill_cgroup(&self) {
        if let Some(p) = &self.cgroup_path {
            crate::cgroup::kill_cgroup(p);
        }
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
                self.kill_cgroup();
                return; // leader already exited
            }
        }
        let stages = [
            (rustix::process::Signal::INT, self.grace.after_interrupt),
            (rustix::process::Signal::TERM, self.grace.after_term),
            (rustix::process::Signal::KILL, Duration::ZERO),
        ];
        for (sig, wait) in stages {
            if sig == rustix::process::Signal::KILL {
                self.kill_cgroup();
            }
            if !group_alive(self.pid) {
                self.kill_cgroup();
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
    // Strong isolation is preflighted before anything is spawned:
    // where systemd-user is unavailable the run fails honestly
    // instead of silently running unisolated (VAL-COVISO-006).
    let isolated = spec.isolate == Isolation::Cgroup;
    let systemd_run: Option<PathBuf> = if isolated {
        Some(crate::cgroup::preflight(spec).map_err(ExecError::IsolationUnavailable)?)
    } else {
        None
    };
    let unit: Option<String> = if isolated {
        Some(crate::cgroup::unit_name())
    } else {
        None
    };
    // Zombie reparentees already ours before spawn (stale from an
    // earlier run in this process): post-exit zombie accounting
    // credits only zombies that appear during THIS run.
    let cg_zombie_baseline: std::collections::HashSet<u32> = if isolated {
        orphan::zombie_children(std::process::id(), 0)
            .into_iter()
            .collect()
    } else {
        std::collections::HashSet::new()
    };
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
    // Spawn through `systemd-run --scope` when isolating: the
    // launcher registers the scope and execs the command in place
    // (same pid/cwd/stdio), with the spec's environment applied to
    // the launcher (bus variables always present, see cgroup.rs).
    let mut cmd = match (&systemd_run, &unit) {
        (Some(runner), Some(unit)) => {
            let mut c = Command::new(runner);
            c.args(crate::cgroup::launcher_args(spec, unit));
            c.env_clear();
            for (k, v) in crate::cgroup::launcher_env(spec) {
                c.env(k, v);
            }
            c
        }
        _ => {
            let mut c = Command::new(&spec.argv[0]);
            c.args(&spec.argv[1..]);
            if spec.env.clear {
                c.env_clear();
            }
            for (k, v) in &spec.env.set {
                c.env(k, v);
            }
            for k in &spec.env.remove {
                c.env_remove(k);
            }
            c
        }
    };
    cmd.current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file.try_clone().map_err(ExecError::Io)?));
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
    // Capture the scope cgroup while the child is alive (the move
    // into the cgroup precedes exec of the command). The wait
    // loop below retries this while the leader lives, so a slow
    // registration is not lost (M4 scrutiny).
    let mut cgroup_path: Option<PathBuf> = match &unit {
        Some(unit) => crate::cgroup::capture_cgroup_path(child_pid, unit),
        None => None,
    };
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
        cgroup_path: cgroup_path.clone(),
        armed: true,
    };
    #[cfg(not(unix))]
    let mut guard = DropGuard {
        cgroup_path: cgroup_path.clone(),
        armed: true,
    };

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
    // Last cgroup membership snapshot from the wait loop. systemd
    // tears the scope down (killing members) the moment the leader
    // exits, often before a post-exit `cgroup.procs` read; the
    // snapshot lets the post-exit accounting credit those kills
    // to isolation instead of losing them to the race.
    let mut cg_last_seen: Vec<u32> = Vec::new();

    // Bounded retry window for the scope capture: the spawn-time
    // poll lasts up to 2 s and systemd registration precedes exec,
    // so a path not visible shortly after spawn is never coming —
    // retrying for the whole run would re-read `/proc` at the 1 ms
    // isolated cadence for a 30-min suite (M4 scrutiny). Past the
    // window the run is warned via `cgroup_capture_failed`.
    let capture_deadline = start + Duration::from_secs(5);
    let mut capture_gave_up = false;

    let status: ExitStatus = 'wait: loop {
        // Retry scope capture while the leader may still be
        // registering: a late capture must still arm the drop
        // guard and the membership snapshot below (M4 scrutiny).
        // Once the leader exits this stops (try_wait below
        // breaks), and a still-`None` path is surfaced on the
        // outcome instead of silently disabling cgroup handling.
        if cgroup_path.is_none()
            && !capture_gave_up
            && let Some(unit_name) = &unit
        {
            match crate::cgroup::try_capture_cgroup_path(child_pid, unit_name) {
                Some(path) => {
                    guard.cgroup_path = Some(path.clone());
                    cgroup_path = Some(path);
                }
                None => capture_gave_up = Instant::now() >= capture_deadline,
            }
        }
        // Snapshot cgroup membership every iteration (isolated runs
        // poll at 1 ms below): a daemon spawned just before a fast
        // leader exit must be seen here, because systemd empties
        // the cgroup during teardown before any post-exit read.
        if let Some(cg) = &cgroup_path {
            cg_last_seen = crate::cgroup::cgroup_procs(cg)
                .into_iter()
                .filter(|p| *p != child_pid)
                .collect();
        }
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
            break 'wait escalate(
                &mut child,
                pidfd.as_ref(),
                &signals,
                &spec.grace,
                cgroup_path.as_deref(),
            )?;
        }
        // Wakeup slice: pidfd (exit), signal pipe, cancel pipe in one
        // poll; fallback mode polls signals only and try_wait above
        // runs every FALLBACK_POLL_INTERVAL.
        #[cfg(unix)]
        {
            use rustix::event::{PollFd, PollFlags, poll};
            let sfd = signals.read_fd();
            let cfd = cancel.read_fd();
            // Isolated runs poll at 1 ms so the membership snapshot
            // above tracks members spawned just before a fast exit
            // (and so a late cgroup capture lands promptly); once
            // capture is given up the normal cadence resumes.
            let slice = if cgroup_path.is_some() || (unit.is_some() && !capture_gave_up) {
                Duration::from_millis(1)
            } else if use_pidfd {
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

    // Combined-size check after the child is gone (VAL-EXEC-008).
    //
    // Two shapes reach this point: (a) the in-loop poll missed the cap
    // entirely because the child wrote a whole burst and exited inside
    // one 250 ms window — that is now a synthesised `OutputLimit`;
    // (b) the poll fired while the child lived, and the child kept
    // writing during escalation. Both are recorded with the true
    // overshoot measured against the dead child's files, and both raw
    // files are truncated back to the cap once every writer is gone, so
    // the persisted artifact stays bounded (the poll alone bounded only
    // how early the cap *fired*, not how much a fast writer had already
    // produced). The overshoot recorded above is measured before that
    // truncation, so it stays the honest byte count. Truncating keeps
    // the stream prefixes, never rewrites bytes.
    let out_now = file_len(&stdout_path);
    let err_now = file_len(&stderr_path);
    let measured_delta =
        (out_now - initial_stdout.min(out_now)) + (err_now - initial_stderr.min(err_now));
    let (synthesise_limit, over_cap, output_limit_after_exit) =
        post_exit_cap_decision(reason, measured_delta, spec.max_raw_bytes);
    if synthesise_limit {
        // The poll missed the burst entirely: the child finished
        // inside one window. There is nothing left to signal; the run
        // is an output limit anyway.
        reason = Some(EscalationReason::OutputLimit(LimitReason::MaxRawBytes));
    }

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
    let limit_reason = match reason {
        Some(EscalationReason::OutputLimit(r)) => Some(r),
        _ => None,
    };

    let abnormal = matches!(
        exit,
        ExitKind::TimedOut | ExitKind::Cancelled | ExitKind::OutputLimit | ExitKind::Signal(_)
    );
    // Strong isolation: whatever is still in the scope cgroup after
    // the leader exits (clean or abnormal) is killed via
    // `cgroup.kill` — nothing the run spawned survives it. The
    // subreaper sweep below then mops up anything outside the
    // cgroup and accounts the survivors; confirmed cgroup kills
    // are disjoint from sweep kills (the dead are not candidates).
    let mut cgroup_killed: u32 = 0;
    if let Some(cg) = &cgroup_path {
        // Candidates: still present now, plus the wait loop's last
        // snapshot (members systemd already killed during scope
        // teardown). Kill whatever is still alive, then credit
        // every candidate that is now dead to isolation.
        let mut candidates: Vec<u32> = cg_last_seen.clone();
        for p in crate::cgroup::cgroup_procs(cg) {
            if p != child_pid && !candidates.contains(&p) {
                candidates.push(p);
            }
        }
        if candidates.iter().any(|p| crate::cgroup::pid_alive(*p)) {
            crate::cgroup::kill_cgroup(cg);
            crate::cgroup::wait_cgroup_empty(cg, Duration::from_secs(2));
        }
        // Credit every candidate now dead, plus zombie reparentees
        // of this supervisor: members systemd killed during scope
        // teardown on a fast leader exit (before any snapshot or
        // post-exit read could see them) reparent here as zombies.
        // A zombie that died entirely on its own mid-run would be
        // over-credited the same way; that window is one reap
        // cycle and the alternative is losing real kills to races.
        let mut credited: std::collections::HashSet<u32> = candidates
            .iter()
            .filter(|p| !crate::cgroup::pid_alive(**p))
            .copied()
            .collect();
        for z in orphan::zombie_children(std::process::id(), child_pid) {
            if !cg_zombie_baseline.contains(&z) {
                credited.insert(z);
            }
        }
        cgroup_killed = credited.len() as u32;
    }
    let (orphans_status, sweep_killed, orphans_remaining) =
        if cgroup_path.is_some() || spec.sweep == SweepPolicy::Always || abnormal {
            orphan::sweep_orphans(child_pid)
        } else {
            let (st, remaining) = orphan::count_orphans(child_pid);
            (st, 0, remaining)
        };
    let orphans_killed = cgroup_killed + sweep_killed;
    let orphans_status = if cgroup_killed > 0 && orphans_remaining == 0 {
        OrphanStatus::Swept
    } else {
        orphans_status
    };

    let mut artifacts = collect_artifacts(spec, run_dir, &artifact_before);
    artifacts.extend(collect_glob_artifacts(spec, run_dir, &artifact_before));

    // Bounded artifact (VAL-EXEC-008): once every writer is gone (the
    // sweep above killed leftover descendants on abnormal ends), cut
    // the raw files back to the cap, preserving head+tail and a
    // guaranteed stderr floor. This runs last so a straggler cannot
    // re-append past the cap after the check. `overshoot_bytes` is
    // measured before truncation for ANY reason that exceeded the cap
    // (MaxRawBytes, Timeout, Cancelled, LowDisk) so no cut is ever
    // silent or unmeasured.
    let pre_trunc_delta =
        stream_delta(&stdout_path, initial_stdout) + stream_delta(&stderr_path, initial_stderr);
    let raw_truncated = over_cap || pre_trunc_delta > spec.max_raw_bytes;
    let overshoot_bytes = if raw_truncated {
        pre_trunc_delta
            .max(measured_delta)
            .saturating_sub(spec.max_raw_bytes)
    } else {
        0
    };
    if raw_truncated {
        truncate_raw_to_cap(
            &stdout_path,
            &stderr_path,
            (initial_stdout, initial_stderr),
            spec.max_raw_bytes,
        )?;
    }
    let final_stdout = if raw_truncated {
        file_len(&stdout_path)
    } else {
        final_stdout
    };
    let final_stderr = if raw_truncated {
        file_len(&stderr_path)
    } else {
        final_stderr
    };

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
        output_limit_after_exit,
        raw_truncated,
        child_pid,
        cgroup_path: cgroup_path.clone(),
        // Never silent (M4 scrutiny): an isolated run whose scope
        // path was never captured ran without `cgroup.kill`
        // handling (systemd teardown + the subreaper sweep are
        // the only backstops); the service layer warns.
        cgroup_capture_failed: isolated && cgroup_path.is_none(),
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

    /// VAL-EXEC-008: a burst the poll never saw becomes an output
    /// limit decided after the child exited.
    #[test]
    fn post_exit_check_synthesises_limit_when_poll_missed() {
        let cap = 2 * 1024 * 1024;
        assert_eq!(
            post_exit_cap_decision(None, 200_000_000, cap),
            (true, true, true),
            "a fast burst past the cap is an OutputLimit caught after exit"
        );
        assert_eq!(
            post_exit_cap_decision(None, cap, cap),
            (false, false, false),
            "exactly at the cap is not over it"
        );
        assert_eq!(
            post_exit_cap_decision(None, 100, cap),
            (false, false, false),
            "under the cap is untouched"
        );
    }

    /// VAL-EXEC-008: when the poll already fired (`Timeout`,
    /// `Cancelled`, or a byte/disk `OutputLimit`) the run keeps that
    /// reason; the check never reclassifies it and `after_exit` stays
    /// false.
    #[test]
    fn post_exit_check_never_reclassifies_an_existing_reason() {
        let cap = 1024;
        for reason in [
            EscalationReason::Timeout,
            EscalationReason::Cancelled,
            EscalationReason::OutputLimit(LimitReason::LowDisk),
            EscalationReason::OutputLimit(LimitReason::MaxRawBytes),
        ] {
            let (synthesise, over, after_exit) = post_exit_cap_decision(Some(reason), 4096, cap);
            assert!(!synthesise, "{reason:?} must not be synthesised again");
            assert!(!after_exit, "{reason:?} was decided while the child lived");
            // Truncation still happens: the cap bounds disk, not
            // only verdicts.
            assert!(over, "{reason:?}: files past the cap are cut back");
        }
    }

    #[test]
    fn allocate_stream_budgets_reserves_stderr_floor() {
        let cap = 1024 * 1024;
        // Under cap: untouched.
        assert_eq!(allocate_stream_budgets(100, 200, cap), (100, 200));
        // 31 KiB stderr + 3 MB stdout at 1 MiB cap: all 31 KiB stderr kept.
        let (out_b, err_b) = allocate_stream_budgets(3_000_000, 31 * 1024, cap);
        assert_eq!(err_b, 31 * 1024);
        assert_eq!(out_b, cap - 31 * 1024);
        assert_eq!(out_b + err_b, cap);
        // Both streams huge: stderr gets its 25% floor, stdout gets 75%.
        let (out_b, err_b) = allocate_stream_budgets(3_000_000, 3_000_000, cap);
        assert_eq!(err_b, cap / 4);
        assert_eq!(out_b, cap - cap / 4);
        assert_eq!(out_b + err_b, cap);
        // Small stdout + huge stderr: leftover stdout budget flows back to stderr.
        let (out_b, err_b) = allocate_stream_budgets(10_000, 3_000_000, cap);
        assert_eq!(out_b, 10_000);
        assert_eq!(err_b, cap - 10_000);
        // Single-stream floods get the full cap.
        assert_eq!(allocate_stream_budgets(3_000_000, 0, cap), (cap, 0));
        assert_eq!(allocate_stream_budgets(0, 3_000_000, cap), (0, cap));
        // Zero and 1-byte caps.
        assert_eq!(allocate_stream_budgets(500, 500, 0), (0, 0));
        assert_eq!(allocate_stream_budgets(500, 500, 1), (0, 1));
    }

    #[test]
    fn truncate_stream_head_tail_preserves_head_and_tail() {
        let path = std::env::temp_dir().join(format!(
            "fasttest-headtail-{}-{}.bin",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let mut data = Vec::new();
        data.extend_from_slice(b"PRE-PREFIX:");
        let initial = data.len() as u64;
        data.extend_from_slice(b"HEAD-MARKER:");
        data.extend_from_slice(&vec![b'M'; 200 * 1024]);
        data.extend_from_slice(b":TAIL-FLUSH-MARKER\n");
        if let Err(e) = std::fs::write(&path, &data) {
            panic!("write test stream: {e}");
        }

        let keep = 64 * 1024;
        if let Err(e) = truncate_stream_head_tail(&path, initial, keep) {
            panic!("truncate head+tail: {e}");
        }
        let after = match std::fs::read(&path) {
            Ok(v) => v,
            Err(e) => panic!("read truncated stream: {e}"),
        };
        let _ = std::fs::remove_file(&path);

        assert_eq!(after.len() as u64, initial + keep);
        assert!(after.starts_with(b"PRE-PREFIX:HEAD-MARKER:"));
        assert!(after.ends_with(b":TAIL-FLUSH-MARKER\n"));
    }
}
