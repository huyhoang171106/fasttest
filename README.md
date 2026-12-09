# fasttest

A single Rust binary that wraps test/build/lint commands and returns a small,
verified, structured summary (plus recoverable raw output). See `PLAN.md` for
the authoritative plan and `docs/` for architecture, ADRs and contracts.

Status: **P0 scaffold only.** The 4-crate workspace compiles and the
verification gate is green; domain logic (P0 tasks 1-6 in
`docs/roadmap/ROADMAP.md`) is not implemented yet.

## Layout

```
crates/fasttest-core/    pure domain core (no I/O)
crates/fasttest-exec/    process supervisor (rustix, no unsafe)
crates/fasttest-store/   SQLite WAL store
crates/fasttest/         bin: src/{service,select,config,cli,mcp}
trim-2/                  vendored Go code, read-only (ADR-016)
```

## Build and verify

Requires `igl`, `fd` and `rg` (`cargo` works as a fallback if `igl` fails).

```sh
scripts/verify.sh   # trim-2 guard + boundary check + igl fmt/clippy/test
```

Never edit `trim-2/`. Never commit `.env` or `openkodo.txt` (both gitignored).
Read `AGENTS.md` before changing anything.
