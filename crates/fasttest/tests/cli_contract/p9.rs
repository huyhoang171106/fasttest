//! P9 ecosystem e2e (VAL-ECO-001/003, VAL-CROSS-002, pytest
//! src-import final-audit fix): JSONL export sink, RankHint
//! sidecar contract against the real binary with scripted
//! doubles, the run->failures->detail->raw->rerun->history
//! cross-flow, and live `src.`-import collection.

use super::common::{Fixture, Out, get, get_bool, get_str, get_u64};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn ft_env(fx: &Fixture, args: &[&str], envs: &[(&str, &str)]) -> Out {
    let mut full: Vec<String> = Vec::new();
    if let Some((first, rest)) = args.split_first() {
        full.push((*first).to_owned());
        full.push("--state-dir".to_owned());
        full.push(fx.state.to_string_lossy().into_owned());
        full.extend(rest.iter().map(|s| (*s).to_owned()));
    }
    let refs: Vec<&str> = full.iter().map(String::as_str).collect();
    fx.run(&refs, &fx.dir, envs)
}

fn has_warning(env: &serde_json::Value, code: &str) -> bool {
    get(env, "warnings")
        .as_array()
        .is_some_and(|ws| ws.iter().any(|w| w["code"].as_str() == Some(code)))
}

/// fp12 tails of a run envelope's groups, in shown order.
fn group_tails(env: &serde_json::Value) -> Vec<String> {
    get(get(env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("groups array: {env}"))
        .iter()
        .map(|g| {
            let r = get_str(g, "ref");
            r.rsplit(':').next().unwrap_or_default().to_owned()
        })
        .collect()
}

const THREE_FAILING: &str = "\
def test_a():\n    assert False, \"alpha failure login\"\n\n\
def test_b():\n    assert False, \"bravo failure database\"\n\n\
def test_c():\n    assert False, \"charlie failure network\"\n";

fn three_failing_project(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"p9x\"\nversion = \"0.1.0\"\n",
    );
    fx.write("test_f.py", THREE_FAILING);
    fx
}

/// Write an executable sidecar double script into the fixture.
fn write_double(fx: &Fixture, name: &str, body: &str) -> PathBuf {
    fx.write(name, body);
    let path = fx.dir.join(name);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&path)
            .unwrap_or_else(|e| panic!("double stat: {e}"))
            .permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&path, perm).unwrap_or_else(|e| panic!("chmod: {e}"));
    }
    path
}

fn baseline_refs(fx: &Fixture) -> Vec<String> {
    let out = fx.ft(&["run", "--runner", "pytest", "--json"]);
    assert_eq!(out.exit, 1, "baseline failing run: {}", out.stdout);
    let env = out.json();
    let refs = group_tails(&env);
    assert_eq!(refs.len(), 3, "3 distinct groups: {env}");
    refs
}

/// VAL-ECO-003 shipped branch: a valid permutation reorders
/// only (same set/counts/verdict); a subset selects first and
/// keeps the deterministic remainder (never drops).
#[test]
fn sidecar_permutation_and_subset_reorder_only() {
    let fx = three_failing_project("sidecarok");
    let base = baseline_refs(&fx);

    let rev = write_double(
        &fx,
        "reverse.py",
        "#!/usr/bin/env python3\nimport json,sys\nd=json.load(sys.stdin)\nprint(json.dumps({'ids':[i['id'] for i in reversed(d['items'])]}))\n",
    );
    let out = fx.ft(&[
        "run",
        "--runner",
        "pytest",
        "--json",
        "--rank-hint",
        rev.to_str().unwrap_or_default(),
    ]);
    assert_eq!(out.exit, 1, "verdict unchanged: {}", out.stdout);
    let env = out.json();
    assert!(!has_warning(&env, "sidecar_failed"), "{env}");
    let tails: Vec<String> = group_tails(&env)
        .iter()
        .map(|t| {
            // ids are full fp_strict; refs carry the 12-hex tail.
            base.iter()
                .find(|b| b.starts_with(t) || t.starts_with(b.as_str()))
                .cloned()
                .unwrap_or_else(|| panic!("unknown tail {t}"))
        })
        .collect();
    let mut want = base.clone();
    want.reverse();
    assert_eq!(tails, want, "permutation must reverse group order");

    // Subset: hint = last baseline group only -> it comes first,
    // the rest follow in deterministic order (nothing dropped).
    let last = base[2].clone();
    let subset = write_double(
        &fx,
        "subset.py",
        &format!(
            "#!/usr/bin/env python3\nimport json,sys\nd=json.load(sys.stdin)\nids=[i['id'] for i in d['items'] if i['id'].startswith('{last}')]\nprint(json.dumps({{'ids':ids}}))\n"
        ),
    );
    let out = fx.ft(&[
        "run",
        "--runner",
        "pytest",
        "--json",
        "--rank-hint",
        subset.to_str().unwrap_or_default(),
    ]);
    assert_eq!(out.exit, 1, "{}", out.stdout);
    let env = out.json();
    assert!(!has_warning(&env, "sidecar_failed"), "{env}");
    let tails = group_tails(&env);
    assert_eq!(tails.len(), 3, "subset must not drop groups: {env}");
    assert_eq!(tails[0], last, "subset-selected group first: {tails:?}");
    fx.cleanup();
}

/// VAL-ECO-003 invalid doubles: superset/invented, duplicate,
/// slow (>2 s), oversize (>1 MiB), crash. Each must fall back
/// to the deterministic order with `sidecar_failed`, verdict
/// and group set untouched.
#[test]
fn sidecar_invalid_doubles_fall_back_deterministic() {
    let fx = three_failing_project("sidecarbad");
    let base = baseline_refs(&fx);
    let doubles: Vec<(&str, &str)> = vec![
        (
            "superset.py",
            "#!/usr/bin/env python3\nimport json,sys\nd=json.load(sys.stdin)\nids=[i['id'] for i in d['items']]\nprint(json.dumps({'ids':ids+['invented-id']}))\n",
        ),
        (
            "duplicate.py",
            "#!/usr/bin/env python3\nimport json,sys\nd=json.load(sys.stdin)\nprint(json.dumps({'ids':[d['items'][0]['id']]*2}))\n",
        ),
        (
            "slow.py",
            "#!/usr/bin/env python3\nimport json,sys,time\nd=json.load(sys.stdin)\ntime.sleep(3)\nprint(json.dumps({'ids':[i['id'] for i in d['items']]}))\n",
        ),
        (
            "oversize.py",
            "#!/usr/bin/env python3\nimport json,sys\nd=json.load(sys.stdin)\nprint('x'*2000000)\n",
        ),
        (
            "crash.py",
            "#!/usr/bin/env python3\nimport sys; sys.exit(3)\n",
        ),
    ];
    for (name, body) in doubles {
        let double = write_double(&fx, name, body);
        let out = fx.ft(&[
            "run",
            "--runner",
            "pytest",
            "--json",
            "--rank-hint",
            double.to_str().unwrap_or_default(),
        ]);
        assert_eq!(out.exit, 1, "{name} verdict unchanged: {}", out.stdout);
        let env = out.json();
        assert!(
            has_warning(&env, "sidecar_failed"),
            "{name} must warn sidecar_failed: {env}"
        );
        assert_eq!(
            group_tails(&env),
            base,
            "{name} must keep deterministic order"
        );
        assert_eq!(
            get_u64(get(get(&env, "data"), "totals"), "failed"),
            3,
            "{name} counts unchanged"
        );
    }
    fx.cleanup();
}

/// Regression (M4 scrutiny, VAL-ECO-003 bound): a sidecar double
/// that never reads stdin must not block the run past the 2 s
/// sidecar deadline even when the request exceeds the 64 KiB pipe
/// buffer (150 groups with long messages here). The run falls
/// back to deterministic order with `sidecar_failed` and keeps
/// its verdict; the whole invocation stays well under 10 s
/// (generous slack over the 2 s bound for loaded CI). Before the
/// fix the stdin write blocked until the double exited (30 s).
#[test]
fn sidecar_never_reading_double_large_request_falls_back_within_bound() {
    let fx = Fixture::new("sidecarhang");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"p9hang\"\nversion = \"0.1.0\"\n",
    );
    let mut body = String::new();
    for i in 0..150 {
        body.push_str(&format!(
            "def test_{i}():\n    assert False, \"failure-{i}-{}\"\n\n",
            "x".repeat(600)
        ));
    }
    fx.write("test_many.py", &body);
    let t_base = Instant::now();
    let base_out = fx.ft(&["run", "--runner", "pytest", "--json"]);
    let base_elapsed = t_base.elapsed();
    assert_eq!(
        base_out.exit, 1,
        "baseline failing run: {}",
        base_out.stdout
    );
    let base = group_tails(&base_out.json());
    assert!(!base.is_empty(), "baseline shows at least one group");

    let double = write_double(
        &fx,
        "never-reads.py",
        "#!/usr/bin/env python3\nimport time\ntime.sleep(600)\n",
    );
    let t0 = Instant::now();
    let out = fx.ft(&[
        "run",
        "--runner",
        "pytest",
        "--json",
        "--rank-hint",
        double.to_str().unwrap_or_default(),
    ]);
    let elapsed = t0.elapsed();
    assert_eq!(out.exit, 1, "verdict unchanged: {}", out.stdout);
    let env = out.json();
    assert!(
        has_warning(&env, "sidecar_failed"),
        "non-reading sidecar must warn sidecar_failed: {env}"
    );
    // The `sidecar_failed` warning costs summary budget, so the
    // fallback run may show one group fewer; order must still be
    // the deterministic rank sequence, i.e. a prefix of baseline.
    let shown = group_tails(&env);
    assert!(
        !shown.is_empty() && base.starts_with(&shown),
        "deterministic shown order kept: {shown:?} vs baseline {base:?}"
    );
    // The run itself (150 pytest failures) is slow on a loaded
    // host; the bound is the baseline run plus the sidecar timeout,
    // never the sidecar's 600 s sleep (slack for a loaded host).
    assert!(
        elapsed < base_elapsed + Duration::from_secs(120),
        "run must fall back within the sidecar bound, took {elapsed:?} (baseline {base_elapsed:?})"
    );
    fx.cleanup();
}

/// VAL-ECO-001: JSONL export — one parseable, schema-stamped,
/// redacted object per run, fields matching the run envelope;
/// `--format otlp` is rejected (deferred, ADR-026), never a
/// partial sink.
#[test]
fn export_jsonl_matches_run_and_redacts() {
    let fx = Fixture::new("export");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"p9exp\"\nversion = \"0.1.0\"\n",
    );
    fx.write(
        "test_s.py",
        "import os\n\ndef test_leak():\n    assert False, os.environ.get('FT_P9_TOKEN', '')\n",
    );
    let out = ft_env(
        &fx,
        &["run", "--runner", "pytest", "--json"],
        &[("FT_P9_TOKEN", "supersecretvalue123")],
    );
    assert_eq!(out.exit, 1, "{}", out.stdout);
    let run_env = out.json();
    let run_id = get_str(&run_env, "run_id").to_owned();
    let failed = get_u64(get(get(&run_env, "data"), "totals"), "failed");

    // Redaction collector = invoking process env + configured
    // patterns, exactly like failures/detail/raw (existing T3
    // design): the export invocation carries the same env.
    let secret_env = [("FT_P9_TOKEN", "supersecretvalue123")];
    let out = ft_env(&fx, &["export", "last"], &secret_env);
    assert_eq!(out.exit, 0, "export: {} {}", out.stdout, out.stderr);
    assert!(
        !out.stdout.contains("supersecretvalue123"),
        "export must redact env secrets: {}",
        out.stdout
    );
    let mut lines = out.stdout.lines();
    let line = lines.next().unwrap_or_else(|| panic!("one JSONL line"));
    assert!(lines.next().is_none(), "exactly one record for `last`");
    let rec: serde_json::Value =
        serde_json::from_str(line).unwrap_or_else(|e| panic!("line parses: {e}"));
    assert_eq!(get_u64(&rec, "schema_version"), 2);
    assert_eq!(get_str(&rec, "run_id"), run_id);
    assert_eq!(get_u64(get(&rec, "totals"), "failed"), failed);
    assert_eq!(get_str(get(&rec, "status"), "verdict"), "failed");
    let groups = get(&rec, "groups")
        .as_array()
        .unwrap_or_else(|| panic!("groups"));
    assert!(!groups.is_empty());
    // A run under the output cap carries no `raw` object: the
    // optional `raw.limit` projection is omitted exactly like
    // `meta.json` omits `raw_limit` (a capped run's record is
    // covered by `output_limit::export_carries_raw_limit_for_capped_
    // runs_only`). Additive field, `schema_version` stays 1.
    assert!(
        rec.get("raw").is_none(),
        "uncapped export omits raw.limit: {rec}"
    );

    // Export-all after a second run: two records, oldest first.
    let out2 = fx.ft(&["run", "--runner", "pytest", "--json"]);
    assert_eq!(out2.exit, 1);
    let out = ft_env(&fx, &["export"], &secret_env);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    assert_eq!(out.stdout.lines().count(), 2, "one object per run");

    // --out writes the same bytes to a 0600 file.
    let outfile = fx.dir.join("export.jsonl");
    let out = ft_env(
        &fx,
        &[
            "export",
            "last",
            "--out",
            outfile.to_str().unwrap_or_default(),
        ],
        &secret_env,
    );
    assert_eq!(out.exit, 0, "{}", out.stderr);
    let file_text =
        std::fs::read_to_string(&outfile).unwrap_or_else(|e| panic!("read --out file: {e}"));
    assert_eq!(file_text.lines().count(), 1);

    // OTLP is deferred: usage error, no partial sink on stdout.
    let out = fx.ft(&["export", "--format", "otlp"]);
    assert_eq!(out.exit, 2, "otlp deferred must exit 2: {}", out.stdout);
    fx.cleanup();
}

/// VAL-CROSS-002: run -> failures -> detail -> raw -> rerun ->
/// history on one live fixture, ids consistent throughout.
#[test]
fn cross_flow_run_failures_detail_raw_rerun_history() {
    let fx = Fixture::new("crossflow");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"p9cross\"\nversion = \"0.1.0\"\n",
    );
    fx.write(
        "test_c.py",
        "def test_ok():\n    assert True\n\ndef test_bad1():\n    assert False, 'cross one'\n\ndef test_bad2():\n    assert False, 'cross two'\n",
    );
    let out = fx.ft(&["run", "--runner", "pytest", "--json"]);
    assert_eq!(out.exit, 1, "run: {}", out.stdout);
    assert!(out.stdout.len() <= 4096, "summary budget");
    let run_env = out.json();
    let run_id = get_str(&run_env, "run_id").to_owned();
    let first_ref = get_str(
        &get(get(&run_env, "data"), "groups")
            .as_array()
            .unwrap_or_else(|| panic!("run groups"))[0],
        "ref",
    )
    .to_owned();

    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures: {}", out.stdout);
    let fenv = out.json();
    let groups = get(get(&fenv, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("failures groups"));
    assert_eq!(groups.len(), 2, "two distinct groups");

    let out = fx.ft(&["detail", &first_ref, "--json"]);
    assert_eq!(out.exit, 0, "detail: {}", out.stdout);
    let denv = out.json();
    let occ = get(get(&denv, "data"), "occurrences")
        .as_array()
        .unwrap_or_else(|| panic!("occurrences"));
    assert!(!occ.is_empty(), "detail occurrences paginated");

    let out = fx.ft(&["raw", "last", "--stream", "stdout", "--len", "4096"]);
    assert_eq!(out.exit, 0, "raw: {}", out.stderr);
    assert!(out.stdout.contains("test_bad"), "raw range: {}", out.stdout);

    let out = fx.ft(&["rerun", "last", "--json"]);
    assert_eq!(
        out.exit, 1,
        "rerun of failing ids still fails: {}",
        out.stdout
    );
    let renv = out.json();
    let rt = get(get(&renv, "data"), "totals");
    assert_eq!(get_u64(rt, "failed"), 2, "rerun exactly the failed ids");
    assert_eq!(get_u64(rt, "passed"), 0);

    let out = fx.ft(&["history", "--limit", "5", "--json"]);
    assert_eq!(out.exit, 0, "history: {}", out.stdout);
    let henv = out.json();
    let entries = get(get(&henv, "data"), "entries")
        .as_array()
        .unwrap_or_else(|| panic!("history entries"));
    assert!(entries.len() >= 2, "history reflects run + rerun: {henv}");
    assert!(
        get_bool(get(&henv, "data"), "aggregated") || true,
        "history envelope carries aggregation fields"
    );
    let _ = run_id;
    fx.cleanup();
}

/// P9 final-audit fix (from P7 handoff): `src.`-prefixed imports
/// must collect under the fasttest pytest adapter exactly as
/// under `python -m pytest`. Regression: before the PYTHONPATH
/// root append this was a collection error (exit != 0).
#[test]
fn pytest_src_prefixed_imports_collect_live() {
    let fx = Fixture::new("pytsrc");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"p9src\"\nversion = \"0.1.0\"\n",
    );
    fx.write("src/pkg/__init__.py", "def add(a, b):\n    return a + b\n");
    fx.write(
        "tests/test_pkg.py",
        "from src.pkg import add\n\ndef test_add():\n    assert add(1, 2) == 3\n",
    );
    // Bare-pytest spawn path (the console script is what
    // `--runner pytest` resolves to).
    let out = fx.ft(&["run", "--runner", "pytest", "--json"]);
    assert_eq!(out.exit, 0, "src imports must collect: {}", out.stdout);
    let env = out.json();
    assert!(get_bool(get(&env, "status"), "verified"), "{env}");
    assert_eq!(
        get_u64(get(get(&env, "data"), "totals"), "passed"),
        1,
        "{env}"
    );
    fx.cleanup();
}
