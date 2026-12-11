//! Help texts (golden-covered in `tests/contract/`).

pub const GENERAL_HELP: &str = "\
fasttest — verified, distilled test/build/lint runs

usage: fasttest <command> [flags] [-- <runner args>]
       fasttest <runner cmd...>   same as run -- <runner cmd...> (fasttest cargo test, fasttest pytest -x)

commands:
  run       run a suite once (exits 0 only when verified)
  verify    full-scope run; exits 0 only if V1 holds, never loads plugins
  wrap      run an arbitrary command (CLI only, always unverified)
  plan      print the selection plan, spawns nothing
  status    is the current tree verified green?
  trust     trust this repo's fasttest.toml (sha256 record)
  cancel    cancel a run
  failures  list a run's failure groups, paged
  detail    one group's occurrences, paged
  raw       read a byte range of a run's stdout/stderr
  rerun     rerun exactly the failed tests of a run
  history   past outcomes for a test, group, or recent runs
  flaky     tests observed flaking across runs
  gc        retention housekeeping (100 runs / 1 GiB, leases+pinned kept)
  reindex   rebuild the store from runs/*/meta.json
  doctor    store health report
  export    JSONL export sink (one self-contained object per run)
  mcp       MCP stdio server (9 tools, NDJSON over stdio)

global flags:
  --root <dir>            repository root (default: nearest fasttest.toml/.git/manifest ancestor)
  --state-dir <dir>       state directory (env FASTTEST_STATE_DIR)
  --quiet                 suppress text output
  --color never|auto|always
  --help, -h              this help (per-command: fasttest <command> --help)

durations use 90s|5m|1h form; --timeout defaults to 30m.
Run `fasttest <command> --help` for per-command flags.
";

const RUNTIME_FLAGS: &str = "\
runtime flags:
  --timeout <dur>         wall-clock deadline (default 30m)
  --idle-timeout <dur>    cancel when output stops growing (off by default)
  --summary-max-bytes N   JSON summary cap (default 4096, minimum 1024)
  --max-raw-bytes <size>  combined stdout+stderr cap (default 64MiB)
  --flaky fail|pass       exit code for PassedWithFlaky (default fail)
  --isolate none|cgroup   strong isolation via systemd-run scope (Linux opt-in)
  --rank-hint <path>      RankHint sidecar reordering groups (opt-in, run/verify only)
  --sweep-orphans         sweep leftover processes also after clean exits
  --allow-empty           NoTests becomes an unverified pass (exit 7)
";

pub fn command_help(command: &str) -> Option<&'static str> {
    let text = match command {
        "run" => {
            "\
usage: fasttest run [--runner <fw>] [--suite <name>] [--affected [--base <run>]]
                    [--strategy failed-first] [--select=coverage] [runtime]
                    [--allow-unverified] [--plugin] [--explain] [--no-cache] [--json]
                    [-- <runner args>]

Runs the suite once and prints a distilled, verified summary.
Exit 0 requires V1 (full scope, parsed-or-better evidence, agreeing
exit, doctests complete, no plugin); an unverified pass exits 7
(--allow-unverified turns 7 into 0 for run/rerun only).
--select=coverage is an opt-in, currently deferred (ADR-024): it
always runs the full suite with reason coverage_tier_deferred and
reads no coverage map. It is never the default.
A pass whose inputs (tree, lockfiles, toolchain, env, args) are
unchanged replays from the hermetic cache; --no-cache or
FASTTEST_CACHE=0 always re-runs.

runners: cargo, nextest, igl, pytest, vitest, jest, go, tsc, eslint, ruff, clippy, maven, gradle, dotnet, playwright
"
        }
        "verify" => {
            "\
usage: fasttest verify [--runner <fw>] [--suite <name>] [runtime]
                       [--no-doctests] [--explain] [--json] [-- <runner args>]

Full-scope verification: exits 0 only when V1 holds. Never loads
plugins (--plugin and --allow-unverified are rejected). Combining
--suite with trailing runner args is a usage error.
"
        }
        "wrap" => {
            "\
usage: fasttest wrap [--timeout <dur>] [--json] -- <argv...>

Runs an arbitrary command under supervision with heuristic
evidence. Always unverified (exit 7 on pass). CLI only.
"
        }
        "plan" => {
            "\
usage: fasttest plan [--runner <fw>] [--base <run>] [--select=coverage] [--json]

Prints the selection plan and spawns nothing. --base takes a run
reference (prefix >= 6 chars or `last`), never a git ref.
--select=coverage shows the deferred coverage tier (always Full,
reason coverage_tier_deferred; ADR-024).
"
        }
        "status" => {
            "\
usage: fasttest status [--runner <fw>] [--suite <name>] [--json]

Exits 0 iff a verified run exists at the current tree hash for the
scope (all frameworks when unspecified), else 7.
"
        }
        "trust" => {
            "\
usage: fasttest trust [--revoke] [--json]

Records the sha256 of this repo's fasttest.toml in the state dir
(MCP suites require it). --revoke removes the record.
"
        }
        "cancel" => {
            "\
usage: fasttest cancel <run> [--json]

Signals a still-running run's supervisor; finished runs report
their phase unchanged.
"
        }
        "failures" => {
            "\
usage: fasttest failures [<run>|last] [--page N] [--json]

Lists failure groups in rank order. Pages are 1-based and sized
to the summary budget; an out-of-range page is empty (not an error).
"
        }
        "detail" => {
            "\
usage: fasttest detail <group_ref> [--offset N] [--limit N] [--json]

group_ref is <run_prefix>=6>:<fp_strict 12hex> from `failures`.
Occurrences page at --limit (default 50, max 200); each page is at
most 64 KiB. Unknown refs exit 2 (group_not_found).
"
        }
        "raw" => {
            "\
usage: fasttest raw <run> --stream stdout|stderr [--offset N]
                    [--len N<=65536] [--unredacted] [--json]

Prints an exact byte range of the run's raw stream, redacted
unless --unredacted (CLI only). Pruned runs exit 3 (raw_pruned).
"
        }
        "rerun" => {
            "\
usage: fasttest rerun [<run>|last] [--allow-unverified] [--json]

Reruns exactly the failed tests stored for the run (pytest,
cargo, nextest, vitest). Scope is `rerun`: a pass exits 7.
"
        }
        "history" => {
            "\
usage: fasttest history [--test <id>|--group <fp>] [--limit N] [--json]

Past outcomes, newest first. --limit defaults to 50, max 200.
Responses carry history_depth and aggregated (ADR-011); all
output is redacted.
"
        }
        "flaky" => {
            "\
usage: fasttest flaky [--json]

Tests whose outcome disagreed across recorded runs.
"
        }
        "gc" => {
            "\
usage: fasttest gc [--json]

Enforces retention caps (max_runs=100, max_raw=1GiB, whichever
first) over unpinned runs; leased, baseline and latest-failing
runs are kept. Pruned raw reads fail with raw_pruned (exit 3).
"
        }
        "reindex" => {
            "\
usage: fasttest reindex [--json]

Rebuilds the store from runs/*/meta.json (a corrupt state.db is
renamed aside, never deleted).
"
        }
        "doctor" => {
            "\
usage: fasttest doctor [--json]

Store health checks; exit 6 when a check fails.
"
        }
        "export" => {
            "\
usage: fasttest export [<run>|last] [--format jsonl] [--out <file>] [--json]

JSONL export sink (P9, ADR-026): one self-contained, redacted JSON
object per run (schema_version-stamped, CONTRACTS §2 shapes),
oldest first. Without a run reference every recorded run is
exported; with one, just that run. Output goes to stdout, or to
--out <file> (0600). Only --format jsonl is shipped; otlp is
deferred (no partial sink). CLI only (no MCP tool).
"
        }
        "mcp" => {
            "\
usage: fasttest mcp

MCP stdio server (hand-written JSON-RPC 2.0 over NDJSON stdio,
ADR-002/012): 9 tools with CLI --json parity, detach +
__supervise long-poll, soft deadline, progress and cancel.
Detached runs survive server shutdown.
"
        }
        _ => return None,
    };
    Some(text)
}

pub fn full_help(command: Option<&str>) -> String {
    match command {
        None => GENERAL_HELP.to_owned(),
        Some(name) => match command_help(name) {
            Some(text) => {
                let mut out = text.to_owned();
                if matches!(name, "run" | "verify") {
                    out.push('\n');
                    out.push_str(RUNTIME_FLAGS);
                }
                out.push_str("\nglobal flags: --root, --state-dir, --quiet, --color never|auto|always, --json where listed.\n");
                out
            }
            None => GENERAL_HELP.to_owned(),
        },
    }
}

pub const COMMANDS: &[&str] = &[
    "run", "verify", "wrap", "plan", "status", "trust", "cancel", "failures", "detail", "raw",
    "rerun", "history", "flaky", "gc", "reindex", "doctor", "export", "mcp",
];
