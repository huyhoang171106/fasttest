//! Real-child integration tests for the supervised exec engine
//! (ADR-004, VAL-EXEC-002..011). Linux only: the supervisor's guarantees
//! (process groups, pidfd, subreaper sweep) are Linux guarantees; other
//! platforms report `OrphanStatus::Unknown` (ADR-019).
//!
//! Tests serialize on a global lock: signal handlers and the child
//! subreaper attribute are process-wide, so concurrent `execute` calls in
//! one test process would interfere.

#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use fasttest_exec::{
    ArtifactGlob, ArtifactSpec, CancelToken, CommandSpec, ExecError, ExitKind, Grace, Isolation,
    LimitReason, OrphanStatus, SweepPolicy, execute,
};

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let lock = LOCK.get_or_init(|| Mutex::new(()));
    match lock.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn must<T, E: Debug>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e:?}"),
    }
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn tempdir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("fasttest-exec-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    must(std::fs::create_dir_all(&dir), "create tempdir");
    dir
}

fn sh_spec(script: &str, cwd: &Path) -> CommandSpec {
    let argv = vec![
        OsString::from("sh"),
        OsString::from("-c"),
        OsString::from(script),
    ];
    let mut spec = CommandSpec::new(argv, cwd.to_path_buf());
    spec.grace = Grace::new(Duration::from_millis(300));
    spec
}

fn run(spec: &CommandSpec, dir: &Path) -> fasttest_exec::ExecOutcome {
    let run_dir = dir.join("run");
    let cancel = CancelToken::new();
    must(execute(spec, &run_dir, &cancel, &|_| {}), "execute")
}

fn pid_alive(pid: u32) -> bool {
    // A zombie is dead for our purposes (it may linger as a child of the
    // test process until reaped, but it executes nothing).
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(close) = stat.rfind(')') else {
        return false;
    };
    let rest = &stat[close + 2..];
    let mut it = rest.split_whitespace();
    matches!(it.next(), Some("R" | "S" | "D" | "T" | "I"))
}

fn wait_pid_dead(pid: u32, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if !pid_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    !pid_alive(pid)
}

fn read_pid_file(path: &Path, timeout: Duration) -> u32 {
    let start = Instant::now();
    loop {
        if let Ok(s) = std::fs::read_to_string(path)
            && let Ok(pid) = s.trim().parse::<u32>()
            && pid > 0
        {
            return pid;
        }
        assert!(
            start.elapsed() < timeout,
            "pid file {path:?} never appeared"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn kill_hard(pid: u32) {
    let _ = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// VAL-EXEC-002: child stdin is /dev/null (EOF immediately, never the
/// supervisor's stdin), streams land in 0600 files.
#[test]
fn stdin_eof_and_files_mode_0600() {
    let _g = serial();
    let dir = tempdir("stdin");
    let mut spec = sh_spec(
        "if read line; then echo GOT-INPUT; else echo EOF; fi; echo out; echo err >&2",
        &dir,
    );
    spec.wall = Duration::from_secs(10);
    let start = Instant::now();
    let out = run(&spec, &dir);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "child blocked on stdin"
    );
    assert_eq!(out.exit, ExitKind::Code(0));
    let stdout = must(std::fs::read_to_string(&out.stdout.path), "read stdout");
    assert!(stdout.contains("EOF"), "no EOF marker: {stdout:?}");
    assert!(stdout.contains("out"), "missing stdout byte: {stdout:?}");
    let stderr = must(std::fs::read_to_string(&out.stderr.path), "read stderr");
    assert!(stderr.contains("err"), "missing stderr byte: {stderr:?}");
    for f in [&out.stdout.path, &out.stderr.path] {
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            match std::fs::metadata(f) {
                Ok(m) => m.permissions().mode() & 0o777,
                Err(e) => panic!("stat {f:?}: {e}"),
            }
        };
        assert_eq!(mode, 0o600, "{f:?} mode {mode:o}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-ADAPT1-014 (T10): a pre-seeded stale artifact (mtime before
/// run start) is never collected as current; a file the child
/// writes during the run still is.
#[test]
fn stale_artifact_not_collected() {
    let _g = serial();
    let dir = tempdir("stale");
    let stale = dir.join("junit.xml");
    std::fs::write(
        &stale,
        "<testsuites tests=\"9\" failures=\"0\">PASSING STALE</testsuites>\n",
    )
    .unwrap_or_else(|e| panic!("seed stale artifact: {e}"));
    let mut spec = sh_spec("true", &dir);
    spec.artifacts = vec![ArtifactSpec {
        source: PathBuf::from("junit.xml"),
        name: "junit.xml".to_string(),
    }];
    let out = run(&spec, &dir);
    assert_eq!(out.artifacts.len(), 1);
    assert!(
        !out.artifacts[0].present,
        "stale artifact from before run start must not be collected"
    );
    assert_eq!(out.artifacts[0].bytes, 0);
    // Control: the child rewrites the file during the run.
    let mut spec = sh_spec("printf '<testsuites>fresh</testsuites>' > junit.xml", &dir);
    spec.artifacts = vec![ArtifactSpec {
        source: PathBuf::from("junit.xml"),
        name: "junit.xml".to_string(),
    }];
    let out = run(&spec, &dir);
    assert!(out.artifacts[0].present, "fresh artifact must be collected");
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-ADAPT2-002 (T10 for glob discovery): a stale surefire-style
/// report pre-seeded before the run is never collected for a run
/// that does not rewrite it; a report the child writes during the
/// run is collected under its glob-derived name.
#[test]
fn stale_glob_artifact_not_collected() {
    let _g = serial();
    let dir = tempdir("stale-glob");
    let reports = dir.join("target/surefire-reports");
    must(std::fs::create_dir_all(&reports), "mkdir reports");
    let stale = reports.join("TEST-com.example.CalcTest.xml");
    must(
        std::fs::write(
            &stale,
            "<testsuite tests=\"3\" failures=\"0\"/>STALE PASSING\n",
        ),
        "seed stale glob artifact",
    );
    let glob = ArtifactGlob {
        pattern: "**/target/surefire-reports/TEST-*.xml".to_owned(),
    };
    // Run 1: child exits without touching the report.
    let mut spec = sh_spec("true", &dir);
    spec.artifact_globs = vec![glob.clone()];
    let out = run(&spec, &dir);
    assert!(
        out.artifacts.iter().all(|a| !a.present),
        "stale glob artifact must not be collected as current: {:?}",
        out.artifacts
            .iter()
            .map(|a| (a.name.clone(), a.present))
            .collect::<Vec<_>>()
    );
    // Run 2: child rewrites the report during the run.
    let mut spec = sh_spec(
        "printf '<testsuite tests=\"1\" failures=\"1\"/>FRESH FAILING' > target/surefire-reports/TEST-com.example.CalcTest.xml",
        &dir,
    );
    spec.artifact_globs = vec![glob];
    let out = run(&spec, &dir);
    let fresh: Vec<_> = out.artifacts.iter().filter(|a| a.present).collect();
    assert_eq!(fresh.len(), 1, "fresh glob artifact must be collected");
    assert!(
        fresh[0].name.contains("TEST-com.example.CalcTest.xml"),
        "glob artifact keeps its path-derived name: {}",
        fresh[0].name
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-003: on wall deadline the supervisor escalates
/// SIGINT -> SIGTERM -> SIGKILL to the whole process group, rechecking
/// liveness before each signal. A SIGINT/SIGTERM-ignoring grandchild in
/// the same group dies too.
#[test]
fn timeout_escalates_int_term_kill_group() {
    let _g = serial();
    let dir = tempdir("timeout");
    let log = dir.join("signals.log");
    // Inner sh so $$ is the grandchild's own pid (a dash subshell would
    // report the leader's). Ignored dispositions survive its exec, and
    // as a non-job-control background child it stays in the leader's
    // process group.
    let script = format!(
        "sh -c 'trap \"\" INT TERM; echo $$ > gc.pid; exec sleep 60' & \
         trap 'echo INT >> {log}' INT; \
         trap 'echo TERM >> {log}' TERM; \
         while :; do sleep 0.05; done",
        log = log.display()
    );
    let mut spec = sh_spec(&script, &dir);
    spec.wall = Duration::from_millis(700);
    // Graces long enough for the traps to run (fork + an appending
    // write) on a loaded host; 400 ms and then 2 s let a stalled
    // shell miss a trap under heavy IO pressure.
    spec.grace = Grace::new(Duration::from_millis(5000));
    let start = Instant::now();
    let out = run(&spec, &dir);
    let elapsed = start.elapsed();
    assert_eq!(out.exit, ExitKind::TimedOut);
    // The child ignored INT and TERM, so the full ladder ran: wall +
    // both graces (plus slack), and did not hang past SIGKILL.
    assert!(
        elapsed >= Duration::from_millis(700),
        "elapsed {elapsed:?} < deadline"
    );
    assert!(
        elapsed < Duration::from_millis(700 + 5000 + 5000 + 5000),
        "elapsed {elapsed:?} past SIGKILL stage"
    );
    let signals = must(std::fs::read_to_string(&log), "read signal log");
    assert_eq!(signals, "INT\nTERM\n", "wrong signal order: {signals:?}");
    let gc = read_pid_file(&dir.join("gc.pid"), Duration::from_secs(2));
    assert!(
        wait_pid_dead(gc, Duration::from_secs(3)),
        "group grandchild {gc} survived"
    );
    kill_hard(gc);
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-004: escalation starts with SIGINT so the child flushes
/// partial output before SIGTERM; the flush marker reaches the raw file.
#[test]
fn sigint_flush_preserves_partial_output() {
    let _g = serial();
    let dir = tempdir("flush");
    let script = "trap 'echo flush-marker; exit 0' INT; echo ready; \
                  while :; do sleep 0.05; done";
    let mut spec = sh_spec(script, &dir);
    spec.wall = Duration::from_millis(800);
    // The helper's 300 ms grace let SIGTERM beat the trap on a host
    // under heavy IO pressure; the trap exits when done.
    spec.grace = Grace::new(Duration::from_secs(30));
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::TimedOut);
    let stdout = must(std::fs::read_to_string(&out.stdout.path), "read stdout");
    assert!(stdout.contains("ready"), "pre-interrupt lost: {stdout:?}");
    assert!(
        stdout.contains("flush-marker"),
        "flush marker missing: {stdout:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-005 (T7): a `setsid` escapee leaves the process group; after
/// an abnormal end the subreaper sweep finds and kills it.
#[test]
fn setsid_escapee_swept_after_timeout() {
    let _g = serial();
    let dir = tempdir("escapee");
    let script = "setsid sh -c 'echo $$ > esc.pid; exec sleep 60' & sleep 60";
    let mut spec = sh_spec(script, &dir);
    spec.wall = Duration::from_millis(900);
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::TimedOut);
    let esc = read_pid_file(&dir.join("esc.pid"), Duration::from_secs(2));
    assert!(
        wait_pid_dead(esc, Duration::from_secs(3)),
        "escapee {esc} alive after supervisor exit"
    );
    assert_eq!(out.orphans, OrphanStatus::Swept);
    assert!(
        out.orphans_killed >= 1,
        "orphans_killed = {}",
        out.orphans_killed
    );
    kill_hard(esc);
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-006: after a clean exit, leftover daemons are counted, not
/// killed; with sweep=Always they are killed.
#[test]
fn clean_exit_counts_daemon_sweep_flag_kills() {
    let _g = serial();
    let dir = tempdir("daemon");
    let script = "setsid sh -c 'echo $$ > d.pid; exec sleep 60' & echo started";

    let spec = sh_spec(script, &dir);
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::Code(0));
    assert_eq!(out.orphans, OrphanStatus::Counted);
    assert_eq!(out.orphans_killed, 0);
    assert!(out.orphans_remaining >= 1, "daemon uncounted");
    let daemon = read_pid_file(&dir.join("d.pid"), Duration::from_secs(2));
    assert!(
        pid_alive(daemon),
        "daemon killed on clean exit without flag"
    );
    kill_hard(daemon);
    assert!(wait_pid_dead(daemon, Duration::from_secs(3)));

    let mut spec = sh_spec(script, &dir);
    spec.sweep = SweepPolicy::Always;
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::Code(0));
    assert_eq!(out.orphans, OrphanStatus::Swept);
    assert!(out.orphans_killed >= 1, "sweep flag did not kill");
    let daemon = read_pid_file(&dir.join("d.pid"), Duration::from_secs(2));
    assert!(
        wait_pid_dead(daemon, Duration::from_secs(3)),
        "daemon survived sweep"
    );
    kill_hard(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-008 (T6): a 1 GB-class flood is stopped near the combined
/// cap; artifacts the child writes are not capped.
#[test]
fn flood_capped_combined_artifact_intact() {
    let _g = serial();
    let dir = tempdir("flood");
    // 1 MiB artifact first, then flood stdout at a bounded rate
    // (~1 MiB per 25 ms) so overshoot past the cap stays within about
    // one poll interval of output; 3000 iterations would be 3 GiB and
    // over a minute if the cap failed.
    let script = "head -c 1048576 /dev/zero > artifact.bin; \
                  i=0; while [ $i -lt 3000 ]; do head -c 1048576 /dev/zero; \
                  sleep 0.02; i=$((i + 1)); done";
    let mut spec = sh_spec(script, &dir);
    spec.wall = Duration::from_secs(120);
    spec.max_raw_bytes = 4 * 1024 * 1024;
    spec.artifacts = vec![ArtifactSpec {
        source: PathBuf::from("artifact.bin"),
        name: "artifact.bin".to_string(),
    }];
    let start = Instant::now();
    let out = run(&spec, &dir);
    let elapsed = start.elapsed();
    assert_eq!(out.exit, ExitKind::OutputLimit);
    assert_eq!(out.limit_reason, Some(LimitReason::MaxRawBytes));
    let combined = out.stdout.bytes + out.stderr.bytes;
    // The raw artifact stays bounded at the cap (VAL-EXEC-008 "stops
    // near cap", "disk not filled"): whatever the child wrote during
    // escalation is cut back, keeping the stream prefix. Before the
    // post-exit check this was only bounded for a slow writer.
    assert!(
        combined <= spec.max_raw_bytes,
        "combined {combined} past cap {}",
        spec.max_raw_bytes
    );
    assert!(
        combined >= spec.max_raw_bytes - 64 * 1024,
        "raw truncated far below the cap ({combined})"
    );
    // The recorded overshoot is what the child actually produced past
    // the cap (measured before truncation): non-zero for a flood that
    // was still writing when the cap fired.
    assert!(
        out.overshoot_bytes > 0,
        "a flood that outlived the poll recorded no overshoot"
    );
    assert!(combined < 300 * 1024 * 1024, "flood ran to completion");
    assert!(elapsed < Duration::from_secs(60), "flood ran {elapsed:?}");
    assert_eq!(out.artifacts.len(), 1);
    let art = &out.artifacts[0];
    assert!(art.present);
    assert_eq!(art.bytes, 1024 * 1024, "artifact was capped or truncated");
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-008 regression (fast writer): a child that writes its whole
/// burst and exits inside one 250 ms poll window must still be capped.
/// The poll-only enforcement missed exactly this shape, recording a
/// 200 MB unbuffered burst as a clean pass.
#[test]
fn fast_writer_flood_capped_after_exit() {
    let _g = serial();
    for (tag, cap) in [("default", 64 * 1024 * 1024), ("tiny", 2 * 1024 * 1024)] {
        let dir = tempdir(&format!("fastflood-{tag}"));
        // One unbuffered write loop, no sleeps: the whole burst lands
        // and the child exits before the first 250 ms size check.
        let script = "head -c 1048576 /dev/zero > artifact.bin; \
                      head -c 200000000 /dev/zero";
        let mut spec = sh_spec(script, &dir);
        spec.wall = Duration::from_secs(120);
        spec.max_raw_bytes = cap;
        spec.artifacts = vec![ArtifactSpec {
            source: PathBuf::from("artifact.bin"),
            name: "artifact.bin".to_string(),
        }];
        let start = Instant::now();
        let out = run(&spec, &dir);
        let elapsed = start.elapsed();
        assert_eq!(
            out.exit,
            ExitKind::OutputLimit,
            "{tag}: fast flood must be an output limit, not a pass"
        );
        assert_eq!(out.limit_reason, Some(LimitReason::MaxRawBytes), "{tag}");
        assert!(
            out.raw_truncated,
            "{tag}: the burst is cut back so the artifact is bounded"
        );
        let combined = out.stdout.bytes + out.stderr.bytes;
        assert!(
            combined <= cap,
            "{tag}: on-disk raw {combined} exceeds cap {cap}"
        );
        assert!(
            combined >= cap - 64 * 1024,
            "{tag}: raw truncated far below the cap ({combined} vs {cap})"
        );
        assert!(
            out.overshoot_bytes > 0,
            "{tag}: the over-cap bytes the child produced are recorded"
        );
        // When the child finished inside one poll window the post-exit
        // check is what caught it, and it measured the whole burst.
        // A slow machine can let the 250 ms poll fire first; the cap
        // still held (asserted above), and the synthesis decision
        // itself is unit-tested in the crate.
        if out.output_limit_after_exit {
            assert_eq!(
                out.overshoot_bytes,
                200_000_000 - cap,
                "{tag}: overshoot is the whole burst past the cap"
            );
        }
        // Hang guard only: 200 MB through a saturated disk can take
        // over a minute (ADR-032).
        assert!(
            elapsed < Duration::from_secs(180),
            "{tag}: flood ran {elapsed:?}"
        );
        assert_eq!(out.artifacts.len(), 1, "{tag}");
        assert!(out.artifacts[0].present, "{tag}");
        assert_eq!(
            out.artifacts[0].bytes,
            1024 * 1024,
            "{tag}: artifacts are never capped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// VAL-EXEC-008: a `statvfs`-driven limit stays attributable to
/// `LowDisk` and is never reported as a byte-cap overshoot.
#[test]
fn low_disk_limit_is_not_a_byte_overshoot() {
    let _g = serial();
    let dir = tempdir("lowdiskflag");
    let mut spec = sh_spec("sleep 60", &dir);
    spec.wall = Duration::from_secs(60);
    spec.min_free_bytes = u64::MAX;
    spec.grace = Grace::new(Duration::from_millis(200));
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::OutputLimit);
    assert_eq!(out.limit_reason, Some(LimitReason::LowDisk));
    assert!(!out.output_limit_after_exit);
    assert!(
        !out.raw_truncated,
        "a disk-floor limit is not a byte overrun"
    );
    assert_eq!(out.overshoot_bytes, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-009: non-UTF-8 bytes are preserved byte-exact in raw files.
#[test]
fn non_utf8_preserved_byte_exact() {
    let _g = serial();
    let dir = tempdir("nonutf8");
    let spec = sh_spec(
        "printf '\\377\\376\\200abc\\n'; printf '\\001\\002x' >&2",
        &dir,
    );
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::Code(0));
    let stdout = must(std::fs::read(&out.stdout.path), "read stdout");
    assert_eq!(stdout, b"\xff\xfe\x80abc\n".to_vec());
    let stderr = must(std::fs::read(&out.stderr.path), "read stderr");
    assert_eq!(stderr, b"\x01\x02x".to_vec());
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-010: the try_wait fallback wait (forced) still detects exit
/// and cancellation promptly.
#[test]
fn fallback_wait_detects_exit_and_cancel() {
    let _g = serial();
    let dir = tempdir("fallback");

    let mut spec = sh_spec("exit 3", &dir);
    spec.force_fallback_wait = true;
    let start = Instant::now();
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::Code(3));
    assert!(start.elapsed() < Duration::from_secs(3));

    let mut spec = sh_spec("sleep 60", &dir);
    spec.force_fallback_wait = true;
    spec.wall = Duration::from_secs(60);
    spec.grace = Grace::new(Duration::from_millis(200));
    let cancel = CancelToken::new();
    let canceller = cancel.clone();
    let th = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(350));
        canceller.cancel();
    });
    let start = Instant::now();
    let out = must(
        execute(&spec, &dir.join("run2"), &cancel, &|_| {}),
        "execute fallback cancel",
    );
    let joined = th.join();
    assert!(joined.is_ok());
    assert_eq!(out.exit, ExitKind::Cancelled);
    assert!(start.elapsed() < Duration::from_secs(5), "cancel missed");
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-003 (drop guard): a panic unwinding through `execute` runs
/// the same escalation and kills the child group.
#[test]
fn drop_guard_kills_child_on_panic() {
    let _g = serial();
    let dir = tempdir("dropguard");
    let script = "echo $$ > child.pid; exec sleep 60";
    let mut spec = sh_spec(script, &dir);
    spec.wall = Duration::from_secs(60);
    spec.grace = Grace::new(Duration::from_millis(200));
    let calls = AtomicUsize::new(0);
    let run_dir = dir.join("run");
    let cancel = CancelToken::new();
    let pid_path = dir.join("child.pid");
    let th = std::thread::spawn(move || {
        let progress = move |_p: fasttest_exec::Progress| {
            // Panic only once the child has announced its pid, so the
            // assertion below can check exactly that process.
            if calls.fetch_add(1, Ordering::SeqCst) >= 1 && pid_path.exists() {
                panic!("simulated supervisor panic");
            }
        };
        let _ = execute(&spec, &run_dir, &cancel, &progress);
    });
    let joined = th.join();
    assert!(joined.is_err(), "panic did not propagate");
    let child = read_pid_file(&dir.join("child.pid"), Duration::from_secs(3));
    assert!(
        wait_pid_dead(child, Duration::from_secs(5)),
        "drop guard left child {child} alive"
    );
    kill_hard(child);
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-003/010: SIGINT delivered to the supervisor process itself
/// (self-pipe wakeup, not an AtomicBool) cancels the run.
#[test]
fn supervisor_receives_sigint_and_cancels() {
    let _g = serial();
    let dir = tempdir("sigint");
    // Pid file proves the supervisor installed its handlers and spawned
    // the child before we signal the test process.
    let mut spec = sh_spec("echo $$ > s.pid; exec sleep 60", &dir);
    spec.wall = Duration::from_secs(60);
    spec.grace = Grace::new(Duration::from_millis(200));
    let cancel = CancelToken::new();
    let run_dir = dir.join("run");
    let th = std::thread::spawn(move || execute(&spec, &run_dir, &cancel, &|_| {}));
    let _child = read_pid_file(&dir.join("s.pid"), Duration::from_secs(3));
    std::thread::sleep(Duration::from_millis(150));
    let me = std::process::id().to_string();
    let status = Command::new("kill")
        .args(["-INT", &me])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    assert!(matches!(status, Ok(s) if s.success()));
    let joined = th.join();
    let out = match joined {
        Ok(r) => must(r, "execute on SIGINT"),
        Err(_) => panic!("supervisor thread panicked"),
    };
    assert_eq!(out.exit, ExitKind::Cancelled);
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-001/008 (statvfs guard): free space below the floor triggers
/// the same OutputLimit escalation (reason LowDisk).
#[test]
fn low_disk_guard_triggers_output_limit() {
    let _g = serial();
    let dir = tempdir("lowdisk");
    let mut spec = sh_spec("sleep 60", &dir);
    spec.wall = Duration::from_secs(60);
    spec.min_free_bytes = u64::MAX; // no real disk satisfies this floor
    spec.grace = Grace::new(Duration::from_millis(200));
    let start = Instant::now();
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::OutputLimit);
    assert_eq!(out.limit_reason, Some(LimitReason::LowDisk));
    assert!(start.elapsed() < Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Exit passthrough: plain exit codes and death by an unsent signal are
/// reported faithfully (core maps Signal(_) to the crash contradiction).
#[test]
fn exit_code_and_signal_passthrough() {
    let _g = serial();
    let dir = tempdir("exitcodes");
    let out = run(&sh_spec("exit 7", &dir), &dir);
    assert_eq!(out.exit, ExitKind::Code(7));

    let out = run(&sh_spec("kill -9 $$", &dir), &dir);
    assert_eq!(out.exit, ExitKind::Signal(9));

    // Spawn failure is an error, never a fabricated outcome.
    let mut spec = CommandSpec::new(
        vec![OsString::from("fasttest-no-such-binary-xyz")],
        dir.clone(),
    );
    spec.wall = Duration::from_secs(5);
    let cancel = CancelToken::new();
    let r = execute(&spec, &dir.join("run3"), &cancel, &|_| {});
    assert!(
        matches!(r, Err(ExecError::SpawnFailed(_))),
        "spawn failure misreported: {r:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// ADR-021 merge_streams (cargo test needs one ordered stream): both fds
/// land in the stdout file; the stderr file stays empty.
#[test]
fn merge_streams_single_file() {
    let _g = serial();
    let dir = tempdir("merge");
    let mut spec = sh_spec("echo to-out; echo to-err >&2", &dir);
    spec.merge_streams = true;
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::Code(0));
    let stdout = must(std::fs::read_to_string(&out.stdout.path), "read stdout");
    assert!(
        stdout.contains("to-out") && stdout.contains("to-err"),
        "{stdout:?}"
    );
    assert_eq!(out.stderr.bytes, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-011: progress events during the run are approximate-only;
/// final byte totals come from the finished files after exit.
#[test]
fn progress_is_approximate_only() {
    let _g = serial();
    let dir = tempdir("progress");
    let mut spec = sh_spec("for i in 1 2 3 4 5 6; do echo line; sleep 0.15; done", &dir);
    spec.wall = Duration::from_secs(20);
    let events = std::sync::Mutex::new(Vec::new());
    let progress = |p: fasttest_exec::Progress| {
        if let Ok(mut v) = events.lock() {
            v.push(p);
        }
    };
    let out = must(
        execute(&spec, &dir.join("run"), &CancelToken::new(), &progress),
        "execute progress",
    );
    assert_eq!(out.exit, ExitKind::Code(0));
    let events = match events.lock() {
        Ok(v) => v,
        Err(poisoned) => poisoned.into_inner(),
    };
    assert!(events.len() >= 2, "only {} progress events", events.len());
    assert!(
        events.iter().all(|p| p.approximate),
        "a progress event was not marked approximate"
    );
    assert!(
        events.iter().all(|p| p.stdout_bytes <= out.stdout.bytes),
        "progress overshot final totals"
    );
    assert!(
        events[events.len() - 1].elapsed <= out.duration,
        "progress elapsed past outcome duration"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// ADR-021: a second Ctrl-C during escalation jumps straight to
/// SIGKILL instead of waiting out the remaining graces.
#[test]
fn second_ctrl_c_jumps_to_sigkill() {
    let _g = serial();
    let dir = tempdir("ctrlc2");
    let log = dir.join("signals.log");
    let script = format!(
        "trap 'echo INT >> {log}' INT; trap 'echo TERM >> {log}' TERM; \
         while :; do sleep 0.05; done",
        log = log.display()
    );
    let mut spec = sh_spec(&script, &dir);
    spec.wall = Duration::from_millis(600);
    spec.grace = Grace {
        after_interrupt: Duration::from_secs(5),
        after_term: Duration::from_secs(5),
    };
    let run_dir = dir.join("run");
    let cancel = CancelToken::new();
    let th = std::thread::spawn(move || execute(&spec, &run_dir, &cancel, &|_| {}));
    // Wait until the supervisor's escalation SIGINT has been recorded
    // by the child (we are inside the long INT grace now), then deliver
    // the second Ctrl-C to the supervisor process.
    let start = Instant::now();
    loop {
        let seen = std::fs::read_to_string(&log).unwrap_or_default();
        if seen.contains("INT") {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "escalation INT never recorded"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let me = std::process::id().to_string();
    let status = Command::new("kill")
        .args(["-INT", &me])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    assert!(matches!(status, Ok(s) if s.success()));
    let joined = th.join();
    let out = match joined {
        Ok(r) => must(r, "execute second ctrl-c"),
        Err(_) => panic!("supervisor thread panicked"),
    };
    assert_eq!(out.exit, ExitKind::TimedOut);
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "second Ctrl-C did not jump to SIGKILL (elapsed {:?})",
        start.elapsed()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Missing artifacts are recorded, not errors.
#[test]
fn missing_artifact_recorded() {
    let _g = serial();
    let dir = tempdir("artifact");
    let mut spec = sh_spec("true", &dir);
    spec.artifacts = vec![ArtifactSpec {
        source: PathBuf::from("nope.xml"),
        name: "nope.xml".to_string(),
    }];
    let out = run(&spec, &dir);
    assert_eq!(out.artifacts.len(), 1);
    assert!(!out.artifacts[0].present);
    assert_eq!(out.artifacts[0].bytes, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Local probe mirroring the documented preflight: systemd-run on
/// PATH and a unified cgroup v2 hierarchy with `cgroup.kill`.
/// Returns `Some(reason)` when cgroup isolation cannot run here.
fn cgroup_unavailable_reason() -> Option<String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&path)
        .map(|d| d.join("systemd-run"))
        .any(|p| p.is_file());
    if !found {
        return Some("systemd-run not on PATH".to_owned());
    }
    if !Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
        return Some("no unified cgroup v2 hierarchy".to_owned());
    }
    None
}

/// VAL-COVISO-006 (exec level): when systemd-run is unreachable the
/// run fails with a structured isolation error naming systemd-run —
/// never a silent unisolated run, never a success outcome.
#[test]
fn cgroup_missing_systemd_run_is_honest_error() {
    let _g = serial();
    let dir = tempdir("cgopath");
    let mut spec = sh_spec("echo must-not-run", &dir);
    spec.isolate = Isolation::Cgroup;
    spec.env.set = vec![(
        OsString::from("PATH"),
        OsString::from("/fasttest-nonexistent-dir"),
    )];
    let cancel = CancelToken::new();
    let r = execute(&spec, &dir.join("run"), &cancel, &|_| {});
    match r {
        Err(e) => {
            let msg = e.to_string();
            assert!(
                msg.contains("systemd-run"),
                "error must name systemd-run: {msg}"
            );
        }
        Ok(out) => panic!("cgroup silently dropped, child ran unisolated: {out:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-COVISO-004: under `--isolate=cgroup` a `setsid` escapee is
/// killed via `cgroup.kill` when the run times out, and finite
/// memory/CPU limits are visible inside the cgroup. Without the
/// flag no cgroup is engaged (`cgroup_path` stays `None`, covered
/// by every other test here). When systemd-user is unavailable the
/// honest-error branch (VAL-COVISO-006) must fire instead.
#[test]
fn cgroup_timeout_kills_setsid_escapee_with_limits() {
    let _g = serial();
    let dir = tempdir("cgtimeout");
    let script = "cg=$(cut -d: -f3 /proc/self/cgroup); \
                  echo memmax=$(cat /sys/fs/cgroup$cg/memory.max); \
                  echo cpumax=$(cat /sys/fs/cgroup$cg/cpu.max); \
                  setsid sh -c 'echo $$ > esc.pid; exec sleep 60' & sleep 60";
    let mut spec = sh_spec(script, &dir);
    spec.isolate = Isolation::Cgroup;
    spec.wall = Duration::from_millis(1500);
    if let Some(reason) = cgroup_unavailable_reason() {
        let cancel = CancelToken::new();
        let r = execute(&spec, &dir.join("run"), &cancel, &|_| {});
        assert!(
            matches!(&r, Err(e) if e.to_string().contains("cgroup")),
            "unavailable ({reason}) must error honestly, got {r:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::TimedOut);
    let stdout = must(std::fs::read_to_string(&out.stdout.path), "read stdout");
    let memmax = stdout
        .lines()
        .find_map(|l| l.strip_prefix("memmax="))
        .unwrap_or("");
    assert!(
        !memmax.is_empty() && memmax != "max",
        "memory limit not finite/visible: {stdout:?}"
    );
    let cpumax = stdout
        .lines()
        .find_map(|l| l.strip_prefix("cpumax="))
        .unwrap_or("");
    assert!(
        cpumax
            .split_whitespace()
            .next()
            .is_some_and(|q| q != "max" && !q.is_empty()),
        "cpu limit not finite/visible: {stdout:?}"
    );
    assert!(
        out.cgroup_path.is_some(),
        "isolated run must record its cgroup path"
    );
    assert!(
        out.orphans_killed >= 1,
        "escapee not counted killed via cgroup: {out:?}"
    );
    let esc = read_pid_file(&dir.join("esc.pid"), Duration::from_secs(2));
    assert!(
        wait_pid_dead(esc, Duration::from_secs(3)),
        "escapee {esc} alive after cgroup kill"
    );
    kill_hard(esc);
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-COVISO-004 / VAL-EXEC-006: a clean exit under
/// `--isolate=cgroup` still kills leftover daemons (the strong
/// guarantee the flag buys); without the flag the same daemon is
/// only counted (see `clean_exit_counts_daemon_sweep_flag_kills`).
#[test]
fn cgroup_clean_exit_kills_daemon() {
    let _g = serial();
    let dir = tempdir("cgclean");
    // Synchronise on the daemon actually starting: under strong
    // isolation the supervisor kills leftovers the moment the
    // leader exits, so an unsynchronised daemon could be killed
    // before it ever writes its pid file.
    let script = "setsid sh -c 'echo $$ > d.pid; exec sleep 60' & \
                  while [ ! -f d.pid ]; do sleep 0.005; done; echo started";
    let mut spec = sh_spec(script, &dir);
    spec.isolate = Isolation::Cgroup;
    if cgroup_unavailable_reason().is_some() {
        let cancel = CancelToken::new();
        let r = execute(&spec, &dir.join("run"), &cancel, &|_| {});
        assert!(
            matches!(&r, Err(e) if e.to_string().contains("cgroup")),
            "unavailable must error honestly, got {r:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::Code(0));
    assert_eq!(out.orphans, OrphanStatus::Swept);
    assert!(out.orphans_killed >= 1, "daemon not killed: {out:?}");
    assert_eq!(out.orphans_remaining, 0);
    let daemon = read_pid_file(&dir.join("d.pid"), Duration::from_secs(2));
    assert!(
        wait_pid_dead(daemon, Duration::from_secs(3)),
        "daemon survived clean exit under cgroup isolation"
    );
    kill_hard(daemon);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Regression (M4 scrutiny): when the scope cgroup path can
/// never be captured — here a fake `systemd-run` that passes
/// preflight (it is a file on PATH) but execs the command
/// directly without registering any scope — the outcome must
/// surface `cgroup_capture_failed` instead of silently running
/// with cgroup handling disabled. Where no user bus exists the
/// honest preflight error branch fires instead.
#[test]
fn cgroup_capture_failure_is_surfaced_not_silent() {
    let _g = serial();
    let dir = tempdir("cgcapture");
    let fakebin = dir.join("fakebin");
    must(std::fs::create_dir_all(&fakebin), "mkdir fakebin");
    let fake = fakebin.join("systemd-run");
    must(
        std::fs::write(
            &fake,
            "#!/bin/sh\nwhile [ $# -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec \"$@\"\n",
        ),
        "write fake systemd-run",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = must(std::fs::metadata(&fake), "stat fake").permissions();
        perm.set_mode(0o755);
        must(std::fs::set_permissions(&fake, perm), "chmod fake");
    }
    let mut spec = sh_spec("echo capture-probe", &dir);
    spec.isolate = Isolation::Cgroup;
    spec.env.set = vec![(
        OsString::from("PATH"),
        OsString::from(format!("{}:/usr/bin:/bin", fakebin.display())),
    )];
    let cancel = CancelToken::new();
    match execute(&spec, &dir.join("run"), &cancel, &|_| {}) {
        Ok(out) => {
            assert!(
                out.cgroup_path.is_none(),
                "fake launcher registers no scope: {out:?}"
            );
            assert!(
                out.cgroup_capture_failed,
                "capture failure must be surfaced, not silent: {out:?}"
            );
            assert_eq!(out.exit, ExitKind::Code(0));
        }
        Err(e) => {
            let msg = e.to_string();
            assert!(
                msg.contains("cgroup"),
                "honest branch must name cgroup isolation: {msg}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-COVISO-004 (limits): a small `MemoryMax` actually bounds the
/// run — allocating far past it gets the child OOM-killed inside
/// the cgroup instead of completing. Skipped only where cgroup
/// isolation is honestly unavailable (previous tests cover that
/// branch).
#[test]
fn cgroup_memory_limit_enforced() {
    let _g = serial();
    if cgroup_unavailable_reason().is_some() {
        return;
    }
    let dir = tempdir("cgmem");
    let script = "exec python3 -c 'x = bytearray(512 * 1024 * 1024); \
                  [x.__setitem__(i, 1) for i in range(0, len(x), 4096)]; \
                  print(\"survived\")'";
    let mut spec = sh_spec(script, &dir);
    spec.isolate = Isolation::Cgroup;
    spec.cgroup_memory_max = "64M".to_owned();
    spec.wall = Duration::from_secs(30);
    let out = run(&spec, &dir);
    let stdout = must(std::fs::read_to_string(&out.stdout.path), "read stdout");
    assert!(
        !stdout.contains("survived"),
        "allocation past MemoryMax=64M completed, exit={:?} stdout={stdout:?}",
        out.exit
    );
    assert_ne!(
        out.exit,
        ExitKind::Code(0),
        "OOM-killed child must not look like a clean pass"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-004 + VAL-EXEC-008 regression: when a run times out and
/// also exceeds `max_raw_bytes`, head+tail truncation keeps the SIGINT
/// flush marker at the tail AND records non-zero overshoot (never
/// silent). Fails before fix: head-only truncation deleted
/// `flush-marker` and `overshoot_bytes` was 0.
#[test]
fn sigint_flush_marker_survives_over_cap_truncation() {
    let _g = serial();
    let dir = tempdir("flushtail");
    let script = "trap 'head -c 1500000 /dev/zero | tr \"\\0\" \"A\"; echo flush-marker; exit 0' INT; \
                  echo head-ready; while :; do sleep 0.05; done";
    let mut spec = sh_spec(script, &dir);
    // The INT trap flushes 1.5 MB before exiting; a 300 ms grace let
    // SIGTERM cut it short on a loaded host. The trap exits as soon
    // as it is done, so a long grace costs nothing when it is fast.
    spec.grace = Grace::new(Duration::from_secs(120));
    spec.wall = Duration::from_millis(600);
    spec.max_raw_bytes = 1024 * 1024;
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::TimedOut);
    assert!(
        out.raw_truncated,
        "over-cap timeout must mark raw_truncated"
    );
    assert!(
        out.overshoot_bytes > 0,
        "over-cap timeout must record overshoot_bytes, got {}",
        out.overshoot_bytes
    );
    assert!(
        out.stdout.bytes <= spec.max_raw_bytes,
        "stdout {} past cap {}",
        out.stdout.bytes,
        spec.max_raw_bytes
    );
    let stdout = must(std::fs::read(&out.stdout.path), "read stdout");
    let text = String::from_utf8_lossy(&stdout);
    assert!(
        text.contains("head-ready"),
        "stream head lost on truncation"
    );
    assert!(
        text.contains("flush-marker"),
        "SIGINT flush marker at stream tail lost on truncation (exit {:?}, {} B kept, overshoot {}, took {:?})",
        out.exit,
        out.stdout.bytes,
        out.overshoot_bytes,
        out.duration
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// VAL-EXEC-008 regression: 31 KiB stderr diagnosis followed by a 3 MB
/// stdout flood at a 1 MiB cap must preserve the stderr diagnosis
/// instead of zeroing stderr. Fails before fix: stdout-first budgeting
/// reduced `stderr.bytes` to 0.
#[test]
fn stderr_diagnosis_preserved_under_stdout_flood() {
    let _g = serial();
    let dir = tempdir("stderrfloor");
    let script = "python3 -c 'import os; \
                  msg = b\"Error: cannot allocate memory\\n\"; \
                  os.write(2, msg * (31744 // len(msg) + 1)); \
                  os.write(1, b\"x\" * 3000000)'";
    let mut spec = sh_spec(script, &dir);
    spec.wall = Duration::from_secs(30);
    spec.max_raw_bytes = 1024 * 1024;
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::OutputLimit);
    assert_eq!(out.limit_reason, Some(LimitReason::MaxRawBytes));
    assert!(out.raw_truncated);
    assert!(out.overshoot_bytes > 0);
    assert!(
        out.stdout.bytes + out.stderr.bytes <= spec.max_raw_bytes,
        "combined {} past cap {}",
        out.stdout.bytes + out.stderr.bytes,
        spec.max_raw_bytes
    );
    assert!(
        out.stderr.bytes >= 31 * 1024,
        "stderr diagnosis was starved by stdout flood: stderr_bytes={}",
        out.stderr.bytes
    );
    let stderr = must(std::fs::read_to_string(&out.stderr.path), "read stderr");
    assert!(
        stderr.contains("Error: cannot allocate memory"),
        "stderr diagnosis text missing"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Regression: a cancelled run that writes past `max_raw_bytes` during
/// its interrupt handler must record `raw_truncated` and non-zero
/// `overshoot_bytes`, and keep the flushed tail. Fails before fix:
/// `overshoot_bytes` was 0 and tail was discarded.
#[test]
fn cancel_over_cap_records_overshoot_and_preserves_tail() {
    let _g = serial();
    let dir = tempdir("cancelcap");
    let ready = dir.join("ready");
    let script = format!(
        "trap 'head -c 1500000 /dev/zero | tr \"\\0\" \"C\"; echo cancel-flush; exit 0' INT; \
         : > {}; while :; do sleep 0.05; done",
        ready.display()
    );
    let mut spec = sh_spec(&script, &dir);
    // The INT trap flushes 1.5 MB before exiting; a 300 ms grace let
    // SIGTERM cut it short on a loaded host. The trap exits as soon
    // as it is done, so a long grace costs nothing when it is fast.
    spec.grace = Grace::new(Duration::from_secs(120));
    spec.wall = Duration::from_secs(30);
    spec.max_raw_bytes = 1024 * 1024;
    let cancel = CancelToken::new();
    let trigger = cancel.clone();
    let ready_poll = ready.clone();
    let waiter = std::thread::spawn(move || {
        let start = Instant::now();
        while !ready_poll.exists() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(50));
        trigger.cancel();
    });
    let out = must(
        execute(&spec, &dir, &cancel, &|_| {}),
        "execute cancel over cap",
    );
    let _ = waiter.join();
    assert_eq!(out.exit, ExitKind::Cancelled);
    assert!(out.raw_truncated, "over-cap cancel must mark raw_truncated");
    assert!(
        out.overshoot_bytes > 0,
        "over-cap cancel must record overshoot_bytes, got {}",
        out.overshoot_bytes
    );
    assert!(out.stdout.bytes <= spec.max_raw_bytes);
    let stdout = must(std::fs::read_to_string(&out.stdout.path), "read stdout");
    assert!(
        stdout.contains("cancel-flush"),
        "cancel flush marker lost on truncation"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Regression: a `LowDisk` run that also writes past `max_raw_bytes`
/// during escalation must keep `LimitReason::LowDisk`, mark
/// `raw_truncated`, record `overshoot_bytes > 0`, and preserve the
/// flushed tail. Fails before fix: `overshoot_bytes` was 0 and tail
/// was discarded.
#[test]
fn low_disk_over_cap_records_overshoot_and_preserves_tail() {
    let _g = serial();
    let dir = tempdir("lowdiskcap");
    // Measure current free space so LowDisk does not fire at t=0
    // before the child installs its SIGINT trap; the child then
    // appends 4 MiB chunks to a file on disk (not in raw stdout/stderr,
    // up to 64 MiB) until it crosses the floor, so concurrent frees by
    // other processes on a shared disk cannot keep it above, triggering
    // LowDisk while the trap is live; it flushes 1.5 MB + marker during
    // the SIGINT grace window.
    let st = must(rustix::fs::statvfs(&dir), "statvfs");
    let frsize = if st.f_frsize == 0 {
        st.f_bsize
    } else {
        st.f_frsize
    };
    let free_now = st.f_bavail.saturating_mul(frsize);
    let eater = dir.join("disk_eater.bin");
    let script = format!(
        "trap 'head -c 1500000 /dev/zero | tr \"\\0\" \"D\"; echo lowdisk-flush; exit 0' INT; \
         i=0; while [ $i -lt 16 ]; do head -c 4194304 /dev/zero >> {}; i=$((i+1)); sleep 0.1; done; \
         while :; do sleep 0.05; done",
        eater.display()
    );
    let mut spec = sh_spec(&script, &dir);
    // The INT trap flushes 1.5 MB before exiting; a 300 ms grace let
    // SIGTERM cut it short on a loaded host. The trap exits as soon
    // as it is done, so a long grace costs nothing when it is fast.
    spec.grace = Grace::new(Duration::from_secs(120));
    spec.wall = Duration::from_secs(30);
    spec.min_free_bytes = free_now.saturating_sub(8 * 1024 * 1024);
    spec.max_raw_bytes = 1024 * 1024;
    let out = run(&spec, &dir);
    assert_eq!(out.exit, ExitKind::OutputLimit);
    assert_eq!(out.limit_reason, Some(LimitReason::LowDisk));
    assert!(
        out.raw_truncated,
        "over-cap low_disk must mark raw_truncated"
    );
    assert!(
        out.overshoot_bytes > 0,
        "over-cap low_disk must record overshoot_bytes, got {}",
        out.overshoot_bytes
    );
    assert!(out.stdout.bytes <= spec.max_raw_bytes);
    let stdout = must(std::fs::read_to_string(&out.stdout.path), "read stdout");
    assert!(
        stdout.contains("lowdisk-flush"),
        "low_disk flush marker lost on truncation"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
