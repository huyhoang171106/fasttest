# Research Findings

Labels: **[V]** verified locally on 2026-12-09, **[D]** taken from official docs or prior knowledge but not re-run here, **[H]** hypothesis or unbenchmarked claim.

## 1. Environment
- [V] rustc 1.98.1 and cargo-nextest are installed. Rust builds go through `igl` (cargo-compatible; `fmt`, `clippy`, `test` and `coverage` subcommands exist).
- [V] Go 1.27.1, Node 24.21, vitest 5.1.2, pytest 9.1.1 and Maven 3.8.7 are present. **tsc and dotnet are not installed globally**, so tsc fixtures must come from a project-local `node_modules/.bin/tsc`; `npx tsc` resolves the unrelated `tsc` npm package (B R1 probe).
- [V] Disk: 31 GB free, which is below the 30 G hygiene threshold in user rules once builds start. `igl clean` and `igl cas gc` are part of the workflow.
- [V] Current crate versions: `rmcp` 3.12.1 (the official Rust MCP SDK) and `rusqlite` 0.43.0.

## 2. Runner machine-readable outputs
| Runner | Stable structured output | Notes |
|---|---|---|
| cargo build/check/clippy | [D] `--message-format=json` (stable) | rustc diagnostics carry spans, a code and `rendered` |
| libtest (`cargo test`) | [D] `--format json` is **unstable** (nightly, `-Z unstable-options`) | the stable path is a text grammar or nextest |
| nextest | [V] `--message-format libtest-json[-plus]` (experimental); [D] JUnit XML via profile config (stable) | JUnit is the stable choice |
| pytest | [D] `--junitxml` (core) | frames come from the `<failure>` text; collection errors appear as `<error>` |
| vitest | [D] `--reporter=json --outputFile`, `vitest related <files>`, `--changed` | the native module graph |
| jest | [D] `--json --outputFile`, `--findRelatedTests` | |
| go test | [D] `-json` (test2json, stable) | |
| tsc | [D] `--pretty false` gives `file(line,col): error TSxxxx: msg` | |
| Maven/Gradle | [D] surefire `TEST-*.xml` and Gradle `test-results/**/*.xml` (JUnit-like) | |
| dotnet | [D] `--logger trx` | |

Conclusion: a shared JUnit parser covers nextest, pytest, Maven, Gradle and many JavaScript runners.

## 3. Process supervision (Linux)
- [D] `std::os::unix::process::CommandExt::process_group(0)` is stable, so no `unsafe` `setsid` is needed for group creation.
- [D] `prctl(PR_SET_PDEATHSIG)` on the child needs `pre_exec` (`unsafe`). Superseded by ADR-003/004: the supervisor sets it on itself via `rustix`, and `forbid(unsafe)` stays.
- [D] A process that calls `setsid` itself escapes `killpg`. Robust containment needs cgroup v2 (systemd `--scope` or a direct cgroupfs write). That is deferred, and the limitation is documented.
- [D] Pipe-buffer deadlock: both pipes must be drained concurrently, either with a thread per pipe or with poll.

## 4. Prior art (user-supplied, not benchmarked by us)
- testmcp: progressive-disclosure MCP tools, which is the shape we adopt. [H] Its quality is unknown.
- RTK `rtk test`: output filtering. That is the wrap-mode equivalent.
- cargo-mcp: structured cargo diagnostics.
- rpytest: [H] its claim of 1.9x on 480 tests comes from the author.
- pytest-testmon: coverage-based selection. It can miss data-file dependencies.
- All "80–90% token reduction" and "5–10x" claims are **[H]** until `docs/verification/BENCHMARKS.md` has measurements.

## 5. Reviewer availability (protocol record)
- `agy`: the Antigravity CLI. Every Gemini model, including **Gemini 4 Neon**, returned `RESOURCE_EXHAUSTED (429) … Resets in 86h54m` [V]. `--model claude-opus-5-5 --effort high` works [V].
- **`neon` = the Gemini 4 Neon model inside agy, which is unavailable.** Tried and failed:
  - codex: `gpt-6.2-sol`, `gpt-6-astra` and `gpt-6` are "not supported when using Codex with a ChatGPT account" [V].
  - opencode `openai/gpt-6-astra`: no auth [V].
  - HF Kimi-K3.1-Pro: no credits [V].
- Working substitute: Orca agent `opencode` with `--model 9router/openkodo/deepseek-v4.1-flash-1017`. `--effort high` was refused for that model [V]. The opencode TUI reported running "Hy4 flash · Free OpenCode API · high", so the model actually used may differ from the one requested. This is recorded as a limitation.
- Consequence: the "agy" reviewer runs Claude Opus 5.5, which is the same model family as the lead (Claude Opus 5.5). That reduces independence. The neon-substitute gives a cross-family view.

### Update (user directive: "use antigravity Neon, not Opus")
- [V] `agy --model "Gemini 4 Neon (High)"` works when given the display name; the slug `gemini-4-neon` had returned 429 earlier.
- **Reviewer A = Orca `antigravity` agent with `--model "Gemini 4 Neon (High)"`.** Its outputs are `reviews/r1-agy-neon.md` and later rounds.
- **Reviewer B = Orca `opencode` agent** (DeepSeek V4.1 requested; the TUI showed "Hy4 flash"). Its outputs are `reviews/r*-neon.md`. The file prefix "neon" is historical, and this reviewer is **not** Gemini Neon.
- `reviews/r1-agy-opus.md` was an earlier R1 from agy running Claude Opus 5.5. The Opus run was stopped by user directive. Its R1 is kept as supplementary evidence and is not counted as one of the two reviewers. `r1-agy.md` is a symlink kept for a reviewer already in flight.

## 6. Probes contributed by reviewers (not re-run by the lead; re-verified at P1 fixture capture)
- vitest 5.1.2 `--reporter=json` writes `.vitest/json/output.json` unless given `--outputFile` (A R1).
- pytest 9.1.1: a duplicate `--junitxml` suppresses the user's file; JUnit is absent after a kill; `classname` is not a node id (A R1).
- cargo 1.98.1: `Running …` goes to stderr and libtest to stdout; the panic header carries the thread id (A R1, O E1).
- igl `test --message-format=json` emits `test-suite-finished` events (A R1).
- nextest exits 4 on zero tests; it has no `--junit` flag; `--tool-config-file` works (A R1, O E4).
- go 1.27: a subtest panic stack is printed under the parent (A R1).
- pytest `PYTEST_ADDOPTS` and `GOFLAGS=-json` pass through wrappers (O E12, E15).
