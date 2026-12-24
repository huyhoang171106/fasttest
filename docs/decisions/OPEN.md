# Unresolved questions and rejected alternatives

## Unresolved (a human decision is needed before the phase noted)
| ID | Question | Default if no answer | Needed by |
|---|---|---|---|
| U1 | Should a passing subset scope exit 7, or exit 0 with `verified:false`? | 7 (ADR-008); `--allow-unverified` gives 0 for humans (A2 L-M6) | P1 |
| U2 | Should `PassedWithFlaky` exit 1 by default? | 1; `--flaky pass` opts out | P4 |
| U3 | Should projects commit `fasttest.toml`, or keep it local only? | Optional, committed if present | P2 |
| U4 | ~~Is `--isolate=cgroup` worth supporting given its systemd-user dependency?~~ **Resolved in P8 (ADR-025):** shipped opt-in, Linux only, via `systemd-run --user --scope` + `cgroup.kill`; unavailable hosts fail exit 3, never silently unisolated. Measured overhead ~10 ms/run (`bench.md` 2026-12-10). | — | — |
| U5 | ~~Orphan sweep default~~ **Resolved by A2 L-H5:** sweep after abnormal ends only; clean exit counts and warns; `--sweep-orphans` opts in. | — | — |
| U6 | Should fasttest publish to crates.io, or ship only GitHub release binaries? | Release binaries | P9 |

## Rejected alternatives
| Alternative | Why rejected | Reviewer |
|---|---|---|
| Masking numbers and strings in the grouping fingerprint | Merges distinct failures (`401` vs `500`) | B L1, A2 |
| Fingerprinting only the first message line | Merges `assert_eq!` left/right variants | B A2 |
| `libc` + `pre_exec` | Breaks `forbid(unsafe)` | B L2 |
| `/bin/kill` subprocess for signals | Adds a process on the timeout path and gives no pidfd | B C1 (self-retracted) |
| Pipes for child output | Grandchildren holding the write end cause hangs; output is lost on SIGKILL | O §6 |
| `rmcp` + tokio in core | Async contagion, fast-moving 3.x major | ADR-002 |
| 9 crates | Cost without extra guarantees | B L8 |
| `pytest --lf` as "affected" | It is rerun, not selection | O §10.1 |
| Coverage selection (testmon) by default | Misses data-file dependencies; violates the "never silently skip" rule | B L9 |
| Allowlisting argv[0] for MCP ad-hoc commands | `npx`, `uv run` and `go run` are code-execution primitives | B A1 |
| Unredacted `read_raw` over MCP | Lets an agent exfiltrate secrets | B L5 |
| Detecting staleness from mtime | Unreliable after checkout | B L19, A2 B-M2 |
| `git add -A` into a temp index for the tree hash | Runs repo `clean` filters (code execution) and writes into `.git/` | A2 L-B1 |
| Caching the tree hash by `.git/index` stat | Working-tree edits do not touch the index; stale hash means false green | A2 B-H3 |
| `RLIMIT_FSIZE` as the output cap | Caps every artifact the tests write; silent truncation at the limit | A2 L-B2 |
| Denylist of dangerous runner flags over MCP | Unbounded: `-exec`, `--config` inline TOML, `-p`, `--globalSetup` all slip through | A2 L-B3 |
| Collision rehash with a domain separator | Makes ids depend on insertion order | A2 L-H4 |
| MCP resource templates for raw output | Duplicate tool surface and redaction logic | A2 B-M4 |
| Shipping first release at `schema_version: 2` | No v1 clients exist | A2 B-H1 |
| ~~Porting trim-2 to Rust~~ | Resolved: `trim-2` and the RankHint sidecar were removed entirely | ADR-041 (supersedes ADR-016) |
| An LLM summarizer on the critical path | Not deterministic; forbidden by the mission | Mission |
| Own distributed executor or remote cache | Duplicates nextest, xdist and Bazel; weakens verification | ADR-018 |
| In-repo `.fasttest/` by default (lead R1; reversed in R3) | Unredacted logs leak into `docker build .` contexts and tarballs, `git clean -fdx` wipes history, watchers see writes. XDG state is the default; in-repo is an opt-in and the sandbox fallback. | A2 L-H6 |
| zstd compression of old raw files (A R1) | Adds a dependency. Retention caps already bound disk use. Revisit if `bench.md` shows retention pressure. | A Q4 |
| ~~Rust port of the trim-2 scorer (A R1)~~ | Resolved: removed with the Go sidecar in ADR-041 | ADR-041 (supersedes A D9) |
| `chunks.idx` cross-stream index (A R1) | Needs pipes. Merged streams for cargo test solve the only case shown to need ordering (ADR-021). | A §6.3 |
| Integer `RunId` with AUTOINCREMENT | Fragile on rebuild; ULID is simpler | B A5 |
