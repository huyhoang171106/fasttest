<div align="center">

# fasttest

**Verified, distilled test, build, and lint runs for AI coding agents.**  
A single Rust binary (`7.28 MiB` stripped) that wraps 15+ runners, caps summaries at `4,096 B`, and keeps every raw byte recoverable.

<p>
  <a href="https://github.com/huyhoang171106/fasttest/actions/workflows/ci.yml"><img src="https://github.com/huyhoang171106/fasttest/actions/workflows/ci.yml/badge.svg" alt="verify"></a>
</p>

<p>
  <a href="#install--integrate">Install</a> &bull;
  <a href="#quickstart">Quickstart</a> &bull;
  <a href="#proof-measured">Proof</a> &bull;
  <a href="#what-it-does">What it does</a> &bull;
  <a href="#known-limitations-honest-list">Limitations</a> &bull;
  <a href="#build-from-source">Build</a> &bull;
  <a href="#agents-and-missions">Agents</a>
</p>

</div>

---

**fasttest** intercepts noisy test/build/lint output and returns a small, verified, structured summary — while storing redacted raw logs locally so you or your agent can inspect any failure group or byte range on demand.

- **Verified exit semantics:** `fasttest verify` runs full scope, never loads plugins, and exits `0` only when V1 holds.
- **Bounded output:** Summaries stay within `--summary-max-bytes` (default `4,096 B`), reaching **12.8–24.2×** raw-vs-summary compression at 100 injected failures ([Proof](#proof-measured)).
- **Nothing lost:** Drill into failure groups (`fasttest failures`, `fasttest detail`) or read raw stdout/stderr slices (`fasttest raw`).

<p align="center">
  <img src=".github/assets/bytes.svg" alt="Bar chart: at 100 failures, raw output is 98,146 B (cargo), 57,777 B (vitest), 52,551 B (pytest); fasttest summaries are about 4,050-4,094 B, 12.8x to 24.2x smaller" width="820">
</p>

> Your agent reads **~4 KB instead of ~100 KB** of passing noise and repeated stack traces. Failures are grouped by fingerprint, and every raw byte stays on disk for `fasttest raw`.

> **Honest caveat:** At 1 short failure, the structured JSON envelope can exceed raw output (`1,330 B` raw vs `1,430 B` summary = `0.9×` on 1 `pytest` failure). The compression win grows with failure count and output verbosity.

<p align="center">
  <img src=".github/assets/demo.gif" alt="fasttest terminal demo: raw pytest vs fasttest run --runner pytest and fasttest failures" width="820">
</p>

---

## Install & Integrate

Run [scripts/install.sh](scripts/install.sh) to build/install `fasttest` into `~/.local/bin` and automatically wire both the MCP server (`fasttest mcp`) and [AGENTS.snippet.md](docs/integrations/AGENTS.snippet.md) into all coding agents installed on your machine (Claude Code, Codex, Factory Droid, Pi, Prime Agent, Antigravity/Gemini, OpenCode, Cursor):

```sh
# From a local clone
./scripts/install.sh

# Or directly via curl
curl -fsSL https://raw.githubusercontent.com/huyhoang171106/fasttest/main/scripts/install.sh | bash
```

Flags: `--dry-run`, `--skip-build`, `--bin-dir <dir>`, `--no-mcp`, `--no-instructions`, `--uninstall`.

---

## Quickstart

### 1. CLI

```sh
# Run a suite and get a verified, bounded summary
fasttest run --runner cargo --json

# Full-scope verified run (never loads plugins, exits 0 only if V1 holds)
fasttest verify

# Inspect failure groups, occurrences, or raw stdout/stderr slices
fasttest failures
fasttest detail <group-ref>
fasttest raw <run-id> --stream stderr --offset 0 --len 4096

# Rerun only the failed tests from the last run
fasttest rerun <run-id>
```

### 2. MCP Server (9 tools over stdio)

Point any MCP-compatible coding agent to `fasttest mcp` (NDJSON over stdio):

```json
{
  "mcpServers": {
    "fasttest": {
      "command": "fasttest",
      "args": ["mcp"]
    }
  }
}
```

Available tools: `run_tests`, `get_run_status` (long-poll up to 50s), `get_failures`, `get_failure_detail`, `read_raw` (≤64 KiB redacted window), plus rerun/history/flaky/cancel tools.

---

## What it does

| Capability | Details |
|---|---|
| **15+ Runners** | `cargo`, `nextest`, `igl`, `pytest`, `vitest`, `jest`, `go`, `tsc`, `eslint`, `ruff`, `clippy`, Maven, Gradle, `dotnet`, Playwright |
| **Safe Selection** | `--affected [--base <run>]`, `--strategy failed-first`, `fasttest plan` (dry-run, spawns nothing) |
| **Failure & Flaky Intelligence** | Fingerprinted failure groups, SQLite WAL store (`fasttest history`, `fasttest flaky`, `fasttest gc`) |
| **Process Supervision** | `rustix` (no `unsafe`), `--timeout` / `--idle-timeout`, `--sweep-orphans`, opt-in Linux `cgroup` isolation (`--isolate cgroup`) |
| **Extensibility & Export** | Opt-in reporter plugins (`--plugin`), JSONL export sink (`fasttest export`), optional Go `RankHint` sidecar (`tools/fasttest-trim/`) |

See [PLAN.md](PLAN.md) for the authoritative plan and [docs/](docs/) for architecture, ADRs, and public contracts.

---

## Proof (measured)

Every number below is recorded in [docs/verification/bench.md](docs/verification/bench.md) and [docs/roadmap/PROGRESS.md](docs/roadmap/PROGRESS.md):

<p align="center">
  <img src=".github/assets/ratio.svg" alt="Bar chart: raw/summary ratio at 1 failure is 39.6x cargo, 1.9x vitest, 0.9x pytest; at 100 failures 24.2x, 14.1x, 12.8x" width="820">
</p>

| Corpus | Failures | Raw bytes | Summary bytes | Summary tokens | Raw / Summary |
|---|---:|---:|---:|---:|---:|
| `cargo-self` | 1 | 63,228 | 1,596 | 507 | 39.6× |
| `cargo-self` | 100 | 98,146 | 4,049 | 1,609 | **24.2×** |
| `pytest` | 1 | 1,330 | 1,430 | 440 | 0.9× |
| `pytest` | 100 | 52,551 | 4,091 | 1,661 | **12.8×** |
| `vitest` | 1 | 2,646 | 1,407 | 484 | 1.9× |
| `vitest` | 100 | 57,777 | 4,094 | 1,619 | **14.1×** |

**Gauntlet, 2026-12-12** ([final-scorecard.md](docs/verification/final-scorecard.md)):

| Axis | Result |
|---|---|
| Gold corpora (1,529 items, 8 splits, against rtk, headroom, caveman and tail) | 0 false greens on every split. Best ESR per KB on 7 of 8 splits. |
| Real CI logs (14,027 BugSwarm and build-study Maven/Gradle logs) | 0 / 6,732 false greens on failing logs. |
| Cache hermeticity (`diffverify`) | 0 / 52 false greens. |
| Warm cache hit (S/M/L × 4 runners) | 4.6–5.8 ms. |
| Live, 5 agents, 40 pairs (bare → fasttest) | Pass rate 0.950 → 0.975. Median turns 11 → 10. Median wall clock 79.7 s → 71.3 s. Median tokens 308k → 275k. None of these differences is significant. |

- **Status:** P0–P9 complete. `fasttest verify` on this repo exits `0`.
- **E2E suite:** 159 passed / 0 failed / 1 blocked (`VAL-COVISO-005` macOS branch, unexecuted on Linux host).
- **Binary size:** `7.28 MiB` stripped release (`12.86 MiB` unstripped), within the `≤10 MiB` budget.

---

## Known limitations (honest list)

- **Windows: unsupported.** Job Objects are not shipped; `fasttest doctor` says so. No Linux guarantee (`pidfd`, subreaper, `cgroup`) applies there.
- **macOS: best-effort.** Process-group supervision only, orphans reported as unknown, no `cgroup`. The macOS code paths are exercised only by unit-level wording tests — they are recorded as unexecuted-on-host in `PROGRESS.md`, never claimed as run.
- **OTLP sink and hermetic cache: deferred** (measured rationale in `bench.md` P9 entry / ADR-026). JSONL export ships instead.
- **`cargo deny` has not been run** — the tool is absent on the build host (known G4 gap, listed in `CHANGELOG.md`).
- **Coverage-tier selection (`--select=coverage`) is deferred:** always Full with `coverage_tier_deferred` (ADR-024).

---

## Build from source

Requires Rust, `igl` (or `cargo` fallback), `fd`, and `rg`.

```sh
scripts/verify.sh   # formatting, clippy, and test suite
scripts/smoke.sh    # build + run --help smoke check
```

```
crates/fasttest-core/    pure domain core (no I/O)
crates/fasttest-exec/    process supervisor (rustix, no unsafe)
crates/fasttest-store/   SQLite WAL store
crates/fasttest/         CLI + MCP binary
tools/fasttest-trim/     optional RankHint Go sidecar
```
