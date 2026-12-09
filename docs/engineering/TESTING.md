# Testing Strategy

| Layer | What | How | Gate |
|---|---|---|---|
| Unit (core) | normalize, mask, fingerprint, group, rank, budget, redact, sanitize, `RunStatus::derive` | `igl test -p fasttest-core` | every PR |
| Property | `fp_strict` is invariant under VOLATILE rewrites and changes under LITERAL rewrites; `cluster` is invariant under LITERAL rewrites; budget size ≤ max and counts conserved; `derive` truth table is exhaustive | proptest | every PR |
| Golden adapters | `tests/fixtures/<fw>/<case>/{raw.stdout,raw.stderr,artifacts/,fixture.toml,expected.json}` | insta; bless with `FASTTEST_BLESS=1` | every PR |
| Fuzz | every parser plus the JSON-RPC frame reader | cargo-fuzz (proposed); 60 s smoke | nightly / release |
| Exec integration | real child processes (`sh`, a helper test binary): timeout, group kill, `setsid` escapee, orphan sweep, SIGINT flush, non-UTF-8, 1 GB flood vs the output-size cap (artifacts not capped), stdin EOF, pidfd fallback | `igl test -p fasttest-exec` | every PR (Linux) |
| Store | migration from every previous version; corruption recovery; concurrent writers (2 processes); GC under a reader lease; `reindex` round trip | temp dirs | every PR |
| Selection | fixture git repos per ecosystem: classifier triggers, reverse closure, baseline ref survives `git gc`, worktree index path | temp git repos | every PR |
| Contract | CLI `--json` vs MCP `structuredContent` byte parity; exit-code table; error codes | built binary | every PR |
| MCP conformance | recorded transcripts from 2 real clients; cancel; detach and long-poll; unknown method; frame over 4 MiB | built binary | every PR |
| E2E | real repos: a Rust workspace, a pytest repo, a vitest repo, a go module | `scripts/e2e.sh` (P1 will create, R4-F8) | release |

Fixture rules:
- `[test]` Every fixture is real captured output. Its `fixture.toml` records the runner version, the command and the capture date.
- Hand-written logs are allowed only in the `malformed/` cases.
- Each framework needs these cases:
  - pass, fail, multi-fail-same-root
  - compile/collection error, timeout-partial, empty (zero tests)
  - malformed, huge (truncated)
  - parametrized, unicode/non-UTF-8

Never mock the layer under test. Exec tests spawn real processes.

A regression test must fail before its fix (AGENTS.md rule 6).
