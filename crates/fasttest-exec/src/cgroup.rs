//! Opt-in strong isolation via a systemd user scope (ADR-004 item 7,
//! ADR-025). The supervisor spawns the child through
//! `systemd-run --user --scope`, which registers a transient scope
//! and execs the command in place (same pid, cwd and stdio), so the
//! pidfd/process-group machinery is unchanged; the cgroup adds the
//! one guarantee the process group cannot give: `cgroup.kill`
//! reaches every member of the cgroup, including `setsid` escapees.
//!
//! Availability is probed honestly up front (`preflight`): Linux
//! with a unified cgroup v2 hierarchy, a `systemd-run` binary on the
//! effective PATH, and a user session bus to talk to. Any failure is
//! an `IsolationUnavailable` error before spawn — a requested
//! isolation is never silently dropped (VAL-COVISO-006). On macOS
//! there is no cgroup v2 and no systemd user instance; the error
//! says so and `doctor` surfaces the same limitation (ADR-019).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::spec::CommandSpec;

/// Env vars `systemd-run --user` needs to reach the user bus. They
/// are part of the launcher environment even under `EnvDelta::clear`
/// or an explicit remove (the launcher cannot connect without
/// them); in that rare case they also remain visible to the child.
const BUS_VARS: [&str; 2] = ["DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR"];

/// Is cgroup isolation usable on this host, for `doctor`? `Ok(())`
/// means the preflight passes with the inherited environment.
pub fn cgroup_available() -> Result<(), String> {
    preflight_path(effective_path_list(None, false)).map(|_| ())
}

/// Resolve `systemd-run` for `spec`, honouring the spec's effective
/// PATH (a `set` entry wins; `clear` falls back to the standard
/// directories plus the inherited PATH for the *lookup only* — the
/// child's environment still follows the spec). Returns the
/// absolute path to spawn.
pub(crate) fn preflight(spec: &CommandSpec) -> Result<PathBuf, String> {
    let from_set = spec
        .env
        .set
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone());
    let list = effective_path_list(from_set.as_ref(), spec.env.clear);
    preflight_path(list)
}

fn preflight_path(dirs: Vec<PathBuf>) -> Result<PathBuf, String> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dirs;
        return Err("cgroup isolation requires Linux (systemd user scope); \
             this platform has no cgroup v2 or subreaper, orphans are unknown"
            .to_owned());
    }
    #[cfg(target_os = "linux")]
    {
        let found = dirs
            .iter()
            .map(|d| d.join("systemd-run"))
            .find(|p| p.is_file());
        let Some(systemd_run) = found else {
            return Err(format!(
                "systemd-run not found on PATH ({})",
                dirs.iter()
                    .map(|d| d.display().to_string())
                    .collect::<Vec<_>>()
                    .join(":")
            ));
        };
        // Unified v2 root marker. (`cgroup.kill` itself exists on
        // the leaf scope cgroups systemd creates, not necessarily
        // on the root.)
        if !Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
            return Err(
                "no unified cgroup v2 hierarchy (/sys/fs/cgroup/cgroup.controllers missing)"
                    .to_owned(),
            );
        }
        if bus_env().is_empty() {
            return Err("no systemd user session bus (DBUS_SESSION_BUS_ADDRESS and \
                 XDG_RUNTIME_DIR unset, no /run/user/<uid> runtime dir)"
                .to_owned());
        }
        Ok(systemd_run)
    }
}

/// PATH directories to search for `systemd-run`. With an explicit
/// spec PATH only those count (so a stripped PATH honestly fails);
/// under `clear` the standard directories are searched for the
/// launcher binary only.
fn effective_path_list(spec_path: Option<&OsString>, clear: bool) -> Vec<PathBuf> {
    if let Some(p) = spec_path {
        return std::env::split_paths(p).collect();
    }
    if clear {
        return ["/usr/local/bin", "/usr/bin", "/bin"]
            .iter()
            .map(PathBuf::from)
            .collect();
    }
    match std::env::var_os("PATH") {
        Some(p) => std::env::split_paths(&p).collect(),
        None => ["/usr/local/bin", "/usr/bin", "/bin"]
            .iter()
            .map(PathBuf::from)
            .collect(),
    }
}

/// Bus variables for the launcher: inherited ones, plus a
/// synthesised `XDG_RUNTIME_DIR=/run/user/<uid>` when the runtime
/// dir exists but the variable was not passed down (cron, detached
/// supervisors started with a scrubbed environment).
pub(crate) fn bus_env() -> Vec<(OsString, OsString)> {
    let mut out: Vec<(OsString, OsString)> = Vec::new();
    for name in BUS_VARS {
        if let Some(v) = std::env::var_os(name) {
            out.push((OsString::from(name), v));
        }
    }
    if out.is_empty()
        && let Some(uid) = real_uid()
    {
        let runtime = PathBuf::from(format!("/run/user/{uid}"));
        if runtime.is_dir() {
            out.push((OsString::from("XDG_RUNTIME_DIR"), runtime.into_os_string()));
        }
    }
    out
}

fn real_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

/// The environment the `systemd-run` launcher runs with: the spec's
/// semantics applied to this process's environment, except that bus
/// variables are always present (see [`BUS_VARS`]) so the launcher
/// can reach the user manager even under `clear`/remove.
pub(crate) fn launcher_env(spec: &CommandSpec) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = Vec::new();
    if !spec.env.clear {
        let removed: Vec<&OsString> = spec
            .env
            .remove
            .iter()
            .filter(|k| !BUS_VARS.iter().any(|b| k == b))
            .collect();
        for (k, v) in std::env::vars_os() {
            if !removed.contains(&&k) {
                env.push((k, v));
            }
        }
    }
    for (k, v) in bus_env() {
        if !env.iter().any(|(ek, _)| ek == &k) {
            env.push((k, v));
        }
    }
    for (k, v) in &spec.env.set {
        match env.iter_mut().find(|(ek, _)| ek == k) {
            Some(slot) => slot.1 = v.clone(),
            None => env.push((k.clone(), v.clone())),
        }
    }
    env
}

static UNIT_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A transient scope unit name unique to this spawn: supervisor pid,
/// a process-local counter and time nanos (no randomness source in
/// the exec crate's dependency set).
pub(crate) fn unit_name() -> String {
    let n = UNIT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    format!(
        "fasttest-{}-{n}-{:x}",
        std::process::id(),
        nanos ^ (n.wrapping_mul(0x9e37_79b9_7f4a_7c15))
    )
}

/// Build the `systemd-run` launcher argv (without argv[0]) wrapping
/// `argv`. `--quiet` keeps the "Running as unit" notice out of the
/// child's stderr and `--expand-environment=no` keeps literal `$`
/// arguments literal (and unsilenced by a warning on raw stderr).
pub(crate) fn launcher_args(spec: &CommandSpec, unit: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        OsString::from("--user"),
        OsString::from("--quiet"),
        OsString::from("--scope"),
        OsString::from("--expand-environment=no"),
        OsString::from(format!("--unit={unit}")),
    ];
    if !spec.cgroup_memory_max.is_empty() {
        args.push(OsString::from(format!(
            "--property=MemoryMax={}",
            spec.cgroup_memory_max
        )));
        // Hard bound, not a swap-thrash invitation: with swap
        // allowed the kernel reclaims anon pages at the limit and
        // a runaway allocation "survives" by swapping (measured on
        // the dev host: 512 MiB touched under a 64 MiB MemoryMax
        // completed at ~64 MiB resident); MemorySwapMax=0 makes
        // exceeding the limit OOM-kill inside the cgroup instead.
        args.push(OsString::from("--property=MemorySwapMax=0"));
    }
    if !spec.cgroup_cpu_quota.is_empty() {
        args.push(OsString::from(format!(
            "--property=CPUQuota={}",
            spec.cgroup_cpu_quota
        )));
    }
    args.push(OsString::from("--"));
    args.extend(spec.argv.iter().cloned());
    args
}

/// One-shot probe: the cgroup path of `unit` if `pid` already
/// sits in it, else `None`. The supervisor retries this from its
/// wait loop while the leader lives (M4 scrutiny), so a slow
/// systemd registration that outlasts the spawn-time capture
/// window is still picked up instead of silently degrading the
/// run to process-group handling.
pub(crate) fn try_capture_cgroup_path(pid: u32, unit: &str) -> Option<PathBuf> {
    let want = format!("{unit}.scope");
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    for line in text.lines() {
        // cgroup v2 line: "0::/user.slice/.../<unit>.scope"
        if let Some(rel) = line.strip_prefix("0::")
            && Path::new(rel)
                .file_name()
                .is_some_and(|n| n == want.as_str())
        {
            return Some(PathBuf::from("/sys/fs/cgroup").join(rel.trim_start_matches('/')));
        }
    }
    None
}

/// Wait (briefly, tight poll) until `pid` sits in the cgroup of
/// `unit`. Registration precedes the command's exec, so the move is
/// observable while the launcher is still starting; a child that
/// exits very fast may still miss the window, in which case there
/// is nothing left to kill and `None` is correct.
pub(crate) fn capture_cgroup_path(pid: u32, unit: &str) -> Option<PathBuf> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(path) = try_capture_cgroup_path(pid, unit) {
            return Some(path);
        }
        if !Path::new(&format!("/proc/{pid}")).exists() {
            return None;
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Live pids currently in the cgroup at `path` (`cgroup.procs`).
pub(crate) fn cgroup_procs(path: &Path) -> Vec<u32> {
    match std::fs::read_to_string(path.join("cgroup.procs")) {
        Ok(text) => text
            .lines()
            .filter_map(|l| l.trim().parse::<u32>().ok())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Kill every process in the cgroup via `cgroup.kill` (kernel
/// SIGKILL to all members, including `setsid` escapees). Best
/// effort: returns false when the cgroup is already gone or the
/// write is refused.
pub(crate) fn kill_cgroup(path: &Path) -> bool {
    std::fs::write(path.join("cgroup.kill"), "1").is_ok()
}

/// Poll until the cgroup is empty (or gone) or `timeout` elapses.
pub(crate) fn wait_cgroup_empty(path: &Path, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if !path.exists() || cgroup_procs(path).is_empty() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// PID liveness for cgroup members (zombies execute nothing).
pub(crate) fn pid_alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(close) = stat.rfind(')') else {
        return false;
    };
    let mut it = stat[close + 2..].split_whitespace();
    matches!(it.next(), Some("R" | "S" | "D" | "T" | "I"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_names_unique_and_well_formed() {
        let a = unit_name();
        let b = unit_name();
        assert_ne!(a, b);
        assert!(a.starts_with("fasttest-"));
        assert!(
            a.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
            "unit name must be systemd-safe: {a}"
        );
    }

    /// The `None` path (M4 scrutiny): a dead pid captures to
    /// `None` promptly (no 2 s spin), and a live pid in some
    /// other cgroup never matches a bogus unit.
    #[test]
    fn capture_missing_pid_is_none_promptly() {
        let t0 = std::time::Instant::now();
        assert!(capture_cgroup_path(u32::MAX, "fasttest-nope").is_none());
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "dead pid must not spin to the deadline"
        );
        assert!(
            try_capture_cgroup_path(std::process::id(), "fasttest-nope-unit").is_none(),
            "live pid outside the unit scope must not match"
        );
    }

    #[test]
    fn launcher_args_carry_limits_and_literal_separator() {
        let mut spec = CommandSpec::new(vec![OsString::from("prog")], PathBuf::from("/tmp"));
        spec.argv.push(OsString::from("$HOME"));
        let args = launcher_args(&spec, "fasttest-x");
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(joined.contains(&"--user".to_owned()));
        assert!(joined.contains(&"--scope".to_owned()));
        assert!(joined.contains(&"--expand-environment=no".to_owned()));
        assert!(joined.contains(&"--unit=fasttest-x".to_owned()));
        assert!(
            joined
                .iter()
                .any(|a| a.starts_with("--property=MemoryMax=") && a.len() > 22),
            "{joined:?}"
        );
        assert!(
            joined.contains(&"--property=MemorySwapMax=0".to_owned()),
            "memory limit must be a hard bound: {joined:?}"
        );
        assert!(
            joined
                .iter()
                .any(|a| a.starts_with("--property=CPUQuota=") && a.len() > 21),
            "{joined:?}"
        );
        let sep = joined
            .iter()
            .position(|a| a == "--")
            .unwrap_or_else(|| panic!("separator missing: {joined:?}"));
        assert_eq!(joined[sep + 1..], ["prog", "$HOME"]);
    }
}
