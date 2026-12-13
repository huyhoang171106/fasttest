//! CLI contract tests (CONTRACTS §1/§2): help goldens, envelope
//! shapes, exit codes, read-command pagination, error matrix,
//! lifecycle (trust/reindex/doctor), config precedence. Driven
//! through the real binary in isolated state dirs.

mod agent;
mod cgroup;
mod common;
mod defects;
mod flaky;
mod history;
mod output_limit;
mod p9;
mod plugin;
mod recovery;
mod rerun;
mod selection;
mod tier2;

use common::{Fixture, Out, get, get_bool, get_str, get_u64, golden_path, run_pytest_fixture};
use std::collections::BTreeSet;

fn mask_value(value: &mut serde_json::Value, key: Option<&str>) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                mask_value(v, Some(k));
            }
        }
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                mask_value(item, key);
            }
        }
        serde_json::Value::String(s) => match key {
            Some("run_id" | "tree_hash" | "cluster_id") => *s = "MASKED".to_owned(),
            Some("message") => *s = "<message>".to_owned(),
            Some("ref") => {
                if let Some((_, tail)) = s.split_once(':') {
                    *s = format!("RUNPREFIX12C:{tail}");
                }
            }
            _ => {}
        },
        serde_json::Value::Number(n) => {
            if matches!(key, Some("duration_ms" | "stdout_bytes" | "stderr_bytes")) {
                *n = serde_json::Number::from(0);
            }
        }
        _ => {}
    }
}

#[test]
fn help_goldens_match() {
    let fx = Fixture::new("help");
    for (args, golden) in [
        (vec!["--help"], "help-main.txt"),
        (vec!["run", "--help"], "help-run.txt"),
        (vec!["verify", "--help"], "help-verify.txt"),
    ] {
        let out = fx.run(&args, &fx.dir, &[]);
        assert_eq!(out.exit, 0, "{args:?} stderr: {}", out.stderr);
        let want = std::fs::read_to_string(golden_path(golden))
            .unwrap_or_else(|e| panic!("read golden {golden}: {e}"));
        assert_eq!(out.stdout, want, "help golden {golden} drifted");
    }
    for cmd in [
        "wrap", "plan", "status", "trust", "cancel", "failures", "detail", "raw", "rerun",
        "history", "flaky", "gc", "reindex", "doctor", "export", "mcp",
    ] {
        let out = fx.run(&[cmd, "--help"], &fx.dir, &[]);
        assert_eq!(out.exit, 0, "{cmd} --help exit");
        assert!(
            out.stdout.contains(&format!("usage: fasttest {cmd}")),
            "{cmd} help lacks usage line: {}",
            out.stdout
        );
    }
    fx.cleanup();
}

#[test]
fn run_envelope_golden_and_invariants() {
    let fx = run_pytest_fixture("envelope");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "stderr: {}", out.stderr);
    assert!(
        out.stdout.len() <= 4096,
        "summary exceeds budget: {}",
        out.stdout.len()
    );
    let mut actual = out.json();
    assert_eq!(get_u64(&actual, "schema_version"), 2);
    assert_eq!(get_str(&actual, "command"), "run");
    let status = get(&actual, "status");
    assert_eq!(get_str(status, "phase"), "done");
    assert!(!get_bool(status, "verified"));
    assert_eq!(get_u64(status, "exit_code"), 1);
    let next = get(&actual, "next")
        .as_array()
        .unwrap_or_else(|| panic!("next not array"));
    assert!(!next.is_empty());
    assert!(next[0].is_object(), "next[0] must be an object (R4-C5)");
    mask_value(&mut actual, None);
    let golden_text = std::fs::read_to_string(golden_path("run-envelope.json"))
        .unwrap_or_else(|e| panic!("read golden: {e}"));
    let golden: serde_json::Value =
        serde_json::from_str(&golden_text).unwrap_or_else(|e| panic!("parse golden: {e}"));
    assert_eq!(actual, golden, "run envelope drifted from golden");
    fx.cleanup();
}

#[test]
fn verify_status_and_filtered_exits() {
    let fx = Fixture::new("verifystatus");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let out = fx.ft(&["verify", "--json"]);
    assert_eq!(out.exit, 0, "verify pass must exit 0: {}", out.stdout);
    let env = out.json();
    assert!(get_bool(get(&env, "status"), "verified"));

    let out = fx.ft(&["status", "--json"]);
    assert_eq!(out.exit, 0, "status at verified tree: {}", out.stdout);
    assert!(get_bool(get(&out.json(), "data"), "verified"));

    fx.append("test_ok.py", "\n# edit\n");
    let out = fx.ft(&["status", "--json"]);
    assert_eq!(out.exit, 7, "status after edit must exit 7: {}", out.stdout);
    let env = out.json();
    assert!(!get_bool(get(&env, "status"), "verified"));
    assert_eq!(get_u64(get(&env, "status"), "exit_code"), 7);

    // Filtered pass: ADR-031 scoped pass, exit 0, JSON verified:false.
    // --allow-unverified stays zeroed for Filtered (it changes nothing).
    let out = fx.ft(&["run", "--json", "--", "test_ok.py::test_ok"]);
    assert_eq!(out.exit, 0, "filtered pass: {}", out.stdout);
    let env = out.json();
    assert!(!get_bool(get(&env, "status"), "verified"));
    assert_eq!(
        get_str(get(get(&env, "status"), "scope"), "kind"),
        "filtered"
    );

    let out = fx.ft(&[
        "run",
        "--json",
        "--allow-unverified",
        "--",
        "test_ok.py::test_ok",
    ]);
    assert_eq!(
        out.exit, 0,
        "allow-unverified changes nothing on a scoped pass: {}",
        out.stdout
    );
    let env = out.json();
    assert!(!get_bool(get(&env, "status"), "verified"));

    // --allow-unverified rejected on verify and status.
    for args in [
        vec!["verify", "--json", "--allow-unverified"],
        vec!["status", "--json", "--allow-unverified"],
    ] {
        let out = fx.ft(&args);
        assert_eq!(out.exit, 2, "{args:?} must reject: {}", out.stdout);
        let env = out.json();
        assert_eq!(get_str(get(&env, "error"), "code"), "usage");
    }
    fx.cleanup();
}

#[test]
fn status_multi_suite_requires_every_configured_suite() {
    // Regression (scrutiny round 1, VAL-CLI-007 false green): with
    // two configured suites, an unscoped `status` must derive its
    // required scopes from `fasttest.toml` `[suites]`, not from the
    // frameworks seen in past runs. Verifying only one suite (both
    // suites here are pytest, so a framework-derived required set
    // collapses to just {pytest}) must NOT turn status green.
    let fx = Fixture::new("twosuite");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write(
        "fasttest.toml",
        "[suites.alpha]\nargv = [\"python3\", \"-m\", \"pytest\", \"-q\", \"test_alpha.py\"]\n\n\
         [suites.beta]\nargv = [\"python3\", \"-m\", \"pytest\", \"-q\", \"test_beta.py\"]\n",
    );
    fx.write("test_alpha.py", "def test_alpha():\n    assert True\n");
    fx.write("test_beta.py", "def test_beta():\n    assert True\n");

    // No runs yet: unverified.
    let out = fx.ft(&["status", "--json"]);
    assert_eq!(out.exit, 7, "fresh two-suite status: {}", out.stdout);

    // Verify only alpha: unscoped status must stay 7 (beta never ran).
    let out = fx.ft(&["verify", "--suite", "alpha", "--json"]);
    assert_eq!(out.exit, 0, "verify --suite alpha: {}", out.stdout);
    assert!(get_bool(get(&out.json(), "status"), "verified"));
    let out = fx.ft(&["status", "--json"]);
    assert_eq!(
        out.exit, 7,
        "status with only alpha verified must exit 7: {}",
        out.stdout
    );
    let env = out.json();
    assert!(!get_bool(get(&env, "data"), "verified"));
    assert!(!get_bool(get(&env, "status"), "verified"));
    assert_eq!(get_u64(get(&env, "status"), "exit_code"), 7);
    let suites = get(get(&env, "data"), "suites")
        .as_array()
        .unwrap_or_else(|| panic!("status data.suites missing: {env}"));
    let by_suite: std::collections::BTreeMap<&str, bool> = suites
        .iter()
        .map(|s| (get_str(s, "suite"), get_bool(s, "verified")))
        .collect();
    assert_eq!(by_suite.get("alpha"), Some(&true), "suites: {suites:?}");
    assert_eq!(by_suite.get("beta"), Some(&false), "suites: {suites:?}");

    // Scoped status for alpha alone is green; beta alone is not.
    let out = fx.ft(&["status", "--suite", "alpha", "--json"]);
    assert_eq!(out.exit, 0, "status --suite alpha: {}", out.stdout);
    let out = fx.ft(&["status", "--suite", "beta", "--json"]);
    assert_eq!(out.exit, 7, "status --suite beta: {}", out.stdout);

    // Verify beta too: now every configured suite is verified here.
    let out = fx.ft(&["verify", "--suite", "beta", "--json"]);
    assert_eq!(out.exit, 0, "verify --suite beta: {}", out.stdout);
    let out = fx.ft(&["status", "--json"]);
    assert_eq!(
        out.exit, 0,
        "status with both suites verified: {}",
        out.stdout
    );
    let env = out.json();
    assert!(get_bool(get(&env, "data"), "verified"));
    assert!(get_bool(get(&env, "status"), "verified"));

    // A tree edit invalidates both suite verifications.
    fx.append("test_alpha.py", "\n# edit\n");
    let out = fx.ft(&["status", "--json"]);
    assert_eq!(out.exit, 7, "status after edit: {}", out.stdout);
    assert!(!get_bool(get(&out.json(), "data"), "verified"));
    fx.cleanup();
}

#[test]
fn wrap_always_unverified_and_plugin_guards() {
    let fx = Fixture::new("wrap");
    let out = fx.ft(&["wrap", "--json", "--", "sh", "-c", "exit 0"]);
    assert_eq!(out.exit, 7, "wrap pass: {}", out.stdout);
    let env = out.json();
    assert_eq!(get_str(get(get(&env, "status"), "scope"), "kind"), "wrap");
    assert!(!get_bool(get(&env, "status"), "verified"));

    // verify rejects --plugin; run --plugin loads the P5 reporter
    // plugin, so a pass is unverified (V1 plugin conjunct) and
    // exits 7 with no plugin_failed warning (ADR-017).
    let out = fx.ft(&["verify", "--json", "--plugin"]);
    assert_eq!(out.exit, 2, "verify --plugin: {}", out.stdout);
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let out = fx.ft(&["run", "--json", "--plugin"]);
    assert_eq!(out.exit, 7, "run --plugin pass: {}", out.stdout);
    let env = out.json();
    assert!(!get_bool(get(&env, "status"), "verified"));
    let warnings = get(&env, "warnings")
        .as_array()
        .unwrap_or_else(|| panic!("warnings not array"));
    assert!(
        !warnings
            .iter()
            .any(|w| w["code"].as_str() == Some("plugin_failed")),
        "plugin loaded cleanly, no plugin_failed expected: {warnings:?}"
    );
    fx.cleanup();
}

#[test]
fn failures_detail_raw_pagination_and_redaction() {
    let fx = Fixture::new("paging");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    let mut body = String::new();
    for i in 0..5 {
        body.push_str(&format!(
            "def test_{i}():\n    assert {i} == 99, \"boom {i}\"\n\n"
        ));
    }
    fx.write("test_many.py", &body);
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "run: {}", out.stdout);
    let run_id = get_str(&out.json(), "run_id").to_owned();

    // failures pagination: disjoint pages, union == groups_total.
    let mut seen_refs: BTreeSet<String> = BTreeSet::new();
    let mut total = 0u64;
    for page in 1..=10u64 {
        let out = fx.ft(&["failures", "last", "--json", "--page", &page.to_string()]);
        assert_eq!(out.exit, 0, "page {page}: {}", out.stdout);
        let env = out.json();
        let data = get(&env, "data");
        total = get_u64(data, "groups_total");
        let groups = get(data, "groups")
            .as_array()
            .unwrap_or_else(|| panic!("groups array"));
        if groups.is_empty() {
            break;
        }
        for g in groups {
            let reference = get_str(g, "ref").to_owned();
            assert!(seen_refs.insert(reference), "group repeated across pages");
        }
    }
    assert_eq!(
        seen_refs.len() as u64,
        total,
        "union of pages != groups_total"
    );
    assert!(total >= 3, "expected multi-group fixture, got {total}");
    let out = fx.ft(&["failures", "last", "--json", "--page", "999"]);
    assert_eq!(out.exit, 0);
    assert_eq!(get_u64(get(&out.json(), "data"), "groups_total"), total);
    let out = fx.ft(&["failures", "last", "--json", "--page", "0"]);
    assert_eq!(out.exit, 2, "page 0 must be a usage error");

    // detail via 6-char run prefix + fp12 (parser accepts >= 6).
    let first_ref = seen_refs
        .iter()
        .next()
        .unwrap_or_else(|| panic!("no refs"))
        .clone();
    let (run_prefix, fp) = first_ref
        .split_once(':')
        .unwrap_or_else(|| panic!("ref shape {first_ref}"));
    let short_ref = format!("{}:{fp}", &run_prefix[..6]);
    let out = fx.ft(&["detail", &short_ref, "--json", "--limit", "1"]);
    assert_eq!(out.exit, 0, "detail with 6-char prefix: {}", out.stdout);
    let env = out.json();
    let data = get(&env, "data");
    let total_occ = get_u64(data, "total");
    assert_eq!(get_u64(data, "offset"), 0);
    let occ = get(data, "occurrences")
        .as_array()
        .unwrap_or_else(|| panic!("occurrences"));
    assert_eq!(occ.len() as u64, total_occ.min(1));
    for field in [
        "cluster_siblings",
        "history",
        "snippet",
        "fingerprint_inputs",
    ] {
        assert!(data.get(field).is_some(), "detail missing {field}");
    }
    for occ in occ {
        for field in ["test", "params", "raw_span", "frames"] {
            assert!(occ.get(field).is_some(), "occurrence missing {field}");
        }
    }
    // Bad group ref: group_not_found path (valid run, unknown fp).
    let bad_ref = format!("{}:000000000000", &run_prefix[..12]);
    let out = fx.ft(&["detail", &bad_ref, "--json"]);
    assert_eq!(out.exit, 2, "bad fp: {}", out.stdout);
    let env = out.json();
    assert_eq!(get_str(get(&env, "error"), "code"), "group_not_found");
    assert!(!get_str(get(&env, "error"), "hint").is_empty());

    // raw: exact slice (no secrets planted -> redacted == raw bytes),
    // bounds, and run ref by prefix of run_id.
    let raw_path = fx.state.join("workspaces").join("x");
    let _ = raw_path;
    let out = fx.ft(&[
        "raw",
        &run_id[..8],
        "--stream",
        "stdout",
        "--offset",
        "0",
        "--len",
        "10",
        "--json",
    ]);
    assert_eq!(out.exit, 0, "raw: {}", out.stdout);
    let env = out.json();
    let data = get(&env, "data");
    assert_eq!(get_u64(data, "len"), 10);
    assert_eq!(get_str(data, "content").len(), 10);
    let out = fx.ft(&[
        "raw", "last", "--stream", "stdout", "--len", "65537", "--json",
    ]);
    assert_eq!(out.exit, 2, "len>65536 must be usage: {}", out.stdout);
    let out = fx.ft(&[
        "raw", "last", "--stream", "stdout", "--offset", "999999", "--json",
    ]);
    assert_eq!(out.exit, 0, "offset past EOF: {}", out.stdout);
    assert_eq!(get_u64(get(&out.json(), "data"), "len"), 0);
    fx.cleanup();
}

#[test]
fn failures_index_keeps_long_test_labels_short() {
    // Live A/B trace (ADR-036): vitest describe chains made labels about
    // 200 chars, so one page held 3 groups. The index keeps label tails.
    let fx = Fixture::new("failures-labels");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    let long = "very_long_describe_chain_segment_".repeat(6);
    let mut body = String::new();
    for i in 0..12 {
        body.push_str(&format!(
            "\ndef test_{long}{i}():\n    assert {i} == -1, 'distinct_{i}'\n"
        ));
    }
    fx.write("test_labels.py", &body);
    assert_eq!(fx.ft(&["run", "--json"]).exit, 1);
    let env = fx.ft(&["failures", "last", "--json"]).json();
    let data = get(&env, "data");
    assert!(get_u64(data, "groups_shown") >= 10, "{env}");
    let groups = get(data, "groups")
        .as_array()
        .unwrap_or_else(|| panic!("{env}"));
    for g in groups {
        for t in get(g, "tests").as_array().into_iter().flatten() {
            let label = t.as_str().unwrap_or_default();
            assert!(label.chars().count() <= 100, "label not capped: {label}");
        }
    }
    let reference = get_str(&groups[0], "ref").to_owned();
    let detail = fx.ft(&["detail", &reference, "--json"]);
    assert!(
        detail.stdout.contains(&long),
        "detail keeps the full label: {}",
        detail.stdout
    );
    fx.cleanup();
}

#[test]
fn failures_text_names_the_next_page() {
    // Live A/B trace (ADR-036): agents saw "groups 50 (page 1)" with 11
    // rows, assumed the list was complete, and spent ~10 turns digging
    // through raw output. The text page must say how to get the rest.
    let fx = Fixture::new("failures-pages");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    let mut body = String::new();
    for i in 0..90 {
        body.push_str(&format!(
            "\ndef test_case_{i}():\n    assert {i} == -1, 'distinct_{i}'\n"
        ));
    }
    fx.write("test_pages.py", &body);
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "run: {}", out.stdout);
    let env = fx.ft(&["failures", "last", "--json"]).json();
    let data = get(&env, "data");
    let pages = get_u64(data, "groups_total").div_ceil(get_u64(data, "page_size"));
    assert!(pages >= 2, "fixture must span pages: {env}");

    let first = fx.ft(&["failures", "last"]);
    assert!(
        first.stdout.contains(&format!(
            "page 1/{pages}: next `fasttest failures --page 2`"
        )),
        "{}",
        first.stdout
    );
    let last = fx.ft(&["failures", "last", "--page", &pages.to_string()]);
    assert!(
        !last.stdout.contains("next `fasttest failures"),
        "{}",
        last.stdout
    );
    fx.cleanup();
}

#[test]
fn failures_pages_fold_one_thrown_error_and_every_page_fits() {
    // Live A/B trace (immer, cmp2): 29 of 83 groups were one thrown
    // `Got '[object Set]'` error at 29 test sites; the agent paged 6
    // pages. The text folds such a throw across sites, and each later
    // page (which folds less than page 1) must still fit 4 KiB.
    let fx = Fixture::new("failures-thrown-fold");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    let mut body = String::new();
    for i in 0..40 {
        body.push_str(&format!(
            "\ndef test_thrown_{i}():\n    raise ValueError('produce can only be called on draftable things')\n"
        ));
    }
    for i in 0..60 {
        body.push_str(&format!(
            "\ndef test_case_{i}_with_a_fairly_long_name():\n    assert {i} == -1, 'distinct_{i}'\n"
        ));
    }
    fx.write("test_pages.py", &body);
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "run: {}", out.stdout);
    let first = fx.ft(&["failures", "last"]);
    assert!(
        first.stdout.contains("(+39 similar at 40 sites)"),
        "{}",
        first.stdout
    );
    let env = fx.ft(&["failures", "last", "--json"]).json();
    let data = get(&env, "data");
    let pages = get_u64(data, "groups_total").div_ceil(get_u64(data, "page_size"));
    for p in 1..=pages {
        let page = fx.ft(&["failures", "last", "--page", &p.to_string()]);
        assert!(page.stdout.len() <= 4096, "page {p}: {}", page.stdout.len());
    }
    fx.cleanup();
}

#[test]
fn failures_text_page_is_sized_by_the_text_it_prints() {
    // Live A/B trace (run 8, httpx): pages were sized by the JSON view
    // (five ~100-char test labels each, ~10 groups per 4 KiB), but the
    // text page prints one short row per group. The agent paged 5
    // times through 200-800 byte pages to see 50 groups.
    let fx = Fixture::new("failures-text-pages");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    let mut body = String::from("import pytest\n");
    for i in 0..24 {
        body.push_str(&format!(
            "\n@pytest.mark.parametrize('case_with_a_long_parameter_label', range(5))\n\
             def test_group_{i}_with_a_fairly_long_name(case_with_a_long_parameter_label):\n    \
             assert {i} == -1, 'distinct_{i}'\n"
        ));
    }
    fx.write("test_pages.py", &body);
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "run: {}", out.stdout);
    let env = fx.ft(&["failures", "last", "--json"]).json();
    let data = get(&env, "data");
    // 24 causes x 5 parametrized groups; the text folds each cause's
    // groups into one row, so all 120 fit one page (pre-fix: 12).
    assert_eq!(get_u64(data, "groups_total"), 120, "{env}");
    assert_eq!(get_u64(data, "page_size"), 120, "{env}");
    let text = fx.ft(&["failures", "last"]);
    assert!(
        !text.stdout.contains("next `fasttest failures"),
        "{}",
        text.stdout
    );
    assert!(text.stdout.len() <= 4096, "{}", text.stdout.len());
    fx.cleanup();
}

#[test]
fn failures_list_is_a_dense_index_with_error_headlines() {
    // Live A/B regression (ADR-035): pytest messages start with a long
    // source dump, so a page sized on full messages + snippets held 2 of
    // 50 groups and each line showed `@pytest.mark.anyio` instead of the
    // `E` line. An agent needs the breadth of failures on one page.
    let fx = Fixture::new("failures-index");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    let mut body = String::from("import pytest\n");
    for i in 0..12 {
        body.push_str(&format!(
            "\n@pytest.mark.parametrize('v', [1])\ndef test_case_{i}(v):\n"
        ));
        for j in 0..30 {
            body.push_str(&format!(
                "    filler_{j} = v + {j}  # padding the source dump\n"
            ));
        }
        body.push_str(&format!("    assert v == {}, 'marker_{i}'\n", i + 2));
    }
    fx.write("test_many.py", &body);
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "run: {}", out.stdout);

    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures: {}", out.stdout);
    let env = out.json();
    let data = get(&env, "data");
    assert_eq!(get_u64(data, "groups_total"), 12, "{env}");
    assert!(
        get_u64(data, "groups_shown") >= 10,
        "page 1 must list most groups, got {}: {env}",
        get_u64(data, "groups_shown")
    );
    assert!(
        out.stdout.len() <= 4096,
        "failures page stays within the summary budget: {} bytes",
        out.stdout.len()
    );
    let groups = get(data, "groups")
        .as_array()
        .unwrap_or_else(|| panic!("{env}"));
    for g in groups {
        let message = get_str(g, "message");
        assert!(
            message.contains("AssertionError") && message.contains("marker_"),
            "message is the E headline, not the source dump: {message}"
        );
        assert!(
            !message.contains("filler_"),
            "source dump leaked: {message}"
        );
    }
    let reference = get_str(&groups[0], "ref").to_owned();

    let text = fx.ft(&["failures", "last"]);
    assert!(
        text.stdout.contains("AssertionError: marker_"),
        "{}",
        text.stdout
    );
    assert!(!text.stdout.contains("@pytest.mark"), "{}", text.stdout);

    let out = fx.ft(&["detail", &reference, "--json"]);
    assert_eq!(out.exit, 0, "detail: {}", out.stdout);
    let env = out.json();
    let full = get_str(get(&env, "data"), "message");
    assert!(
        full.contains("filler_") && full.contains("marker_"),
        "detail keeps the full message: {full}"
    );
    fx.cleanup();
}

#[test]
fn redaction_covers_summary_and_raw() {
    let fx = Fixture::new("redact");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write(
        "test_secret.py",
        "def test_leak():\n    print('token is supersecretvalue123')\n    assert False, 'supersecretvalue123'\n",
    );
    let out = fx.run(
        &["run", "--json", "--state-dir", &fx.state.to_string_lossy()],
        &fx.dir,
        &[("MY_SECRET_TOKEN", "supersecretvalue123")],
    );
    assert_eq!(out.exit, 1, "run: {}", out.stdout);
    assert!(
        !out.stdout.contains("supersecretvalue123"),
        "secret leaked into summary: {}",
        out.stdout
    );
    // Scrutiny round-1 regression (VAL-SEC-003): failures/detail
    // surfaces embed the stored snippet (source lines of the failing
    // test file, which contain the secret verbatim) — snippet lines
    // must be redacted there exactly like the summary path, and no
    // other detail field (message, fingerprint_inputs, occurrences)
    // may carry the secret either.
    let snippet_lines = |snippet: &serde_json::Value| -> String {
        snippet
            .get("lines")
            .and_then(|l| l.as_array())
            .map(|lines| {
                lines
                    .iter()
                    .filter_map(|l| l.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    };
    let out = fx.run(
        &[
            "failures",
            "last",
            "--state-dir",
            &fx.state.to_string_lossy(),
            "--json",
        ],
        &fx.dir,
        &[("MY_SECRET_TOKEN", "supersecretvalue123")],
    );
    assert_eq!(out.exit, 0, "failures: {}", out.stdout);
    assert!(
        !out.stdout.contains("supersecretvalue123"),
        "secret leaked into failures: {}",
        out.stdout
    );
    let env = out.json();
    let groups = get(get(&env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("failures groups in {env}"));
    assert_eq!(groups.len(), 1, "one group expected in {env}");
    // ADR-035: the failures list is an index without snippets; the
    // snippet redaction is exercised through `detail` below.
    assert!(
        groups[0]["snippet"].is_null(),
        "failures list carries no snippet: {:?}",
        groups[0]["snippet"]
    );
    let reference = get_str(&groups[0], "ref").to_owned();

    let out = fx.run(
        &[
            "detail",
            &reference,
            "--state-dir",
            &fx.state.to_string_lossy(),
            "--json",
        ],
        &fx.dir,
        &[("MY_SECRET_TOKEN", "supersecretvalue123")],
    );
    assert_eq!(out.exit, 0, "detail: {}", out.stdout);
    assert!(
        !out.stdout.contains("supersecretvalue123"),
        "secret leaked into detail: {}",
        out.stdout
    );
    let env = out.json();
    let detail_snippet = snippet_lines(&get(&env, "data")["snippet"]);
    assert!(
        detail_snippet.contains("test_leak"),
        "detail snippet not exercised (want source lines): {:?}",
        get(&env, "data")["snippet"]
    );
    assert!(
        !detail_snippet.contains("supersecretvalue123"),
        "secret in detail snippet lines: {detail_snippet}"
    );
    let out = fx.run(
        &[
            "raw",
            "last",
            "--stream",
            "stdout",
            "--state-dir",
            &fx.state.to_string_lossy(),
            "--json",
        ],
        &fx.dir,
        &[("MY_SECRET_TOKEN", "supersecretvalue123")],
    );
    let env = out.json();
    assert!(
        !get_str(get(&env, "data"), "content").contains("supersecretvalue123"),
        "secret leaked into redacted raw"
    );
    let out = fx.run(
        &[
            "raw",
            "last",
            "--stream",
            "stdout",
            "--unredacted",
            "--state-dir",
            &fx.state.to_string_lossy(),
            "--json",
        ],
        &fx.dir,
        &[("MY_SECRET_TOKEN", "supersecretvalue123")],
    );
    assert_eq!(out.exit, 0);
    assert!(
        out.stdout.contains("supersecretvalue123"),
        "--unredacted must return exact bytes"
    );
    fx.cleanup();
}

fn assert_no_forbidden_chars(value: &serde_json::Value, ctx: &str) {
    match value {
        serde_json::Value::String(s) => {
            for bad in [
                '\u{1b}', '\u{0}', '\u{202e}', '\u{200b}', '\u{2066}', '\u{feff}',
            ] {
                assert!(
                    !s.contains(bad),
                    "{ctx}: forbidden char U+{:04X} survived in parsed string {s:?}",
                    bad as u32
                );
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                assert_no_forbidden_chars(item, ctx);
            }
        }
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                assert_no_forbidden_chars(&serde_json::Value::String(k.clone()), ctx);
                assert_no_forbidden_chars(v, ctx);
            }
        }
        _ => {}
    }
}

#[test]
fn sanitize_crafted_output_binary_level() {
    // Regression (scrutiny round 1, ADR-022): ANSI/BiDi/zero-width/
    // NUL in a wrapped command's diagnostic must not survive into
    // any parsed JSON string of the run summary, failures, or detail
    // (message, snippet lines, fingerprint_inputs all checked by the
    // recursive walk). The site file's first line carries the same
    // crafted bytes so snippet lines are exercised too.
    let fx = Fixture::new("sanitize");
    fx.write(
        "real.py",
        "# SNIPMARK \u{1b}[31m\u{202e}evil\u{200b}tail\nx = 1\ny = 2\n",
    );
    let out = fx.ft(&[
        "wrap",
        "--json",
        "--",
        "sh",
        "-c",
        "printf 'real.py:2: error: bad \\033[31mRED\\342\\200\\256evil\\342\\200\\213\\0tail\\n'; exit 1",
    ]);
    assert_eq!(out.exit, 1, "wrap run: {}", out.stdout);
    let env = out.json();
    assert_no_forbidden_chars(&env, "run summary");
    // Crafted payload demonstrably reached the pipeline (not dropped).
    let groups = get(get(&env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("groups array in {env}"));
    assert_eq!(groups.len(), 1, "one group expected in {env}");
    let message = get_str(&groups[0], "message");
    assert!(message.contains("RED"), "crafted marker lost: {message}");
    let snippet = get(&groups[0], "snippet");
    assert!(
        snippet
            .get("lines")
            .and_then(|l| l.as_array())
            .map(|lines| lines
                .iter()
                .filter_map(|l| l.as_str())
                .any(|l| l.contains("SNIPMARK")))
            .unwrap_or(false),
        "summary snippet lines missing SNIPMARK marker: {snippet}"
    );

    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures: {}", out.stdout);
    let env = out.json();
    assert_no_forbidden_chars(&env, "failures");
    let groups = get(get(&env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("failures groups in {env}"));
    let reference = get_str(&groups[0], "ref").to_owned();

    let out = fx.ft(&["detail", &reference, "--json"]);
    assert_eq!(out.exit, 0, "detail: {}", out.stdout);
    let env = out.json();
    assert_no_forbidden_chars(&env, "detail");
    fx.cleanup();
}

#[cfg(unix)]
#[test]
fn symlink_site_outside_root_snippet_refused() {
    // Regression (scrutiny round 1, VAL-DISTILL-011/T4): a site file
    // that is a root-internal symlink to outside the root must not
    // be read for a snippet, end-to-end through the binary.
    let fx = Fixture::new("symlink");
    let base = fx
        .dir
        .parent()
        .unwrap_or_else(|| panic!("fixture parent"))
        .to_path_buf();
    let outside = base.join("outside");
    std::fs::create_dir_all(&outside).unwrap_or_else(|e| panic!("mkdir outside: {e}"));
    std::fs::write(
        outside.join("secret.py"),
        "# OUTSIDE_SECRET_LINE\nboom = 1\n",
    )
    .unwrap_or_else(|e| panic!("write outside: {e}"));
    std::os::unix::fs::symlink(outside.join("secret.py"), fx.dir.join("link.py"))
        .unwrap_or_else(|e| panic!("symlink: {e}"));
    let out = fx.ft(&[
        "wrap",
        "--json",
        "--",
        "sh",
        "-c",
        "printf 'link.py:2: error: boom\\n'; exit 1",
    ]);
    assert_eq!(out.exit, 1, "wrap run: {}", out.stdout);
    let env = out.json();
    let groups = get(get(&env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("groups array in {env}"));
    assert_eq!(groups.len(), 1, "one group expected in {env}");
    assert!(
        groups[0]["snippet"].is_null(),
        "symlink-to-outside snippet leaked into summary: {}",
        groups[0]["snippet"]
    );
    assert!(
        !out.stdout.contains("OUTSIDE_SECRET_LINE"),
        "outside content in summary stdout"
    );
    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures: {}", out.stdout);
    assert!(
        !out.stdout.contains("OUTSIDE_SECRET_LINE"),
        "outside content leaked into failures: {}",
        out.stdout
    );
    let env = out.json();
    let groups = get(get(&env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("failures groups in {env}"));
    assert!(
        groups[0]["snippet"].is_null(),
        "symlink-to-outside snippet leaked into failures: {}",
        groups[0]["snippet"]
    );
    fx.cleanup();
}

#[test]
fn lifecycle_trust_reindex_doctor_history_cancel() {
    let fx = run_pytest_fixture("lifecycle");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1);
    let run_id = get_str(&out.json(), "run_id").to_owned();

    // history by test label finds the failure.
    let out = fx.ft(&["history", "--json", "--test", "test_fail", "--limit", "10"]);
    assert_eq!(out.exit, 0, "history: {}", out.stdout);
    let hist = out.json();
    let entries = get(get(&hist, "data"), "entries")
        .as_array()
        .unwrap_or_else(|| panic!("entries"));
    assert!(!entries.is_empty(), "history test filter empty");

    // trust lifecycle.
    fx.write("fasttest.toml", "[run]\ntimeout = \"5m\"\n");
    let out = fx.ft(&["trust", "--json"]);
    assert_eq!(out.exit, 0, "trust: {}", out.stdout);
    let digest1 = get_str(get(&out.json(), "data"), "sha256").to_owned();
    fx.append("fasttest.toml", "# tamper\n");
    let out = fx.ft(&["trust", "--json"]);
    let digest2 = get_str(get(&out.json(), "data"), "sha256").to_owned();
    assert_ne!(digest1, digest2, "trust hash must track file content");
    let out = fx.ft(&["trust", "--json", "--revoke"]);
    assert_eq!(out.exit, 0);
    assert!(!get_bool(get(&out.json(), "data"), "trusted"));

    // cancel on a finished run: idempotent report.
    let out = fx.ft(&["cancel", &run_id, "--json"]);
    assert_eq!(out.exit, 0, "cancel: {}", out.stdout);
    assert!(!get_bool(get(&out.json(), "data"), "cancelled"));

    // reindex preserves query results; doctor healthy.
    let before = fx.ft(&["failures", "last", "--json"]);
    let total_before = get_u64(get(&before.json(), "data"), "groups_total");
    let out = fx.ft(&["reindex", "--json"]);
    assert_eq!(out.exit, 0, "reindex: {}", out.stdout);
    assert!(get_u64(get(&out.json(), "data"), "runs_indexed") >= 1);
    let after = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(after.exit, 0);
    assert_eq!(
        get_u64(get(&after.json(), "data"), "groups_total"),
        total_before
    );

    let out = fx.ft(&["doctor", "--json"]);
    assert_eq!(out.exit, 0, "doctor: {}", out.stdout);
    let env = out.json();
    assert_eq!(get_u64(&env, "schema_version"), 2);
    assert!(get_bool(get(&env, "data"), "healthy"));

    // gc under default retention (100 runs / 1 GiB) prunes
    // nothing here; the latest failing run survives regardless
    // (it is pinned as latest-failing per scope key).
    let out = fx.ft(&["gc", "--json"]);
    assert_eq!(out.exit, 0);
    let after_gc = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(after_gc.exit, 0, "runs must survive default gc");
    fx.cleanup();
}

#[test]
fn error_matrix_and_ref_rules() {
    let fx = run_pytest_fixture("errors");
    // No runs yet: run_not_found on failures/raw; status exit 7.
    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 2);
    let env = out.json();
    assert_eq!(get_str(get(&env, "error"), "code"), "run_not_found");
    assert!(!get_str(get(&env, "error"), "hint").is_empty());
    assert_eq!(get(&env, "run_id"), &serde_json::Value::Null);
    assert_eq!(get(&env, "status"), &serde_json::Value::Null);

    let out = fx.ft(&["status", "--json"]);
    assert_eq!(out.exit, 7, "fresh status: {}", out.stdout);

    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1);
    let run_id = get_str(&out.json(), "run_id").to_owned();

    // Short prefix (<6) and unknown prefix.
    let out = fx.ft(&["failures", &run_id[..3], "--json"]);
    assert_eq!(out.exit, 2, "short prefix: {}", out.stdout);
    let out = fx.ft(&["failures", "ZZZZZZZZ", "--json"]);
    assert_eq!(out.exit, 2);
    assert_eq!(get_str(get(&out.json(), "error"), "code"), "run_not_found");

    // Ambiguous prefix: two runs in the same ms window share a long
    // ULID prefix; use their common prefix when it is >= 6 chars.
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1);
    let ids = [run_id.clone(), get_str(&out.json(), "run_id").to_owned()];
    let common: String = ids[0]
        .chars()
        .zip(ids[1].chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a)
        .collect();
    if common.len() >= 6 {
        let out = fx.ft(&["failures", &common, "--json"]);
        assert_eq!(out.exit, 2, "ambiguous prefix must exit 2: {}", out.stdout);
    }

    // Unknown flag / bad durations / malformed numbers: usage envelopes.
    for args in [
        vec!["run", "--json", "--bogus"],
        vec!["run", "--json", "--timeout", "90"],
        vec!["run", "--json", "--timeout", "1.5h"],
        vec!["run", "--json", "--color", "sparkly"],
        vec!["detail", "x", "--json", "--limit", "lots"],
        vec!["boguscmd", "--json"],
    ] {
        let out = fx.ft(&args);
        assert_eq!(
            out.exit, 2,
            "{args:?}: exit {} out {}",
            out.exit, out.stdout
        );
        let env = out.json();
        assert_eq!(get_u64(&env, "schema_version"), 2);
        assert!(get(&env, "error").is_object());
    }
    fx.cleanup();
}

#[test]
fn config_precedence_and_explain_observability() {
    let fx = Fixture::new("configprec");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    fx.write(
        "fasttest.toml",
        "[run]\ntimeout = \"5m\"\nsummary_max_bytes = 2048\n",
    );

    // File (5m=300s) wins over default when bare.
    let out = fx.ft(&["run", "--explain", "--runner", "pytest"]);
    assert_eq!(out.exit, 0);
    assert!(
        out.stdout.contains("timeout: 300s"),
        "file timeout: {}",
        out.stdout
    );

    // Env wins over file.
    let out = fx.run(
        &[
            "run",
            "--explain",
            "--runner",
            "pytest",
            "--state-dir",
            &fx.state.to_string_lossy(),
        ],
        &fx.dir,
        &[("FASTTEST_RUN_TIMEOUT", "90s")],
    );
    assert!(
        out.stdout.contains("timeout: 90s"),
        "env timeout: {}",
        out.stdout
    );

    // CLI wins over env.
    let out = fx.run(
        &[
            "run",
            "--explain",
            "--runner",
            "pytest",
            "--timeout",
            "45s",
            "--state-dir",
            &fx.state.to_string_lossy(),
        ],
        &fx.dir,
        &[("FASTTEST_RUN_TIMEOUT", "90s")],
    );
    assert!(
        out.stdout.contains("timeout: 45s"),
        "cli timeout: {}",
        out.stdout
    );

    // Nested cwd resolves the same root (manifest ancestor).
    let nested = fx.dir.join("sub/dir");
    std::fs::create_dir_all(&nested).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let out = fx.run(
        &[
            "run",
            "--explain",
            "--runner",
            "pytest",
            "--state-dir",
            &fx.state.to_string_lossy(),
        ],
        &nested,
        &[],
    );
    assert_eq!(out.exit, 0, "nested run: {} {}", out.stdout, out.stderr);
    assert!(
        out.stdout.contains("timeout: 300s"),
        "nested: {}",
        out.stdout
    );

    // Unknown config key -> config_invalid exit 2; x_ keys allowed.
    fx.write("fasttest.toml", "[run]\ntypo_key = \"1s\"\n");
    let out = fx.ft(&["run", "--explain", "--json", "--runner", "pytest"]);
    assert_eq!(out.exit, 2, "unknown key: {}", out.stdout);
    assert_eq!(get_str(get(&out.json(), "error"), "code"), "config_invalid");
    fx.write(
        "fasttest.toml",
        "x_note = \"ok\"\n[run]\ntimeout = \"5m\"\n",
    );
    let out = fx.ft(&["run", "--explain", "--runner", "pytest"]);
    assert_eq!(out.exit, 0, "x_ key must be allowed: {}", out.stdout);
    fx.cleanup();
}

#[test]
fn plan_spawns_nothing() {
    let fx = run_pytest_fixture("plan");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1);
    let count_before =
        |dir: &std::path::Path| -> usize { std::fs::read_dir(dir).map_or(0, |rd| rd.count()) };
    let runs = fx.state.join("runs");
    let before = count_before(&runs);
    let out = fx.ft(&["plan", "--json"]);
    assert_eq!(out.exit, 0, "plan: {}", out.stdout);
    let env = out.json();
    assert!(!get_bool(get(&env, "data"), "spawns"));
    assert_eq!(count_before(&runs), before, "plan created a run dir");
    // Unknown base ref -> usage error.
    let out = fx.ft(&["plan", "--json", "--base", "ZZZZZZZZ"]);
    assert_eq!(out.exit, 2, "plan bad base: {}", out.stdout);
    fx.cleanup();
}

#[test]
fn allow_empty_and_no_tests() {
    let fx = Fixture::new("empty");
    fx.write(
        "pyproject.toml",
        "[project]\nname = \"x\"\n[tool.pytest.ini_options]\ntestpaths = [\"tests_empty\"]\n",
    );
    fx.write("tests_empty/.keep", "");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 5, "no tests: {}", out.stdout);
    let out = fx.ft(&["run", "--json", "--allow-empty"]);
    assert_eq!(out.exit, 7, "allow-empty: {}", out.stdout);
    let env = out.json();
    assert!(!get_bool(get(&env, "status"), "verified"));
    assert_eq!(get_str(get(&env, "status"), "verdict"), "passed");
    fx.cleanup();
}

#[test]
fn equals_forms_and_plugin_value() {
    let fx = Fixture::new("equals");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let out = fx.ft(&["run", "--explain", "--runner=pytest", "--timeout=45s"]);
    assert_eq!(out.exit, 0, "equals forms: {} {}", out.stdout, out.stderr);
    assert!(out.stdout.contains("timeout: 45s"), "{}", out.stdout);
    // `--plugin=-` means the stock reporters (P5): the pass is
    // unverified (plugin loaded) → exit 7, no plugin_failed.
    let out = fx.ft(&["run", "--json", "--plugin=-"]);
    assert_eq!(out.exit, 7, "plugin= form: {}", out.stdout);
    let env = out.json();
    assert!(!get_bool(get(&env, "status"), "verified"));
    let warnings = get(&env, "warnings")
        .as_array()
        .unwrap_or_else(|| panic!("warnings"));
    assert!(
        !warnings
            .iter()
            .any(|w| w["code"].as_str() == Some("plugin_failed"))
    );
    fx.cleanup();
}

/// A failure reported only on stdout (yarn, eslint, CI scripts) must
/// reach the synthetic group; the tail used to be stderr-only, so the
/// agent saw "nonzero exit without parsed failures" and nothing else.
#[test]
fn stdout_only_failure_reaches_synthetic_group() {
    let fx = Fixture::new("stdout-tail");
    let out = fx.ft(&[
        "wrap",
        "--",
        "sh",
        "-c",
        "echo 'This project uses prettier to format all code.'; exit 1",
    ]);
    assert_eq!(out.exit, 1, "{} {}", out.stdout, out.stderr);
    assert!(
        out.stdout.contains("This project uses prettier"),
        "{}",
        out.stdout
    );
    fx.cleanup();
}

/// Leading globals with a space-separated value (`fasttest --root X
/// status`) were read as the command token: "unknown command X".
#[test]
fn leading_global_flags_take_separate_values() {
    let fx = Fixture::new("leading-globals");
    let root = fx.dir.to_string_lossy().into_owned();
    let state = fx.state.to_string_lossy().into_owned();
    let out = fx.run(
        &[
            "--root",
            &root,
            "--state-dir",
            &state,
            "--color",
            "never",
            "status",
        ],
        &fx.dir,
        &[],
    );
    assert!(
        !out.stderr.contains("unknown command"),
        "{} {}",
        out.stdout,
        out.stderr
    );
    assert_ne!(out.exit, 2, "{} {}", out.stdout, out.stderr);
    fx.cleanup();
}

/// VAL-SEC-003 (T3) cross-session regression: redaction must be
/// self-contained at write time. A secret present only in the
/// *producing* run's environment was printed in plaintext by every
/// later read (failures, detail, raw, text output, MCP) whenever the
/// reader did not also export it, and `meta.json` stored it, so the
/// leak was durable. Reproduce: export a token, let the failing test
/// echo it, then read every surface back from a process where the
/// variable is **unset**, and scan the stored meta.json.
#[test]
fn env_secret_redaction_survives_a_different_session() {
    const SECRET: &str = "Xk9token_live_ABC12345";
    const VAR: &str = "MY_API_TOKEN";
    let fx = Fixture::new("crosssession");
    fx.write("pyproject.toml", "[project]\nname = \"x\"\n");
    fx.write(
        "test_secret.py",
        "import os\n\n\
         def test_leak():\n    \
         token = os.environ.get('MY_API_TOKEN', 'MISSING')\n    \
         print('using token', token)\n    \
         assert False, 'auth failed for token ' + token\n",
    );
    // Produce with the secret exported (the temp env, like a real
    // operator's shell).
    let produce = fx.run(
        &["run", "--json", "--state-dir", &fx.state.to_string_lossy()],
        &fx.dir,
        &[(VAR, SECRET)],
    );
    assert_eq!(
        produce.exit, 1,
        "producing run must fail: {}",
        produce.stdout
    );
    assert!(
        !produce.stdout.contains(SECRET),
        "summary leaked the secret in-session: {}",
        produce.stdout
    );
    let run_id = get_str(&produce.json(), "run_id").to_owned();

    // Every later read happens in a NEW process with VAR unset.
    let state_arg = fx.state.to_string_lossy().into_owned();
    let read = |args: &[&str]| -> Out {
        let mut full: Vec<&str> = vec![args[0], "--state-dir", &state_arg];
        full.extend(args[1..].iter().copied());
        fx.run_env(&full, &fx.dir, &[], &[VAR])
    };
    let fail = read(&["failures", &run_id, "--json"]);
    assert_eq!(fail.exit, 0, "failures: {}", fail.stdout);
    assert!(
        !fail.stdout.contains(SECRET),
        "failures leaked: {}",
        fail.stdout
    );
    let group_ref = get_str(&get(&fail.json(), "data")["groups"][0], "ref").to_owned();

    let det = read(&["detail", &group_ref, "--json"]);
    assert_eq!(det.exit, 0, "detail: {}", det.stdout);
    assert!(
        !det.stdout.contains(SECRET),
        "detail leaked: {}",
        det.stdout
    );

    let raw = read(&["raw", &run_id, "--stream", "stdout", "--json"]);
    assert_eq!(raw.exit, 0, "raw: {}", raw.stdout);
    assert!(!raw.stdout.contains(SECRET), "raw leaked: {}", raw.stdout);

    // CLI text mode renders the same derived strings (no JSON path).
    let text = read(&["run"]);
    assert_eq!(text.exit, 1, "text run: {}", text.stdout);
    assert!(
        !format!("{}{}", text.stdout, text.stderr).contains(SECRET),
        "text output leaked the secret"
    );

    // The stored record must be redacted too: meta.json is the
    // durable, reindex basis of every surface.
    let meta_path = fx.state.join("runs").join(&run_id).join("meta.json");
    let meta = std::fs::read_to_string(&meta_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", meta_path.display()));
    assert!(
        !meta.contains(SECRET),
        "meta.json persisted the plaintext secret"
    );
    // ...and the DB rows behind failures/detail as well.
    let db_path = fx.state.join("state.db");
    let db = std::fs::read(&db_path).unwrap_or_else(|e| panic!("read state.db: {e}"));
    assert!(
        !String::from_utf8_lossy(&db).contains(SECRET),
        "state.db persisted the plaintext secret"
    );
    fx.cleanup();
}

/// Companion to the cross-session test: storing the snippet redacted
/// must not make unmodified source read as edited. `changed_since_run`
/// compares stored lines against the file as it is now, so the fresh
/// read is redacted before comparing (a plaintext side would differ
/// from the stored `[redacted]` line forever).
#[test]
fn redacted_snippet_does_not_report_a_spurious_change() {
    const SECRET: &str = "Xk9token_live_ABC12345";
    const VAR: &str = "MY_API_TOKEN";
    let fx = Fixture::new("crosssessionsnip");
    fx.write("pyproject.toml", "[project]\nname = \"xs\"\n");
    fx.write(
        "test_secret.py",
        "import os\n\nMY_KEY = \"Xk9token_live_ABC12345\"\n\n\
         def test_bad():\n    \
         assert MY_KEY == 'other', 'mismatch with ' + MY_KEY\n",
    );
    let produce = fx.run(
        &["run", "--json", "--state-dir", &fx.state.to_string_lossy()],
        &fx.dir,
        &[(VAR, SECRET)],
    );
    assert_eq!(produce.exit, 1, "producing run: {}", produce.stdout);
    let run_id = get_str(&produce.json(), "run_id").to_owned();
    let state_arg = fx.state.to_string_lossy().into_owned();
    let read = |args: &[&str]| -> Out {
        let mut full: Vec<&str> = vec![args[0], "--state-dir", &state_arg];
        full.extend(args[1..].iter().copied());
        fx.run_env(&full, &fx.dir, &[], &[VAR])
    };
    let fail = read(&["failures", &run_id, "--json"]);
    let group_ref = get_str(&get(&fail.json(), "data")["groups"][0], "ref").to_owned();

    let unchanged = read(&["detail", &group_ref, "--json"]);
    assert_eq!(unchanged.exit, 0, "detail: {}", unchanged.stdout);
    assert!(
        !get_bool(
            &get(&unchanged.json(), "data")["snippet"],
            "changed_since_run"
        ),
        "unmodified source reported changed_since_run: {}",
        unchanged.stdout
    );

    // A real edit still reports the change.
    fx.write(
        "test_secret.py",
        "import os\n\nMY_KEY = \"Xk9token_live_ABC12345\"\n\n\
         def test_bad():\n    \
         assert MY_KEY == 'zzz', 'mismatch with ' + MY_KEY\n",
    );
    let edited = read(&["detail", &group_ref, "--json"]);
    assert!(
        get_bool(&get(&edited.json(), "data")["snippet"], "changed_since_run"),
        "edited source must report changed_since_run: {}",
        edited.stdout
    );
    assert!(
        !edited.stdout.contains(SECRET),
        "detail leaked: {}",
        edited.stdout
    );
    fx.cleanup();
}
