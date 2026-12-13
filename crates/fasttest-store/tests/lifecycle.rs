//! VAL-STORE-003/004/009: running row before spawn, abandoned
//! recovery, phase-without-verdict, ULID ids and prefix/group refs,
//! and RunStatus reconstruction through `RunStatus::derive`.

mod common;

use common::{
    TempDir, dead_pid, mode_of, must, new_run, passing_derive, sample_group, sample_test_id,
};
use fasttest_core::{RunPhase, ScopeKind, Verdict};
use fasttest_store::{
    Completion, GroupRef, OccurrenceRecord, RecordGroup, ResultRecord, Store, StoreError, Totals,
    format_group_ref, is_valid_run_id, new_run_id, parse_group_ref, rebuild_status,
};

fn completion(scope_kind: ScopeKind) -> Completion {
    Completion {
        derive_input: passing_derive(scope_kind),
        totals: Some(Totals {
            passed: 5,
            ..Totals::default()
        }),
        ended_at: None,
        raw_bytes: Some(42),
        raw_limit: None,
    }
}

/// VAL-EXEC-008 (additive `meta.json` field): the output-cap detail a
/// capped run recorded must survive `complete_run` -> `meta.json` ->
/// read and `reindex`, so a later session (MCP `get_run_status`,
/// `export`) renders the same limit the producing run reported.
#[test]
fn raw_limit_round_trips_through_meta_and_reindex() {
    let tmp = TempDir::new("rawlimit");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let run_id = must(store.begin_run(new_run()), "begin run");
    let limit = fasttest_store::RawLimit {
        reason: "max_raw_bytes".to_owned(),
        cap_bytes: 2 * 1024 * 1024,
        overshoot_bytes: 197_902_848,
        truncated: true,
        after_exit: true,
    };
    must(
        store.complete_run(
            &run_id,
            Completion {
                raw_limit: Some(limit.clone()),
                ..completion(ScopeKind::Full)
            },
        ),
        "complete",
    );
    let meta = must(store.meta(&run_id), "meta").unwrap_or_else(|| panic!("meta missing"));
    assert_eq!(
        meta.raw_limit.as_ref(),
        Some(&limit),
        "meta.json carries the limit"
    );

    // Reindex rebuilds every row from meta.json alone; the limit
    // survives because it lives in the self-contained record.
    must(Store::reindex(&dir), "reindex");
    let reopened = must(Store::open_writer(&dir), "reopen");
    let meta = must(reopened.meta(&run_id), "meta after reindex")
        .unwrap_or_else(|| panic!("meta missing after reindex"));
    assert_eq!(
        meta.raw_limit.as_ref(),
        Some(&limit),
        "reindex keeps the recorded limit"
    );

    // A run that ended on its own records no limit at all (the field
    // is omitted, so existing meta.json readers see no change).
    let plain_id = must(reopened.begin_run(new_run()), "begin plain");
    must(
        reopened.complete_run(&plain_id, completion(ScopeKind::Full)),
        "complete plain",
    );
    let plain_meta = must(reopened.meta(&plain_id), "plain meta")
        .unwrap_or_else(|| panic!("plain meta missing"));
    assert_eq!(plain_meta.raw_limit, None);
    let raw_json = must(
        std::fs::read(dir.join("runs").join(plain_id.as_str()).join("meta.json")),
        "read plain meta json",
    );
    let text = String::from_utf8_lossy(&raw_json);
    assert!(
        !text.contains("raw_limit"),
        "an uncapped run's meta.json omits raw_limit (additive field)"
    );
}

#[test]
fn begin_run_inserts_running_row_and_run_dir_before_spawn() {
    let tmp = TempDir::new("begin");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");

    let run_id = must(store.begin_run(new_run()), "begin run");

    // ULID shape.
    assert_eq!(run_id.as_str().len(), 26);
    assert!(is_valid_run_id(run_id.as_str()), "{run_id} not a ULID");

    // Row is running with supervisor pid, no verdict/exit invented.
    let row = must(store.run_row(&run_id), "run_row").unwrap_or_else(|| panic!("row missing"));
    assert_eq!(row.status, "running");
    assert_eq!(row.verdict, None);
    assert_eq!(row.exit_code, None);
    assert!(!row.verified);
    assert_eq!(row.supervisor_pid, Some(i64::from(std::process::id())));
    assert_eq!(row.scope_kind(), ScopeKind::Full);

    // Phase exposes running, never a verdict (VAL-STORE-004).
    assert_eq!(must(store.phase(&run_id), "phase"), RunPhase::Running);

    // Run dir layout exists before any spawn could write streams.
    let run_dir = dir.join("runs").join(run_id.as_str());
    for f in ["meta.json", "stdout", "stderr", "events.jsonl"] {
        let p = run_dir.join(f);
        assert!(p.is_file(), "missing {f}");
        assert_eq!(mode_of(&p), 0o600, "{f} mode");
    }
    assert!(run_dir.join("artifacts").is_dir());
    assert_eq!(mode_of(&run_dir), 0o700);

    // meta.json is the running record (reindex basis).
    let meta = must(store.meta(&run_id), "meta").unwrap_or_else(|| panic!("meta missing"));
    assert_eq!(meta.run_id, run_id);
    assert_eq!(meta.schema_version, 2);
    assert!(matches!(meta.status, fasttest_store::MetaStatus::Running));
    assert_eq!(meta.argv, vec!["cargo", "test"]);
}

#[test]
fn complete_run_derives_status_and_persists_columns() {
    let tmp = TempDir::new("complete");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let run_id = must(store.begin_run(new_run()), "begin");

    let status = must(
        store.complete_run(&run_id, completion(ScopeKind::Full)),
        "complete",
    );
    assert!(status.verified());
    assert_eq!(status.exit_code(), 0);
    assert_eq!(status.verdict(), Verdict::Passed);

    // Rebuilt from stored columns through derive: identical triple.
    let phase = must(store.phase(&run_id), "phase after");
    match phase {
        RunPhase::Done(rebuilt) => {
            assert_eq!(rebuilt, status);
            assert_eq!(rebuilt.verdict(), Verdict::Passed);
            assert!(rebuilt.verified());
            assert_eq!(rebuilt.exit_code(), 0);
        }
        other => panic!("expected done, got {other:?}"),
    }

    let row = must(store.run_row(&run_id), "row").unwrap_or_else(|| panic!("row missing"));
    assert_eq!(row.status, "done");
    assert_eq!(row.verdict, Some(Verdict::Passed));
    assert!(row.verified);
    assert_eq!(row.exit_code, Some(0));
    assert!(row.ended_at.is_some());
    assert_eq!(row.raw_bytes, Some(42));

    // Meta carries the DeriveInput + derived triple (never a
    // deserialized RunStatus).
    let meta = must(store.meta(&run_id), "meta").unwrap_or_else(|| panic!("meta missing"));
    match meta.status {
        fasttest_store::MetaStatus::Done {
            derive_input,
            verdict,
            verified,
            exit_code,
        } => {
            assert_eq!(derive_input, passing_derive(ScopeKind::Full));
            assert_eq!(verdict, Verdict::Passed);
            assert!(verified);
            assert_eq!(exit_code, 0);
            // And derive_input rebuilds the very same status.
            assert_eq!(fasttest_core::RunStatus::derive(derive_input), status);
        }
        other => panic!("expected done meta, got {other:?}"),
    }
    assert_eq!(meta.totals.unwrap_or_default().passed, 5);
}

#[test]
fn complete_run_subset_scope_exits_seven_unverified() {
    let tmp = TempDir::new("complete7");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let mut new = new_run();
    new.scope = fasttest_core::Scope::Affected {
        reasons: vec![fasttest_core::Reason("2 changed files".to_owned())],
        tier: None,
        selected: Vec::new(),
    };
    let run_id = must(store.begin_run(new), "begin");
    let status = must(
        store.complete_run(&run_id, completion(ScopeKind::Affected)),
        "complete",
    );
    assert!(!status.verified());
    assert_eq!(status.exit_code(), 7);
    match must(store.phase(&run_id), "phase") {
        RunPhase::Done(rebuilt) => assert_eq!(rebuilt, status),
        other => panic!("expected done, got {other:?}"),
    }
}

#[test]
fn rebuild_status_round_trips_every_derive_outcome() {
    // One synthetic DeriveInput per distinct derive outcome class;
    // rebuild from (verdict, verified, exit_code, scope) must match.
    use fasttest_core::{DeriveInput, Evidence, ExitAgreement, InvocationKind};
    let base = passing_derive(ScopeKind::Full);
    let cases: Vec<DeriveInput> = vec![
        base.clone(),
        DeriveInput {
            candidate_verdict: Verdict::Failed,
            ..base.clone()
        },
        DeriveInput {
            candidate_verdict: Verdict::Internal,
            ..base.clone()
        },
        DeriveInput {
            candidate_verdict: Verdict::InfraError,
            ..base.clone()
        },
        DeriveInput {
            candidate_verdict: Verdict::Timeout,
            ..base.clone()
        },
        DeriveInput {
            candidate_verdict: Verdict::Interrupted,
            ..base.clone()
        },
        DeriveInput {
            candidate_verdict: Verdict::OutputLimit,
            ..base.clone()
        },
        DeriveInput {
            candidate_verdict: Verdict::NoTests,
            tests_run: 0,
            ..base.clone()
        },
        DeriveInput {
            candidate_verdict: Verdict::Unparsed,
            ..base.clone()
        },
        DeriveInput {
            candidate_verdict: Verdict::PassedWithFlaky,
            ..base.clone()
        },
        DeriveInput {
            candidate_verdict: Verdict::PassedWithFlaky,
            flaky_pass: true,
            allow_empty: false,
            scoped_pass: false,
            ..base.clone()
        },
        DeriveInput {
            candidate_verdict: Verdict::PassedWithFlaky,
            flaky_pass: true,
            allow_empty: false,
            scoped_pass: false,
            exit_agreement: ExitAgreement::Unknown,
            ..base.clone()
        },
        DeriveInput {
            exit_agreement: ExitAgreement::Unknown,
            ..base.clone()
        },
        DeriveInput {
            scope_kind: ScopeKind::Affected,
            allow_unverified: true,
            ..base.clone()
        },
        DeriveInput {
            scope_kind: ScopeKind::Rerun,
            allow_unverified: true,
            min_evidence: Evidence::Heuristic,
            ..base.clone()
        },
        DeriveInput {
            scope_kind: ScopeKind::Wrap,
            candidate_verdict: Verdict::Passed,
            invocation: InvocationKind::Test,
            ..passing_derive(ScopeKind::Wrap)
        },
        DeriveInput {
            exit_agreement: ExitAgreement::Contradicts(
                fasttest_core::Contradiction::NonZeroExitWithoutParsedFailures,
            ),
            ..base.clone()
        },
    ];
    for input in cases {
        let status = fasttest_core::RunStatus::derive(input.clone());
        let rebuilt = must(
            rebuild_status(
                status.verdict(),
                status.verified(),
                status.exit_code(),
                status.scope_kind(),
            ),
            "rebuild",
        );
        assert_eq!(rebuilt, status, "input {input:?}");
    }

    // Fabricated triples that derive can never produce are rejected,
    // never laundered into a verified status.
    for (v, verified, exit) in [
        (Verdict::Failed, true, 0),
        (Verdict::Passed, true, 1),
        (Verdict::Passed, true, 7),
        (Verdict::Passed, false, 1),
        (Verdict::PassedWithFlaky, true, 0),
        (Verdict::Passed, false, 0), // needs allow_unverified+eligible scope; Full is eligible -> handled below
    ] {
        let scope = ScopeKind::Full;
        let r = rebuild_status(v, verified, exit, scope);
        if (v, verified, exit) == (Verdict::Passed, false, 0) {
            // Reachable: allow_unverified on Full scope.
            let rebuilt = must(r, "rebuild allow-unverified");
            assert_eq!(rebuilt.exit_code(), 0);
            assert!(!rebuilt.verified());
        } else {
            assert!(
                r.is_err(),
                "fabricated {v:?}/{verified}/{exit} accepted: {r:?}"
            );
        }
    }
    // Passed/exit0/unverified on Wrap scope is unreachable in derive.
    assert!(rebuild_status(Verdict::Passed, false, 0, ScopeKind::Wrap).is_err());
}

#[test]
fn stale_running_with_dead_supervisor_becomes_abandoned_on_next_open() {
    let tmp = TempDir::new("abandoned");
    let dir = tmp.join("state");
    let dead = dead_pid();
    let run_id = {
        let store = must(Store::open_writer(&dir), "open1");
        let mut new = new_run();
        new.supervisor_pid = Some(dead);
        let id = must(store.begin_run(new), "begin");
        assert_eq!(must(store.phase(&id), "phase running"), RunPhase::Running);
        id
    };

    // Next start: recovery marks it abandoned, inventing no verdict.
    let store = must(Store::open_writer(&dir), "open2");
    assert_eq!(
        store.last_recovery(),
        vec![run_id.clone()],
        "recovery must report the abandoned run (store_recovered)"
    );
    assert_eq!(must(store.phase(&run_id), "phase"), RunPhase::Abandoned);
    let row = must(store.run_row(&run_id), "row").unwrap_or_else(|| panic!("row missing"));
    assert_eq!(row.status, "abandoned");
    assert_eq!(row.verdict, None);
    assert_eq!(row.exit_code, None);
    assert!(!row.verified);
    let meta = must(store.meta(&run_id), "meta").unwrap_or_else(|| panic!("meta missing"));
    assert!(matches!(meta.status, fasttest_store::MetaStatus::Abandoned));
}

#[test]
fn recovery_ids_recorded_on_the_recovering_run_survive_meta_and_reindex() {
    let tmp = TempDir::new("recovery-meta");
    let dir = tmp.join("state");
    let dead = dead_pid();
    let lost = {
        let store = must(Store::open_writer(&dir), "open1");
        let mut new = new_run();
        new.supervisor_pid = Some(dead);
        must(store.begin_run(new), "begin")
    };

    // The recovering writer records the abandoned ids on the run it
    // begins (so MCP/detached reconstruction can re-render the
    // warning) and persists them in meta.json.
    let fresh = {
        let store = must(Store::open_writer(&dir), "open2");
        assert_eq!(store.last_recovery(), vec![lost.clone()]);
        let mut new = new_run();
        new.recovered_runs = store
            .last_recovery()
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect();
        must(store.begin_run(new), "begin2")
    };
    let store = must(Store::open_writer(&dir), "open3");
    let meta = must(store.meta(&fresh), "meta").unwrap_or_else(|| panic!("meta missing"));
    assert_eq!(
        meta.recovered_runs,
        vec![lost.as_str().to_owned()],
        "recovery ids persist on the recovering run's meta"
    );
    // The second open had nothing stale left to recover.
    assert!(store.last_recovery().is_empty(), "recovery is one-shot");
    drop(store);

    // Reindex rebuilds from meta alone; the ids survive so a later
    // session still renders the warning.
    let _report = must(Store::reindex(&dir), "reindex");
    let store = must(Store::open_writer(&dir), "open4");
    let meta = must(store.meta(&fresh), "meta2").unwrap_or_else(|| panic!("meta2 missing"));
    assert_eq!(meta.recovered_runs, vec![lost.as_str().to_owned()]);
}

#[test]
fn running_with_live_supervisor_is_not_abandoned() {
    let tmp = TempDir::new("alive");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    // supervisor_pid defaults to this live test process.
    let run_id = must(store.begin_run(new_run()), "begin");
    let recovered = must(store.recover_abandoned(), "recover");
    assert!(
        recovered.is_empty(),
        "live supervisor abandoned: {recovered:?}"
    );
    assert_eq!(must(store.phase(&run_id), "phase"), RunPhase::Running);
}

#[test]
fn ulid_generation_is_unique_and_collision_retries() {
    let tmp = TempDir::new("ulid");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let mut ids = std::collections::HashSet::new();
    for _ in 0..100 {
        let id = must(store.begin_run(new_run()), "begin");
        assert!(ids.insert(id.as_str().to_owned()), "duplicate {id}");
    }
    assert_eq!(ids.len(), 100);

    // Forced id: duplicate insert is a constraint error, not a silent
    // overwrite (the UNIQUE backstop behind generation retry).
    let forced = new_run_id();
    must(store.begin_run_with_id(&forced, new_run()), "forced insert");
    let err = match store.begin_run_with_id(&forced, new_run()) {
        Ok(_) => panic!("duplicate id accepted"),
        Err(e) => e,
    };
    assert!(matches!(err, StoreError::Sqlite(_)), "got {err:?}");
}

#[test]
fn prefix_resolution_unique_ambiguous_short_last_and_missing() {
    let tmp = TempDir::new("prefix");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");

    // Forced ids with distinct 6-char prefixes: generated ULIDs
    // minted back-to-back legitimately share a 6-char prefix (same
    // timestamp bucket), which is exactly the ambiguity case
    // asserted below.
    let a = fasttest_core::RunId::new("01ARZ3NDEKTSV4RRFFQ69G5FAA");
    let b = fasttest_core::RunId::new("01BRZ3NDEKTSV4RRFFQ69G5FAA");
    let mut new_a = new_run();
    new_a.started_at = Some(1_700_000_000_000_i64);
    must(store.begin_run_with_id(&a, new_a), "begin a");
    let mut new_b = new_run();
    new_b.started_at = Some(1_700_000_000_000_i64 + 5000);
    must(store.begin_run_with_id(&b, new_b), "begin b");

    // Unique prefixes of >= 6 chars and full ids resolve.
    assert_eq!(must(store.resolve_run_ref(&a.as_str()[..6]), "prefix a"), a);
    assert_eq!(must(store.resolve_run_ref(b.as_str()), "full b"), b);
    // `last` is the most recently started run.
    assert_eq!(must(store.resolve_run_ref("last"), "last"), b);
    assert_eq!(must(store.last_run_id(), "last_run_id"), Some(b.clone()));

    // Short prefix: usage error.
    let err = match store.resolve_run_ref(&a.as_str()[..5]) {
        Ok(_) => panic!("short prefix accepted"),
        Err(e) => e,
    };
    assert!(
        matches!(err, StoreError::InvalidRunRef { .. }),
        "got {err:?}"
    );

    // Unknown prefix: not found.
    let err = match store.resolve_run_ref("ZZZZZZ") {
        Ok(_) => panic!("unknown prefix accepted"),
        Err(e) => e,
    };
    assert!(matches!(err, StoreError::RunNotFound { .. }), "got {err:?}");

    // Ambiguous: two runs sharing a 6-char prefix. Force ids.
    let store2_dir = tmp.join("state2");
    let store = must(Store::open_writer(&store2_dir), "open2");
    let id1 = fasttest_core::RunId::new("01ARZ3NDEKTSV4RRFFQ69G5FAA");
    let id2 = fasttest_core::RunId::new("01ARZ3NDEKTSV4RRFFQ69G5FAB");
    must(store.begin_run_with_id(&id1, new_run()), "insert1");
    must(store.begin_run_with_id(&id2, new_run()), "insert2");
    let err = match store.resolve_run_ref("01ARZ3") {
        Ok(_) => panic!("ambiguous prefix accepted"),
        Err(e) => e,
    };
    assert!(
        matches!(err, StoreError::AmbiguousRunRef { .. }),
        "got {err:?}"
    );
    // A longer unique prefix still resolves.
    assert_eq!(
        must(store.resolve_run_ref("01ARZ3NDEKTSV4RRFFQ69G5FAA"), "long"),
        id1
    );
}

#[test]
fn group_refs_format_parse_and_resolve_stably() {
    let tmp = TempDir::new("groupref");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let run_id = must(store.begin_run(new_run()), "begin");
    let group = sample_group();
    must(
        store.record_groups(
            &run_id,
            &[RecordGroup {
                group: group.clone(),
                rank: 1,
                fp_inputs: serde_json::json!({"origin": "test"}),
                snippet: None,
            }],
        ),
        "record group",
    );
    must(
        store.record_occurrences(
            &run_id,
            &[OccurrenceRecord {
                fp_strict: group.fp_strict.as_str().to_owned(),
                seq: 0,
                test: Some(sample_test_id()),
                raw_span: None,
                frames: vec![],
            }],
        ),
        "record occurrence",
    );
    must(
        store.record_results(
            &run_id,
            &[ResultRecord {
                test: sample_test_id(),
                attempt: 0,
                outcome: fasttest_core::Outcome::Failed,
                duration_ms: Some(12),
            }],
        ),
        "record result",
    );

    let reference = format_group_ref(&run_id, group.fp_strict.as_str());
    assert_eq!(
        reference,
        format!("{}:{}", &run_id.as_str()[..12], "aaaaaaaaaaaa")
    );
    let parsed: GroupRef = must(parse_group_ref(&reference), "parse ref");
    assert_eq!(parsed.run_prefix, run_id.as_str()[..12].to_owned());
    assert_eq!(parsed.fp12, "aaaaaaaaaaaa");

    // Resolves identically across calls (stable while retained).
    let (r1, fp1) = must(store.resolve_group_ref(&reference), "resolve 1");
    let (r2, fp2) = must(store.resolve_group_ref(&reference), "resolve 2");
    assert_eq!((r1.clone(), fp1.clone()), (run_id.clone(), "a".repeat(64)));
    assert_eq!((r2, fp2), (r1, fp1));

    // Malformed refs are usage errors.
    for bad in [
        "nope",
        "abc:aaaaaaaaaaaa",
        "01ARZ3:xyz",
        "01ARZ3:aaaaaaaaaaa",
    ] {
        assert!(parse_group_ref(bad).is_err(), "accepted {bad:?}");
    }
    // Well-formed but unknown group.
    let err = match store.resolve_group_ref(&format!("{}:bbbbbbbbbbbb", &run_id.as_str()[..6])) {
        Ok(_) => panic!("unknown group accepted"),
        Err(e) => e,
    };
    assert!(
        matches!(err, StoreError::GroupNotFound { .. }),
        "got {err:?}"
    );
}

/// ADR-027 (round 2): the per-run redaction record now also carries
/// the producing run's `[redact] extra_patterns`, so a reader with a
/// different config can still redact raw windows. The field is
/// additive: a `secrets.json` written before this change (only
/// `secrets`) must still deserialize, and a run with neither input
/// writes no file at all.
#[test]
fn run_secrets_record_patterns_and_stay_backward_compatible() {
    use fasttest_store::{RunSecrets, read_run_secrets, write_run_secrets};

    let tmp = TempDir::new("run-secrets");
    let dir = tmp.join("state");
    let id = new_run_id();
    let run_dir = |id: &fasttest_core::RunId| dir.join("runs").join(id.as_str());
    must(std::fs::create_dir_all(run_dir(&id)), "mkdir run dir");

    // Neither input: nothing is written, readers fall back to their
    // own environment/config.
    must(
        write_run_secrets(&dir, &id, &RunSecrets::default()),
        "write empty",
    );
    assert!(
        read_run_secrets(&dir, &id).is_none(),
        "an empty record writes no secrets.json"
    );

    // Round trip both inputs.
    let id2 = new_run_id();
    must(std::fs::create_dir_all(run_dir(&id2)), "mkdir run dir 2");
    must(
        write_run_secrets(
            &dir,
            &id2,
            &RunSecrets {
                secrets: vec!["Xk9token_live_ABC12345".to_owned()],
                patterns: vec!["zzqr-[0-9]{4}".to_owned()],
            },
        ),
        "write both",
    );
    let read = read_run_secrets(&dir, &id2).unwrap_or_else(|| panic!("record missing"));
    assert_eq!(read.secrets, vec!["Xk9token_live_ABC12345"]);
    assert_eq!(read.patterns, vec!["zzqr-[0-9]{4}"]);
    assert_eq!(
        mode_of(&run_dir(&id2).join(fasttest_store::RUN_SECRETS_FILE)),
        0o600,
        "secrets.json stays 0600"
    );

    // A pre-change file (only `secrets`, no `patterns`) still reads,
    // with an empty pattern list.
    let legacy = new_run_id();
    let legacy_path = run_dir(&legacy).join(fasttest_store::RUN_SECRETS_FILE);
    must(
        std::fs::create_dir_all(legacy_path.parent().unwrap_or(&dir)),
        "mkdir run dir",
    );
    must(
        std::fs::write(&legacy_path, br#"{"secrets":["legacy_secret_value"]}"#),
        "write legacy",
    );
    let read = read_run_secrets(&dir, &legacy).unwrap_or_else(|| panic!("legacy unreadable"));
    assert_eq!(read.secrets, vec!["legacy_secret_value"]);
    assert!(read.patterns.is_empty(), "legacy file reads empty patterns");
}
