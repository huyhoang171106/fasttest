//! P8 cgroup isolation through the real binary (VAL-COVISO-004..006,
//! ADR-025): opt-in `systemd-run --user --scope` with
//! `cgroup.kill`, honest exit-3 degradation when systemd-user is
//! unavailable, and `doctor` platform/cgroup capability reporting.
//! Linux-gated: macOS has no cgroup/sub-reaper (ADR-019) and the
//! doctor assertions below say so instead of faking parity.

#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use super::common::{Fixture, get, get_bool, get_str};

/// Capability probe via `doctor` — the same preflight `execute`
/// enforces before spawn.
fn cgroup_available(fx: &Fixture) -> bool {
    let out = fx.ft(&["doctor", "--json"]);
    let v = out.json();
    let checks = get(get(&v, "data"), "checks")
        .as_array()
        .unwrap_or_else(|| panic!("doctor checks missing: {out:?}", out = out.stdout));
    checks
        .iter()
        .any(|c| get_str(c, "name") == "cgroup_isolation" && get_bool(c, "ok"))
}

fn pid_dead(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => {
            let Some(close) = stat.rfind(')') else {
                return true;
            };
            !matches!(
                stat[close + 2..].split_whitespace().next(),
                Some("R" | "S" | "D" | "T" | "I")
            )
        }
        Err(_) => true,
    }
}

/// VAL-COVISO-005 (Linux side): doctor names the platform guarantee
/// and the cgroup capability honestly.
#[test]
fn doctor_reports_platform_and_cgroup_capability() {
    let fx = Fixture::new("cgdoctor");
    let out = fx.ft(&["doctor", "--json"]);
    let v = out.json();
    let checks = get(get(&v, "data"), "checks")
        .as_array()
        .unwrap_or_else(|| panic!("doctor checks missing"));
    let by_name = |name: &str| checks.iter().find(|c| get_str(c, "name") == name);
    let platform = by_name("platform").unwrap_or_else(|| panic!("no platform check"));
    assert!(
        get_str(platform, "detail").contains("Linux"),
        "platform detail must name Linux guarantees: {platform}"
    );
    let cg = by_name("cgroup_isolation").unwrap_or_else(|| panic!("no cgroup check"));
    assert!(
        get_str(cg, "detail").contains("cgroup"),
        "cgroup detail missing: {cg}"
    );
    fx.cleanup();
}

/// VAL-COVISO-004 (binary): a passing pytest run under
/// `--isolate=cgroup` still verifies, and systemd-run's own chatter
/// ("Running as unit") never pollutes the child's stderr.
#[test]
fn isolate_cgroup_passing_run_verifies() {
    let fx = Fixture::new("cgpass");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"cgpass\"\nversion = \"0.1.0\"\n",
    );
    fx.write("test_ok.py", "def test_ok():\n    assert 1 + 1 == 2\n");
    if !cgroup_available(&fx) {
        // Honest-degradation branch (VAL-COVISO-006).
        let out = fx.ft(&["run", "--runner", "pytest", "--isolate", "cgroup", "--json"]);
        assert_eq!(out.exit, 3, "unavailable must exit 3: {}", out.stdout);
        fx.cleanup();
        return;
    }
    let out = fx.ft(&["run", "--runner", "pytest", "--isolate", "cgroup", "--json"]);
    assert_eq!(out.exit, 0, "verified pass expected: {}", out.stdout);
    let v = out.json();
    let status = get(&v, "status");
    assert!(get_bool(status, "verified"));
    let raw = get(get(&v, "data"), "raw");
    assert_eq!(
        raw.get("stderr_bytes").and_then(|b| b.as_u64()),
        Some(0),
        "systemd-run chatter leaked into child stderr: {}",
        out.stdout
    );
    fx.cleanup();
}

/// VAL-COVISO-004 (binary): on timeout under `--isolate=cgroup`
/// the whole cgroup is killed, including a `setsid` escapee that
/// left the process group; the envelope reports `orphans_killed`
/// and exits 4, never a pass.
#[test]
fn isolate_cgroup_timeout_kills_escapee() {
    let fx = Fixture::new("cgescapee");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"cgescapee\"\nversion = \"0.1.0\"\n",
    );
    fx.write(
        "test_hang.py",
        "import subprocess, time\n\n\
         def test_hang():\n    \
         subprocess.Popen([\"setsid\", \"sh\", \"-c\", \
         \"echo $$ > esc.pid; exec sleep 60\"])\n    \
         time.sleep(60)\n",
    );
    let available = cgroup_available(&fx);
    let out = fx.ft(&[
        "run",
        "--runner",
        "pytest",
        "--isolate",
        "cgroup",
        "--timeout",
        // pytest start plus the escapee spawn must fit inside the
        // timeout on a loaded host; the test sleeps 60 s regardless.
        "20s",
        "--json",
        "--",
        "-k",
        "test_hang",
    ]);
    if !available {
        assert_eq!(out.exit, 3, "unavailable must exit 3: {}", out.stdout);
        fx.cleanup();
        return;
    }
    assert_eq!(out.exit, 4, "timeout must exit 4: {}", out.stdout);
    let v = out.json();
    let warnings = get(&v, "warnings").as_array().cloned().unwrap_or_default();
    assert!(
        warnings
            .iter()
            .any(|w| { w.get("code").and_then(|c| c.as_str()) == Some("orphans_killed") }),
        "orphans_killed warning missing: {}",
        out.stdout
    );
    let pid_text = std::fs::read_to_string(fx.dir.join("esc.pid"))
        .unwrap_or_else(|e| panic!("escapee pid file missing: {e}"));
    let esc: u32 = pid_text
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("bad escapee pid {pid_text:?}"));
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) && !pid_dead(esc) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(pid_dead(esc), "escapee {esc} alive after cgroup kill");
    fx.cleanup();
}

/// Regression (M4 scrutiny): when the scope cgroup path cannot
/// be captured for the child (here a fake `systemd-run` that
/// execs the command directly, so no fasttest scope ever
/// contains it), cgroup handling must not silently vanish for
/// the run: the envelope warns `cgroup_capture_failed`. The run
/// verdict itself stays honest (a passing suite still passes).
#[test]
fn isolate_cgroup_capture_failure_warns_not_silent() {
    let fx = Fixture::new("cgcapture");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"cgcapture\"\nversion = \"0.1.0\"\n",
    );
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let available = cgroup_available(&fx);
    fx.write(
        "fakebin/systemd-run",
        "#!/bin/sh\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"\n",
    );
    let fake = fx.dir.join("fakebin/systemd-run");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&fake)
            .unwrap_or_else(|e| panic!("fake systemd-run stat: {e}"))
            .permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&fake, perm)
            .unwrap_or_else(|e| panic!("chmod fake systemd-run: {e}"));
    }
    let existing_path = std::env::var("PATH").unwrap_or_default();
    let path = format!("{}:{existing_path}", fx.dir.join("fakebin").display());
    let args = [
        "run",
        "--state-dir",
        &fx.state.to_string_lossy(),
        "--runner",
        "pytest",
        "--isolate",
        "cgroup",
        "--json",
    ];
    let out = fx.run(&args, &fx.dir, &[("PATH", &path)]);
    if !available {
        // Preflight still fails honestly where systemd-user is
        // unavailable (VAL-COVISO-006 branch above).
        assert_eq!(out.exit, 3, "unavailable must exit 3: {}", out.stdout);
        fx.cleanup();
        return;
    }
    assert_eq!(out.exit, 0, "passing run stays passing: {}", out.stdout);
    let v = out.json();
    let warnings = get(&v, "warnings").as_array().cloned().unwrap_or_default();
    assert!(
        warnings
            .iter()
            .any(|w| { w.get("code").and_then(|c| c.as_str()) == Some("cgroup_capture_failed") }),
        "cgroup_capture_failed warning missing: {}",
        out.stdout
    );
    fx.cleanup();
}

/// VAL-COVISO-006 (binary): with `systemd-run` unreachable the
/// requested isolation fails as infra exit 3 naming systemd-run —
/// the run is never started unisolated and never exits 0/7.
#[test]
fn isolate_cgroup_unavailable_never_false_green() {
    let fx = Fixture::new("cgpath");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"cgpath\"\nversion = \"0.1.0\"\n",
    );
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let args = [
        "run",
        "--state-dir",
        &fx.state.to_string_lossy(),
        "--runner",
        "pytest",
        "--isolate",
        "cgroup",
        "--json",
    ];
    let out = fx.run(&args, &fx.dir, &[("PATH", "/fasttest-nonexistent-dir")]);
    assert_eq!(out.exit, 3, "expected infra exit 3: {}", out.stdout);
    let v = out.json();
    let err = get(&v, "error");
    assert_eq!(get_str(err, "code"), "spawn_failed");
    assert!(
        get_str(err, "message").contains("systemd-run"),
        "message must name systemd-run: {}",
        out.stdout
    );
    fx.cleanup();
}
