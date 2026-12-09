# Engineering Standards

Each rule names how it is enforced:

| Tag | Enforced by |
|---|---|
| `[type]` | the type system or crate visibility |
| `[lint]` | rustfmt or clippy, via the workspace `[lints]` |
| `[test]` | an automated test |
| `[script]` | `scripts/verify.sh` |
| `[review]` | judgment only |

Architecture: `docs/architecture/ARCHITECTURE.md`. Decisions: `docs/decisions/ADR.md`.

## 1. Architecture
- `[type]` **Crate direction:**
  - `core` depends on no other workspace crate.
  - `exec` and `store` depend only on `core`.
  - The bin depends on all of them.

  Cargo rejects any other edge (ADR-001).
- `[script]` `cli` and `mcp` call only `service`. `verify.sh` fails on any `use crate::(exec|store|select)` match under `crates/fasttest/src/cli` or `crates/fasttest/src/mcp`; a missing boundary dir is a hard failure and the gate carries a seeded-violation self-test (R4-C1).
- `[type]` `fasttest-core` does no I/O. Parsers take `&mut dyn Read` or `&[u8]`, and the crate does not depend on `std::fs`. `[lint]` Enforcement is the P0 task-2 `clippy.toml` deliverable (R4-U1): fully qualified `disallowed-methods` paths (`std::fs::read`, `std::fs::File::open`, `std::env::var`, … — wildcards are not valid clippy config), wired through workspace `[lints]`, with a negative test observing lint failure. Until it lands, ADR-001 says "will enforce in P0".
- `[type]` Keep items private by default. Use `pub` only across crates.
- `[review]` Add a trait only when it has two implementations. The exceptions are `Adapter` and `LineSelector`, which have two implementations from day one.

## 2. Rust
### 2.1 Lints
`[lint]` Workspace `Cargo.toml`:
```toml
[workspace.lints.rust]
unsafe_code = "forbid"          # ADR-003; OS calls via rustix
[workspace.lints.clippy]
all = { level = "deny", priority = -1 }
unwrap_used = "deny"
expect_used = "warn"
dbg_macro = "deny"
todo = "deny"
print_stdout = "deny"           # stdout belongs to JSON output / MCP framing; only cli::render may allow it
```
- `unwrap` is allowed in tests.
- `[lint]` `igl fmt --check` must pass. Use edition 2024.

### 2.2 Errors
- `[type]` Each library crate has a `thiserror` enum. `anyhow` is allowed only in `main.rs`.
- `[review]` Never discard a `Result` silently. Every `let _ =` gets a one-line reason.
- `[test]` Parsers never panic. Every parser has a fuzz target, and CI runs a 60 s smoke fuzz on each.

### 2.3 Concurrency and resources
- `[review]` The code is synchronous: `std::thread` and channels. There is no async runtime (ADR-002).
- `[type]` A child process is owned only through `exec::Supervised`. Its `Drop` performs the escalation sequence.
- `[test]` Memory stays bounded:
  - parsers read line by line, with a 64 KiB line cap
  - messages are capped at 8 KiB
  - frames are capped at 64
  - no file is ever read whole, except snippet files of at most 2 MiB

### 2.4 Dependencies
`[review]` A new crate needs all of these:
- It replaces more than about 50 LOC, or it covers a correctness-critical format.
- It has had a release in the last 18 months.
- It is MIT, Apache-2.0 or BSD licensed.
- It gets an ADR line.

Pre-approved crates:
- serde, serde_json, quick-xml, regex, sha2, thiserror, anyhow
- clap, toml, rusqlite (`bundled`), ulid
- rustix (`process`, `fs`), signal-hook
- proptest (dev), insta (dev)

`libc` is **not** approved (ADR-003).

`[script]` **(proposed)** `cargo deny check`, once cargo-deny is installed.

## 3. Reliability
`[test]` unless noted:
- Raw output is written before parsing, and every summary lists the raw paths.
- No diagnostic is silently dropped: `sum(shown) + truncated == totals` (ADR-015).
- Timeout, cancel and Ctrl-C kill the whole process group. The summary is still written, and the DB row is finalized (ADR-004).
- Success follows V1 only (ADR-007). For Build and Lint invocations the "≥1 test" rule does not apply; they need zero error diagnostics instead.
- A crash of fasttest leaves a `running` row, which the next start marks `abandoned`.
- `[review]` Never weaken a status to make a test pass.

## 4. Contracts
- `[test]` `docs/architecture/CONTRACTS.md` is normative. `tests/contract/` holds goldens for every example in it.
- `[review]` Breaking a contract requires all three, in the same change:
  - a `schema_version` bump
  - updated goldens
  - an ADR

## 5. Performance
- `[review]` The critical path is deterministic: no ML and no network.
- `[review]` Numbers are published only with an entry in `docs/verification/bench.md` (method: `BENCHMARKS.md`).

## 6. Testing
See `TESTING.md`.
