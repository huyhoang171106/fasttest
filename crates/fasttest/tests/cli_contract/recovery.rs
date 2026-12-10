//! VAL-STORE-003 and VAL-STORE-008 at the binary surface.
//!
//! (1) A supervisor killed mid-run leaves a stale `running` row. The
//! next *writer* invocation marks it `abandoned` (never inventing a
//! verdict/exit) and its envelope carries the `store_recovered`
//! warning with the reclaimed ids. Before the fix
//! `open_writer_store` discarded `recover_abandoned`'s return value,
//! so `warnings` was `[]`.
//!
//! (2) Mid-file corruption: a `state.db` whose SQLite header is intact
//! but whose pages are garbage (a torn write / partial disk failure)
//! used to escape the header sniff, so `reindex --json` exited 6
//! `internal` ("database disk image is malformed") and left the file
//! un-renamed and permanently broken. It is now a corruption event:
//! renamed to `state.db.corrupt-<ts>` and rebuilt from
//! `runs/*/meta.json`.

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::common::{Fixture, Out, bin_path, get, get_bool, get_str, get_u64};

fn has_warning(env: &serde_json::Value, code: &str) -> bool {
    get(env, "warnings")
        .as_array()
        .is_some_and(|ws| ws.iter().any(|w| w["code"].as_str() == Some(code)))
}

fn warning_ids(env: &serde_json::Value, code: &str) -> Vec<String> {
    get(env, "warnings")
        .as_array()
        .into_iter()
        .flatten()
        .filter(|w| w["code"].as_str() == Some(code))
        .filter_map(|w| w["ids"].as_array())
        .flatten()
        .filter_map(|id| id.as_str().map(ToOwned::to_owned))
        .collect()
}

/// One `fasttest` child with `--state-dir <fx.state>` injected after
/// the subcommand, so the test can kill the supervisor itself (the
/// CLI process is the recorded supervisor pid).
fn spawn_ft(fx: &Fixture, args: &[&str]) -> std::process::Child {
    let mut full: Vec<String> = Vec::new();
    if let Some((first, rest)) = args.split_first() {
        full.push((*first).to_owned());
        full.push("--state-dir".to_owned());
        full.push(fx.state.to_string_lossy().into_owned());
        full.extend(rest.iter().map(|s| (*s).to_owned()));
    }
    Command::new(bin_path())
        .args(&full)
        .current_dir(&fx.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn fasttest {full:?}: {e}"))
}

fn wrap_ft(fx: &Fixture, script: &str) -> Out {
    fx.ft(&["wrap", "--json", "--", "sh", "-c", script])
}

/// Kill a pid recorded by a fixture (the wrap child), ignoring an
/// already-gone process.
fn kill_recorded(path: &std::path::Path) {
    if let Ok(text) = std::fs::read_to_string(path)
        && let Ok(pid) = text.trim().parse::<u32>()
    {
        let _ = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[test]
fn killed_supervisor_run_is_abandoned_and_next_writer_warns_store_recovered() {
    let fx = Fixture::new("recovery");
    let child_pid = fx.dir.join("child.pid");
    // The wrap child records its pid then blocks, so the supervisor
    // stays mid-run until the test kills it.
    let mut supervisor = spawn_ft(
        &fx,
        &["wrap", "--", "sh", "-c", "echo $$ > child.pid; sleep 60"],
    );

    // The row exists before the child is spawned: the pid file
    // appears only after `begin_run` inserted the `running` row.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !child_pid.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(child_pid.is_file(), "wrap child never started");

    // While the run is in flight the store already answers: the run
    // is queryable and phase is `running` (no verdict).
    let in_flight = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(in_flight.exit, 0, "in-flight read: {}", in_flight.stdout);
    let in_flight_env = in_flight.json();
    let killed_id = get_str(&in_flight_env, "run_id").to_owned();
    assert_eq!(
        get_str(get(&in_flight_env, "status"), "phase"),
        "running",
        "row must be present and running before spawn completes: {in_flight_env}"
    );

    // Kill the supervisor hard: no completion, so the row stays
    // `running` with a dead supervisor pid.
    supervisor
        .kill()
        .unwrap_or_else(|e| panic!("kill supervisor: {e}"));
    let _ = supervisor.wait();
    kill_recorded(&child_pid);

    // A reader does not recover; the row is still running.
    let reader = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(reader.exit, 0);
    assert_eq!(
        get_str(get(&reader.json(), "status"), "phase"),
        "running",
        "read-only commands never recover (only writers do)"
    );

    // The next *writer* recovers the stale row and says so.
    let second = wrap_ft(&fx, "exit 0");
    assert_eq!(second.exit, 7, "wrap pass unverified: {}", second.stdout);
    let second_env = second.json();
    assert!(
        has_warning(&second_env, "store_recovered"),
        "recovering writer must warn store_recovered: {second_env}"
    );
    assert_eq!(
        warning_ids(&second_env, "store_recovered"),
        vec![killed_id.clone()],
        "warning carries the abandoned run id: {second_env}"
    );

    // Recovery is one-shot: the following writer has nothing stale.
    let third = wrap_ft(&fx, "exit 0");
    assert_eq!(third.exit, 7);
    assert!(
        !has_warning(&third.json(), "store_recovered"),
        "recovery must not be re-reported once the row is abandoned"
    );

    // The abandoned run: no verdict, no exit invented.
    let abandoned = fx.ft(&["failures", &killed_id, "--json"]);
    assert_eq!(abandoned.exit, 0, "abandoned read: {}", abandoned.stdout);
    let env = abandoned.json();
    let status = get(&env, "status");
    assert_eq!(get_str(status, "phase"), "abandoned");
    assert!(
        status.get("verdict").is_none_or(serde_json::Value::is_null),
        "abandoned run must carry no verdict: {env}"
    );
    assert!(!get_bool(status, "verified"), "{env}");

    fx.cleanup();
}

/// Overwrite `offset` with 7 garbage bytes, keeping the 16-byte
/// SQLite header intact (the torn-page shape the header sniff
/// missed). The WAL is gone after a clean close, so only `state.db`
/// matters here.
fn corrupt_mid_file(state: &std::path::Path) {
    let db = state.join("state.db");
    assert!(db.is_file(), "state.db must exist before corrupting");
    let len = std::fs::metadata(&db)
        .unwrap_or_else(|e| panic!("stat {}: {e}", db.display()))
        .len();
    assert!(len > 4096 + 7, "db too small to hold a mid-file page");
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&db)
        .unwrap_or_else(|e| panic!("open {}: {e}", db.display()));
    use std::io::{Seek as _, SeekFrom};
    f.seek(SeekFrom::Start(4096))
        .unwrap_or_else(|e| panic!("seek: {e}"));
    f.write_all(&[0xde, 0xad, 0xbe, 0xef, 0x00, 0xff, 0xaa])
        .unwrap_or_else(|e| panic!("write: {e}"));
    f.sync_all().unwrap_or_else(|e| panic!("sync: {e}"));
    let header = std::fs::read(&db).unwrap_or_else(|e| panic!("read header: {e}"));
    assert_eq!(
        header.get(..16),
        Some(b"SQLite format 3\0".as_slice()),
        "the corruption must leave a valid SQLite header"
    );
}

fn corrupt_backups(state: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(state)
        .map(|rd| {
            rd.filter_map(std::result::Result::ok)
                .filter_map(|e| e.file_name().to_str().map(ToOwned::to_owned))
                .filter(|name| name.starts_with("state.db.corrupt-"))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn header_valid_mid_file_corruption_reindexes_losslessly() {
    let fx = Fixture::new("midfile-corrupt");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write(
        "test_mixed.py",
        "def test_ok():\n    assert True\n\ndef test_bad():\n    assert 1 == 2, \"boom\"\n",
    );
    let run = fx.ft(&["run", "--json"]);
    assert_eq!(run.exit, 1, "seed run: {}", run.stdout);
    let run_id = get_str(&run.json(), "run_id").to_owned();
    let before = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(before.exit, 0);
    let groups_before = get_u64(get(&before.json(), "data"), "groups_total");

    corrupt_mid_file(&fx.state);
    assert!(
        corrupt_backups(&fx.state).is_empty(),
        "nothing to rename before the recovery"
    );

    // Before the fix this exited 6 internal and left state.db broken.
    let reindex = fx.ft(&["reindex", "--json"]);
    assert_eq!(
        reindex.exit, 0,
        "mid-file corruption must reindex, not fail: {}",
        reindex.stdout
    );
    let env = reindex.json();
    let data = get(&env, "data");
    assert!(
        get_u64(data, "runs_indexed") >= 1,
        "meta.json rebuilt the runs: {env}"
    );
    let backup = get_str(data, "corrupt_backup");
    assert!(
        backup.contains("state.db.corrupt-"),
        "corrupt DB is renamed aside, never deleted: {env}"
    );
    assert!(
        std::path::Path::new(backup).is_file(),
        "renamed-aside file preserved: {backup}"
    );

    // The query surfaces are identical to pre-corruption.
    let after = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(after.exit, 0, "post-reindex read: {}", after.stdout);
    let after_env = after.json();
    assert_eq!(
        get_u64(get(&after_env, "data"), "groups_total"),
        groups_before,
        "reindex is lossless for a header-valid mid-file corruption"
    );
    let history = fx.ft(&["history", "--json"]);
    assert_eq!(
        history.exit, 0,
        "history after recovery: {}",
        history.stdout
    );
    let detail = fx.ft(&["failures", &run_id, "--json"]);
    assert_eq!(detail.exit, 0, "abandoned-run read: {}", detail.stdout);

    fx.cleanup();
}

#[test]
fn a_reader_on_a_mid_file_corrupt_db_names_reindex() {
    let fx = Fixture::new("midfile-reader");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let run = fx.ft(&["run", "--json"]);
    assert_eq!(run.exit, 0, "seed run: {}", run.stdout);

    corrupt_mid_file(&fx.state);

    // Read-only commands never rewrite the store; they must not
    // report a generic internal error with a nonsense hint either.
    let read = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(read.exit, 3, "corrupt read is infra: {}", read.stdout);
    let env = read.json();
    let error = get(&env, "error");
    assert_eq!(get_str(error, "code"), "store_unavailable", "{env}");
    assert!(
        get_str(error, "hint").contains("reindex"),
        "the hint names the recovery command: {env}"
    );

    // The reader left the corrupt file in place; the writer is what
    // recovers it (and there the DB is rebuilt from meta.json).
    let writer = fx.ft(&["gc", "--json"]);
    assert_eq!(
        writer.exit, 0,
        "writer recovers corruption: {}",
        writer.stdout
    );
    let after = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(
        after.exit, 0,
        "read after writer recovery: {}",
        after.stdout
    );

    fx.cleanup();
}

/// Seed `count` stale `running` rows in `fx.state` with a dead
/// supervisor pid so the next writer invocation recovers all of them
/// in one open (reproducing mass supervisor death in milliseconds).
fn seed_stale_running_rows(fx: &Fixture, count: usize) -> Vec<String> {
    let mut child = Command::new("sh")
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn dead pid helper: {e}"));
    let dead_pid = i64::from(child.id());
    let _ = child.wait();

    let store = fasttest_store::Store::open_writer(&fx.state)
        .unwrap_or_else(|e| panic!("open writer store: {e}"));
    let mut seeded = Vec::with_capacity(count);
    for i in 0..count {
        let new_run = fasttest_store::NewRun {
            scope_key: "seed-scope".to_owned(),
            parent_run_id: None,
            kind: "wrap".to_owned(),
            scope: fasttest_core::Scope::Full {
                reasons: vec![fasttest_core::Reason("seed".to_owned())],
            },
            framework: fasttest_core::Framework::Generic,
            invocation: fasttest_core::InvocationKind::Test,
            argv: vec!["sh".to_owned(), "-c".to_owned(), "exit 0".to_owned()],
            cwd: fx.dir.clone(),
            env_fp: "0".repeat(64),
            tool_versions: None,
            tree_hash: None,
            git_head: None,
            supervisor_pid: Some(dead_pid),
            recovered_runs: Vec::new(),
            started_at: Some(1_700_000_000_000 + i as i64),
        };
        let id = store
            .begin_run(new_run)
            .unwrap_or_else(|e| panic!("seed begin_run #{i}: {e}"));
        seeded.push(id.as_str().to_owned());
    }
    seeded
}

#[test]
fn store_recovered_warning_respects_summary_max_bytes_and_preserves_totals() {
    // Regression for scrutiny round-1 blocker:
    // 145 abandoned ids at default 4096 budget (measured 4699 B pre-fix)
    // and 40 abandoned ids at 1024 minimum budget (measured 1654 B pre-fix),
    // plus 145 ids at 1024 minimum budget.
    for (stale_count, budget) in [(145usize, 4096usize), (40, 1024), (145, 1024)] {
        let fx = Fixture::new(&format!("rec-budget-{stale_count}-{budget}"));
        fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
        fx.write(
            "test_fail.py",
            "def test_ok():\n    assert True\n\ndef test_boom():\n    assert 1 == 2, \"kaboom\"\n",
        );
        let seeded = seed_stale_running_rows(&fx, stale_count);

        let budget_s = budget.to_string();
        let out = fx.ft(&["run", "--json", "--summary-max-bytes", &budget_s]);
        assert_eq!(
            out.exit, 1,
            "failing pytest run ({stale_count} stale, budget {budget}): {}",
            out.stdout
        );

        let raw_bytes = out.stdout.trim_end_matches('\n').len();
        assert!(
            raw_bytes <= budget,
            "envelope ({raw_bytes} B) exceeded summary_max_bytes ({budget} B) \
             with {stale_count} recovered ids: {}",
            out.stdout
        );

        let env = out.json();
        let data = get(&env, "data");
        let totals = data.get("totals").unwrap_or_else(|| {
            panic!(
                "data.totals must never be dropped ({stale_count} stale, budget {budget}): {env}"
            )
        });
        assert_eq!(get_u64(totals, "passed"), 1, "{env}");
        assert_eq!(get_u64(totals, "failed"), 1, "{env}");
        assert!(
            data.get("duration_ms").is_some(),
            "data.duration_ms must be retained ({stale_count} stale, budget {budget}): {env}"
        );

        let rec = get(&env, "warnings")
            .as_array()
            .into_iter()
            .flatten()
            .find(|w| w["code"].as_str() == Some("store_recovered"))
            .unwrap_or_else(|| panic!("store_recovered warning missing: {env}"));
        assert_eq!(
            rec["count"].as_u64(),
            Some(stale_count as u64),
            "store_recovered must carry exact count: {rec}"
        );
        let ids = rec["ids"]
            .as_array()
            .unwrap_or_else(|| panic!("store_recovered.ids must be an array: {rec}"));
        assert!(ids.len() <= 5, "store_recovered.ids must be bounded: {rec}");
        let truncated = rec["truncated"]
            .as_u64()
            .unwrap_or_else(|| panic!("store_recovered.truncated must mark omitted ids: {rec}"));
        assert_eq!(
            ids.len() as u64 + truncated,
            stale_count as u64,
            "ids.len() + truncated must equal count: {rec}"
        );
        for id in ids {
            let s = id.as_str().unwrap_or_default();
            assert!(
                seeded.iter().any(|x| x == s),
                "sample id {s} must come from seeded abandoned runs"
            );
        }

        fx.cleanup();
    }
}
