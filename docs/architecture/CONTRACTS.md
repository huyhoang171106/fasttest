# fasttest Public Contracts (schema_version 4)

This file is the single source of truth for every externally observable interface. Golden tests in `tests/contract/` assert every example here.

A breaking change requires all three of these, in the same change (AGENTS.md rule 5):
- a `schema_version` bump
- updated goldens
- an ADR

Adding an optional field is not a breaking change.

## 1. CLI

```
fasttest run     [--runner <fw>] [--suite <name>] [--affected [--base <run>]] [--strategy failed-first]
                 [--select=coverage] [RUNTIME] [--allow-unverified] [--plugin] [--explain] [--no-cache] [--json] [-- <runner args>]
fasttest verify  [--runner <fw>] [--suite <name>] [RUNTIME] [--no-doctests] [--json] [-- <runner args>]
                 # full scope; exits 0 only if verified; never loads plugins
  RUNTIME = [--timeout <dur>] [--idle-timeout <dur>] [--summary-max-bytes N] [--max-raw-bytes <size>]
            [--flaky fail|pass] [--isolate none|cgroup] [--sweep-orphans] [--allow-empty]
fasttest wrap    [--timeout <dur>] [--json] -- <argv...>         # CLI only, never MCP; always unverified
fasttest plan    [--runner <fw>] [--base <run>] [--select=coverage] [--json]  # Selection, spawns nothing
fasttest status  [--runner <fw>] [--suite <name>] [--json]      # is the current tree verified green?
fasttest trust   [--revoke] [--json]                            # trust this repo's fasttest.toml for MCP suites
fasttest cancel  <run> [--json]
fasttest failures [<run>|last] [--page N] [--json]
fasttest detail  <group_ref> [--offset N] [--limit N] [--json]   # group_ref = <run_prefix≥6>:<fp_strict 12hex, extended only on a 12-char collision in the run (ADR-042)>
fasttest raw     <run> --stream stdout|stderr [--offset N] [--len N≤65536] [--unredacted]
fasttest rerun   [<run>|last] [--json]
fasttest history [--test <id>|--group <fp>] [--limit N] [--json]
fasttest flaky   [--json]
fasttest gc      [--json]
fasttest reindex [--json]
fasttest doctor  [--json]
fasttest export  [<run>|last] [--format jsonl] [--out <file>] [--json]  # JSONL sink, CLI only (P9)
fasttest mcp
```

- **Global flags:**
  - `--root <dir>`. Default: the nearest ancestor holding `fasttest.toml`, `.git`, or a known manifest.
  - `--state-dir <dir>` (env `FASTTEST_STATE_DIR`). Default: see ARCHITECTURE §7.
  - `--quiet`
  - `--color never|auto|always`
- **Durations** use `90s`, `5m` or `1h` form.
- **`--timeout`** defaults to `30m`.
- **`--base <run>`** selects the stored manifest of a fasttest run reference
  (`<run_prefix≥6>` or `last`) as the selection baseline (ADR-009). It never
  resolves a git ref: no `git rev-parse`, no `git diff`, nothing written in
  `.git/`. An unknown run reference is a usage error (exit 2). The MCP
  `base` inputs (`run_tests`, `plan_tests`) have the same meaning.
- **Runner aliases** (ADR-030): `fasttest <runner word> ...` equals `fasttest run -- <runner word> ...`; on `run`/`verify` a first positional runner word starts the runner args. Additive: `schema_version` unchanged.
- **`verify --suite`** combined with trailing `-- <runner args>` is a usage
  error (exit 2), matching MCP `run_tests{verify:true}` (R4-G3).
- **`--select=coverage`** (`run`/`plan` only; rejected on `verify`, and with
  `--strategy`) is the opt-in P7 coverage tier (ADR-024). The tier is
  **deferred**: every coverage request resolves to a full run/plan whose
  `status.scope.reasons` include `coverage_tier_deferred`, and no coverage
  map is read. It is never the default and no config key enables it.
  Additive optional flag: `schema_version` unchanged.
- **Hermetic cache** (ADR-034): on by default for `run` (not `verify`, `--affected`, `--select=coverage` or `--base`). A passing run whose key (tree manifest, lockfiles and install markers, toolchain identity, installed Python packages, every env var, runner args) matches a stored pass replays it. Runs reading inputs the key cannot see (Cargo path dependencies or Go `replace` outside the root, an enclosing `go.work`, JS without an install marker, Python without any site-packages dir) bypass it. Opt out with `--no-cache` (run only, CLI) or `FASTTEST_CACHE=0`. Additive optional flag: `schema_version` unchanged.
- **`--isolate=cgroup`** (`run`/`verify` RUNTIME only; never MCP, no config
  key) is the opt-in P8 strong isolation (ADR-025): Linux-only, the child
  runs under `systemd-run --user --scope` with `MemoryMax`/`CPUQuota`
  limits and is killed via `cgroup.kill` (reaching `setsid` escapees) on
  every exit path. Where systemd-user is unavailable the run fails
  pre-spawn with `spawn_failed` (exit 3) — never silently unisolated,
  never a false pass. On macOS it errors the same way and `doctor`
  states the limitation (ADR-019). `schema_version` unchanged.
- **`export`** (P9, ADR-026) is the JSONL sink: one
  self-contained, redacted, `schema_version`-stamped JSON object
  per run (see §2). Without a run reference every run is
  exported oldest-first; output is stdout or `--out <file>`
  (0600). Only `--format jsonl` is shipped; `otlp` is deferred
  (usage error, no partial sink). CLI only; `schema_version`
  unchanged.

### Exit codes (ADR-008)
| Code | Meaning |
|---|---|
| 0 | Verified pass (V1), or a scoped pass: an explicitly filtered `run` that passed with every non-scope V1 conjunct (`verified: false`, ADR-031). |
| 1 | Failures: tests, build or lint errors, a crash, `PassedWithFlaky` (default; with `--flaky pass` it exits 0), or exit/parse contradiction. `PassedWithFlaky` is never `verified` (R4-G4/G6). |
| 2 | Usage or config error. |
| 3 | Infra error: spawn failed, runner aborted, collection error with no results. |
| 4 | Timeout, interrupt, or output limit. |
| 5 | Unverifiable: unparsed, zero tests, or missing artifact. |
| 6 | fasttest internal error. Raw output is preserved. |
| 7 | Unverified pass: a passing `affected`, `rerun`, `verify`-filtered or `wrap` run, or heuristic evidence. |

- **Precedence:** `2 > 6 > 3 > 4 > 1 > 5 > 7 > 0`.
- **Read-only commands** (`failures`, `detail`, `raw`, `history`, `plan`) exit with one of 0, 2, 3 or 6; see the error table in §2.
- **`status`** exits 0 when the tree is verified and 7 otherwise (2, 3 or 6 still apply on usage, infra or internal errors). 7 is a `status`-only carve-out from the read-only set above (R4-C2/G5).
- **`--allow-unverified`** turns 7 into 0 for `run` and `rerun` only.

## 2. JSON

### Envelope
```json
{ "schema_version": 4, "command": "run", "run_id": "01JF8Z…",
  "status": { "phase": "done", "verdict": "failed", "scope": {"kind":"affected","reasons":["…"]}, "verified": false, "exit_code": 1 },
  "data": { … }, "warnings": [ {"code":"orphans_killed","count":2} ], "next": [{"command":"failures","args":{}}] }
```

`next[]` elements are always objects with `command` (CLI) or `tool` (MCP)
plus `args`; raw strings are forbidden (R4-C5/G7, ADR-012/022).

### Errors
Error envelope (every response carries the envelope fields; `run_id` and
`status` are `null` and `next` is `[]` when not applicable, R4-C9/G8):
```json
{ "schema_version": 4, "command": "detail", "run_id": null, "status": null, "next": [],
  "error": { "code": "group_not_found", "message": "…", "hint": "fasttest failures last" } }
```

Error codes:
| `error.code` | exit |
|---|---|
| `usage`, `config_invalid`, `root_not_found`, `runner_not_detected`, `runner_ambiguous`, `output_flag_conflict`, `suite_not_found`, `command_not_allowed`, `config_untrusted`, `run_not_found`, `group_not_found` | 2 |
| `spawn_failed`, `run_still_running`, `run_limit`, `raw_pruned`, `store_unavailable`, `io` | 3 |
| `internal` | 6 |

Warning codes:
- `store_recovered`, `orphans_killed`, `orphans_remaining`, `orphans_unknown`
- `output_truncated`, `tree_hash_timeout`, `baseline_missing`, `retention_pinned_exceeds_budget`
- `fingerprint_collision`, `snippet_changed`, `selection_full_fallback`
- `doctests_not_run`, `plugin_failed`, `low_disk`, `state_in_repo`, `store_unavailable`
- `cgroup_capture_failed` (additive, ADR-025 follow-up: `--isolate=cgroup` requested but the scope cgroup path was never captured, so `cgroup.kill` handling was unavailable for that run; verdict/exit unchanged)

`store_recovered` additionally carries the exact `count` of runs recovery marked `abandoned` on that open, a bounded first-N sample in `ids` (at most 5 by default, further shrunk down to 0 if needed to stay within `summary_max_bytes`), and `truncated` (the number of omitted ids) whenever `count > ids.len()` (`{"code":"store_recovered","count":1,"ids":["01J…"]}`, or `{"code":"store_recovered","count":145,"ids":["01J…",…],"truncated":140}`; ADR-028).

### `run` / `verify` / `rerun` (default budget 4096 bytes, measured exactly)
```json
{
  "schema_version": 4, "command": "run", "run_id": "01JF8Z3K…",
  "status": { "phase": "done", "verdict": "failed", "scope": {"kind":"affected","tier":"native",
              "reasons":["2 changed files mapped by vitest related"]}, "verified": false, "exit_code": 1 },
  "data": {
    "framework": "vitest", "invocation": "test", "duration_ms": 4120, "tree_hash": "9c1e…",
    "totals": { "passed": 212, "failed": 50, "errored": 0, "skipped": 3, "flaky": 0,
                "xfailed": 0, "xpassed": 0, "timeout": 0, "not_run": 0 },
    "diagnostics_total": 0,
    "evidence": "structured",
    "groups_total": 2, "groups_shown": 2,
    "groups": [
      { "ref": "01JF8Z:a81f3c2e9b04", "origin": "test", "kind": "test_failure", "count": 49,
        "new": true, "flaky": false, "error_type": "TypeError",
        "message": "Cannot read properties of undefined (reading 'id')",
        "site": "src/auth/auth.service.ts:42:17",
        "tests": ["auth.service > login", "auth.service > refresh", "+47"],
        "snippet": { "start": 40, "lines": ["…","…","…"], "highlight": 42 },
        "cluster_id": "c3e1a0", "cluster_size": 1, "needs_raw": true, "evidence": "parsed" }
    ],
    "truncated": { "groups": 0, "tests": 47 },
    "distill": {
      "raw_bytes": 184123, "distilled_bytes": 1620, "compression_ratio": 113.66,
      "raw_error_count": 50, "root_cause_clusters": 2, "unclustered_anomalies": 0,
      "truncated_sections": ["tests"], "integrity_state": "fail"
    },
    "raw": {
      "stdout_bytes": 183211, "stderr_bytes": 912, "retained": true,
      "stdout_path": "…/runs/01JF8Z3K…/stdout", "stderr_path": "…/runs/01JF8Z3K…/stderr",
      "stdout_sha256": "<64-hex>", "stderr_sha256": "<64-hex>"
    }
  },
  "next": [{"command":"detail","args":{"ref":"01JF8Z:a81f3c2e9b04"}}, {"command":"verify","args":{}}]
}
```

Additive vNext self-quantification and causal fields (ADR-043, `schema_version = 4` unchanged):
- `data.distill`: `raw_bytes` (raw stdout + stderr bytes), `distilled_bytes` (exact UTF-8 byte length of the serialized JSON envelope), `compression_ratio`, `raw_error_count`, `root_cause_clusters`, `unclustered_anomalies`, `truncated_sections` (subset of `root_causes | cascading_siblings | messages | tests | snippets`), and `integrity_state` (`pass | fail | flaky | crash | timeout | empty | malformed | unparsed | unverified`).
- `data.raw`: adds lossless pointers `stdout_path`, `stderr_path` (omitted when `retained: false` or tight budget `<= 1536 B`) and `stdout_sha256`, `stderr_sha256` (empty `stderr_sha256` may be omitted under tight compact budgets `<= 1536 B`). When the state directory is unwritable, the run degrades explicitly with warning `store_unavailable`, `raw.retained: false`, and `verified: false`.
- `data.groups[]`: optional `causal_id`, `causal_role` (`root_cause | cascading | standalone | unclustered_anomaly`), and `cluster_members` (present when `> 1`). Under tight compact budgets (`<= 1536 B`), `groups[]` may omit optional `causal_*` metadata to preserve `site` and `message`.

When the supervisor's combined output cap ended the run or truncated
over-cap raw output (including on timeout, cancel, or low-disk ends),
`data.raw` carries an additive `limit` object (omitted entirely
otherwise) and `warnings` carries `output_truncated` whenever
`truncated` is true:
```json
"raw": { "stdout_bytes": 2097152, "stderr_bytes": 0, "retained": true,
         "limit": { "reason": "max_raw_bytes", "cap_bytes": 2097152,
                    "overshoot_bytes": 197902848,
                    "truncated": true, "after_exit": true } }
```
`reason` is `max_raw_bytes` or `low_disk`; `cap_bytes` is the
configured cap at run time; `overshoot_bytes` is what the child
actually produced past the cap (measured before the artifact was cut
back); `truncated` means the raw files were cut back to the cap
(preserving head + tail per stream and a 25% stderr floor so neither
flush markers nor stderr-only diagnoses are starved); `after_exit`
means only the post-exit combined-size check caught the overrun (a
fast writer that finished inside one 250 ms size poll). The recorded
limit is persisted in `meta.json` and re-rendered by later reads.

Invariants (golden + property tests):
- `groups` is ordered by rank.
- `totals.flaky` counts testcases whose final outcome is a pass but whose runner recorded a failed earlier attempt (nextest retries, `<flakyFailure>`/`<flakyError>`/text `FLAKY`). They are also counted in `totals.passed`; `flaky > 0` makes `status.verdict` `passed_with_flaky` (exit 1 by default, 0 only under `--flaky pass`, never `verified`; VAL-CORE-007).
- The sum of `count` over shown plus hidden groups equals failing test occurrences (`origin = test`) plus `diagnostics_total` (build, lint, collection, crash, harness).
- A `ref` stays stable for as long as the run is retained. When two groups in one run share the first 12 hex chars of `fp_strict`, the listed ref for each colliding group is extended (16/24/32/full hex) until distinct, and `detail` accepts the extended form (ADR-042). Run prefixes match case-insensitively when no exact-case run matches (agents routinely lowercase refs).
- `needs_raw` (omitted when false) marks a group whose stored message alone cannot support a diagnosis — heuristic-only evidence, empty message, a fallback site with no line, or message bytes past the 8 KiB fingerprint cap — and any group whose summary message was compressed at its shown level. Readers should pull `detail`/`raw` for it (ADR-042). `evidence` (L2 groups only) is the representative's minimum field evidence: `heuristic|parsed|structured`.
- The serialized size is at most `summary_max_bytes` (minimum 1024).
- `status.verdict` is terminal. A run still in progress has `status.phase = "running"` and no verdict; `phase ∈ running|done|abandoned`. Every terminal example carries `"phase":"done"` (R4-C10/G9).
- Every `next[]` element is an object (`{command,args}` on CLI, `{tool,args}` over MCP); a golden asserts `next[0]` is an object, never a string (R4-C5/G7).

### `export` (JSONL sink, P9)
One JSON object per line per run, no envelope wrapper (the sink
payload is the output, with or without `--json`):
`{schema_version, type:"run", run_id, kind, framework, invocation,
scope, status{phase,verdict,scope,verified,exit_code}, totals,
tree_hash, git_head, started_at, ended_at, raw_bytes, argv, cwd,
parent_run_id, tests[{test,attempt,outcome,duration_ms}],
groups[{ref, fp_strict, fp_stable, rank, origin, kind, count,
error_type, message, site, tests, cluster_size}]}`.
A run the supervisor's output cap ended additionally carries
`raw{limit{reason,cap_bytes,overshoot_bytes,truncated,after_exit}}`
— the same object as the run envelope's `data.raw.limit` (§2) and a
lossless projection of the stored `meta.json` `raw_limit`. An
uncapped run omits `raw` entirely, exactly as `meta.json` omits
`raw_limit`; the field is additive and optional, so `schema_version`
stays 1.
Records match the `meta.json`/§2 shapes and are redacted exactly
like the read surfaces (T3). Re-parsing each line and comparing
`run_id`/`totals`/`groups[].fp_strict` against the run envelope,
plus `raw.limit` against `meta.json` `raw_limit` for a capped run,
is the contract test (VAL-ECO-001).

### `detail`
- `occurrences[]` is paginated:
  - Paging fields: `offset`, `limit` (default 50), `total`, and `next_offset`.
  - Each occurrence has `test`, `params`, `raw_span{stream,start,end}`, and `frames[{file,line,col,func,origin}]`.
- `new` — the group's `fp_stable` appears in no run started before this
  one, the same definition the run summary and `failures` use (ADR-011;
  additive, `schema_version` stays 1).
- `cluster_id` — the group's cluster key rendered as 6 hex (ADR-006).
  Sibling groups that share a cluster share this id while keeping
  distinct `ref`s; it is not derived from `fp_stable`.
- `cluster_siblings[]`
- `history{first_seen_run, last_seen_run, seen_runs, aggregated}`
- `snippet{…, changed_since_run}` — true when the current file content
  differs from the stored snippet **or when the file can no longer be
  read** (deleted between the run and the read).
- `fingerprint_inputs`
- A page is at most 64 KiB in total: message, `fingerprint_inputs`, siblings and occurrence views all count toward the cap. At most 50 sibling refs are listed; the rest collapse into one `"+N"` entry (ADR-042).
- `raw` paging is in original byte space: `offset`, `next_offset`, `total_bytes` and `truncated` count raw bytes, while `len` counts returned (post-redaction) bytes. Page with `next_offset` (ADR-042).

### MCP `run_tests` while still running
Response: `{ "status": {"phase":"running", …}, "data": {"done": 120|null, "failed": 3|null, "stdout_bytes": 81234, "stderr_bytes": 0, "elapsed_ms": 50021, "approximate": true} }`. `done` and `failed` are null when the runner gives no line progress.

## 3. MCP (stdio, hand-written JSON-RPC 2.0, ADR-002/012)

Each tool result carries:
- `structuredContent`: the CLI `--json` envelope, byte-identical.
- `content[0].text`: the text rendering.

The whole `tools/list` response is at most 5 KB (golden-measured).

| Tool | Input | Notes |
|---|---|---|
| `run_tests` | `{suite?: string, runner?: enum, affected?: bool, verify?: bool, base?: string, args?: string[]≤64, timeout_s?: 1..86400, max_bytes?: 1024..65536, detach?: bool}` | `args` checked against the adapter allowlist; see below |
| `get_run_status` | `{run_id: string, wait_s?: 0..50}` | long-poll |
| `get_failures` | `{run_id?: string, page?: int}` | |
| `get_failure_detail` | `{ref: string, offset?: int, limit?: 1..200}` | |
| `read_raw` | `{run_id, stream: "stdout"\|"stderr", offset?: int, len?: ≤65536}` | always redacted |
| `rerun_failed` | `{run_id?: string, detach?: bool}` | |
| `plan_tests` | `{runner?: enum, base?: string}` | spawns nothing |
| `test_history` | `{test?: string, group?: string, limit?: ≤200}` | |
| `cancel_run` | `{run_id: string}` | cancels a detached or running run |

The MCP `runner` enum is exactly: `cargo`, `nextest`, `igl`, `pytest`,
`vitest`, `jest`, `go`, `tsc`, `eslint`, `ruff`, `clippy`, `maven`,
`gradle`, `dotnet`, `playwright`. It excludes `generic` (ad-hoc `wrap` is
CLI-only, ADR-012) and the shared JUnit parser, which is not a selectable
runner. Any other value, including `"generic"`, is a usage error before
anything is spawned (R4-G11).

Constraints on `run_tests`:
- Exactly one of `suite` or `runner` is allowed; auto-detect is used when both are omitted.
- `verify` excludes `affected` and `args`.
- Every flag in `args` (`--f v` and `--f=v`) must be on the adapter's **allowlist** of selection, filter and verbosity flags (ADR-012). Positional paths must resolve inside the root. Otherwise: `error.code = command_not_allowed`.
- `suite` from a repo `fasttest.toml` needs `fasttest trust` first. Otherwise: `config_untrusted`.
- At most `max_active_runs` (default 1) active runs per workspace. Otherwise: `run_limit`.

Timing and cancellation:
- **Soft deadline.** Default 50 s, configurable; returns the running envelope. The supervisor continues. A `fasttest mcp` shutdown does **not** kill detached runs.
- **Progress.** `notifications/progress` every 2 s when a `progressToken` is supplied.
- **Cancellation.** `notifications/cancelled` cancels a non-detached run, and no response is sent for that request id. `cancel_run` cancels any run.
- **`isError`** is true only for exit codes 2, 3 and 6 and for protocol errors. Test and build failures are `isError: false` (ADR-022).

Annotations:

| Tool | Hints |
|---|---|
| `read_raw`, `get_*`, `plan_tests`, `test_history` | `readOnlyHint=true` |
| `run_tests`, `rerun_failed`, `cancel_run` | `openWorldHint=true`; `destructiveHint` not set (project code runs unsandboxed) |

Protocol versions are a const list. The server negotiates the newest version the client also supports.

## 4. Configuration `fasttest.toml` (optional, ADR-020)
```toml
[project]
default_runner = "vitest"
vendored = ["third_party/**"]
[suites.unit]                      # named suites, the MCP-safe way to run custom commands
argv = ["cargo", "nextest", "run", "--workspace"]
[run]
timeout = "30m"
max_raw_bytes = "64MiB"            # stdout + stderr combined
summary_max_bytes = 4096
grace = "2s"
mcp_soft_deadline = "50s"
flaky = "fail"
sweep_orphans = false              # sweep after timeout/cancel is always on
max_active_runs = 1
[select]
always_full_globs = ["fixtures/**", "**/*.snap"]
max_changed_ratio = 0.30
[retention]
max_runs = 100
max_raw = "1GiB"
results_runs = 1000
[redact]
extra_patterns = []
env_allowlist = []
[runner.pytest]
args = []
```

- **Unknown keys** are an error, except keys prefixed `x_`.
- **Trust.** A repo file is untrusted for MCP suite execution until `fasttest trust`. Plugin paths are accepted only from user-global config `~/.config/fasttest/config.toml` or CLI flags.
- **Env mapping** is `FASTTEST_<SECTION>_<KEY>`, for example `FASTTEST_RUN_TIMEOUT` and `FASTTEST_RETENTION_MAX_RUNS`. Nested tables flatten by joining every path segment with `_` and uppercasing: `[suites.unit]` key `argv` is `FASTTEST_SUITES_UNIT_ARGV`, `[runner.pytest]` key `args` is `FASTTEST_RUNNER_PYTEST_ARGS` (R4-G14). Env vars never create a new `[suites.*]` or `[runner.*]` entry: naming an undefined suite/runner via env is a config error, not a new suite.
- **CLI-only flags** (no `fasttest.toml` key, no env mapping, absent from `[run]`): `--idle-timeout`, `--isolate`, `--allow-empty`, `--explain`, `--plugin` (R4-G15).
- **Precedence:** CLI > env > file > default.

## 5. On-disk layout
See ARCHITECTURE §7.
- **Modes:** directories 0700, files 0600.
- **`meta.json`** is self-contained: argv, env fingerprint, tree hash, status, totals, groups with fingerprint inputs, and `schema_version`. It is enough for `reindex`. Its derived text (messages, error types, symbols, frame functions, fingerprint inputs, snippet lines) is redacted at write time (ADR-027). An optional, additive `recovered_runs` list (absent when empty) records the stale runs this run's writer open marked `abandoned`, so a later reconstruction re-renders the same `store_recovered` warning (ADR-028).
- **`runs/<ulid>/secrets.json`** records the producing run's redacted secret values and `[redact] extra_patterns` (0600, additive; absent when the run collected none) so a later session that never saw those environment variables or config can still redact raw windows and snippet source (ADR-027). It is not part of any JSON contract.

## 6. SQLite DDL (migration 0001; every table STRICT)
```sql
CREATE TABLE runs(id TEXT PRIMARY KEY, scope_key TEXT NOT NULL, parent_run_id TEXT, kind TEXT NOT NULL,
  scope_json TEXT NOT NULL, framework TEXT NOT NULL, invocation TEXT NOT NULL, argv_json TEXT NOT NULL,
  cwd TEXT NOT NULL, env_fp TEXT NOT NULL, tool_versions_json TEXT, tree_hash TEXT, git_head TEXT,
  status TEXT NOT NULL /* running|done|abandoned */, verdict TEXT, verified INTEGER NOT NULL DEFAULT 0,
  exit_code INTEGER, supervisor_pid INTEGER, started_at INTEGER NOT NULL, ended_at INTEGER,
  raw_bytes INTEGER, raw_pruned INTEGER NOT NULL DEFAULT 0, schema_version INTEGER NOT NULL) STRICT;
-- ecosystem (rust|python|js|go|ts|jvm), not framework: cargo, nextest and igl share one TestId.
-- '' instead of NULL: SQLite treats NULLs as distinct in UNIQUE.
CREATE TABLE tests(id INTEGER PRIMARY KEY, ecosystem TEXT NOT NULL, file TEXT NOT NULL DEFAULT '',
  suite TEXT NOT NULL, name TEXT NOT NULL, params TEXT NOT NULL DEFAULT '',
  UNIQUE(ecosystem, file, suite, name, params)) STRICT;
CREATE TABLE results(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, test_id INTEGER NOT NULL
  REFERENCES tests(id), attempt INTEGER NOT NULL DEFAULT 0, outcome TEXT NOT NULL, duration_ms INTEGER,
  PRIMARY KEY(run_id, test_id, attempt)) STRICT;
CREATE TABLE manifests(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, path TEXT NOT NULL,
  mode INTEGER NOT NULL, digest TEXT NOT NULL, PRIMARY KEY(run_id, path)) STRICT;
CREATE TABLE groups(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, fp_strict TEXT NOT NULL,
  fp_stable TEXT NOT NULL, cluster TEXT NOT NULL, origin TEXT NOT NULL, kind TEXT NOT NULL, error_type TEXT,
  message TEXT NOT NULL, file TEXT, line INTEGER, symbol TEXT, count INTEGER NOT NULL, evidence_json TEXT NOT NULL,
  rank INTEGER NOT NULL, fp_inputs_json TEXT NOT NULL, snippet_json TEXT, cluster_size INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY(run_id, fp_strict)) STRICT;
CREATE TABLE occurrences(run_id TEXT NOT NULL, fp_strict TEXT NOT NULL, seq INTEGER NOT NULL, test_id INTEGER,
  raw_stream TEXT, raw_start INTEGER, raw_end INTEGER, frames_json TEXT,
  PRIMARY KEY(run_id, fp_strict, seq), FOREIGN KEY(run_id, fp_strict) REFERENCES groups ON DELETE CASCADE) STRICT;
CREATE TABLE test_stats(test_id INTEGER PRIMARY KEY REFERENCES tests(id), runs INTEGER, fails INTEGER,
  flips INTEGER, last_outcome TEXT, last_run_id TEXT, ewma_duration_ms REAL, flaky_score REAL) STRICT;
CREATE TABLE leases(run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE, holder_pid INTEGER NOT NULL,
  expires_at INTEGER NOT NULL, PRIMARY KEY(run_id, holder_pid)) STRICT;
CREATE INDEX leases_exp ON leases(expires_at);
CREATE INDEX runs_scope ON runs(scope_key, started_at DESC);
CREATE INDEX groups_stable ON groups(fp_stable);
CREATE INDEX results_test ON results(test_id, run_id);
```
