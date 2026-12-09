# Performance Targets

Every number below is a **target [H]** unless marked measured. Results go in `docs/verification/bench.md` using the method in `docs/verification/BENCHMARKS.md`. Measured so far: release binary size (below, P9 bench.md entry).

| Metric | Target | Why it matters |
|---|---|---|
| Wrapper overhead vs the bare runner (1-test pass) | ≤ 25 ms median | agents call it in tight loops |
| `failures`/`detail`/`status` latency | ≤ 30 ms | progressive disclosure must be cheaper than rerunning |
| Distill: 1k tests / 10 MiB log | ≤ 50 ms | |
| Distill: 10k tests / 100 MiB log | ≤ 500 ms; RSS ≤ 64 MiB | bounded memory |
| SQLite finalize, 10k results | ≤ 50 ms, one transaction | |
| Tree hash, 10k-file repo | ≤ 300 ms (time-boxed at 2 s, then full run) | affected-run overhead |
| Summary size | 100 % ≤ `max_bytes` | contract |
| Token reduction (raw bytes vs summary bytes) on failing runs | **measure; no claim** | the product thesis |
| Release binary size | ≤ 10 MiB stripped | single-binary distribution |

**Measured (2026-12-10, P9):** `igl build --release` at
d97e885+P9 — stripped 7,637,232 B (7.28 MiB), within the
≤10 MiB budget; unstripped 13,482,616 B (12.86 MiB). Full
entry in `docs/verification/bench.md` (VAL-ECO-008).

Design choices behind these targets:
- Sync core with no runtime startup.
- Output goes straight to files with no copy through fasttest.
- One parse at finalize.
- Prepared statements.
- Grouping uses hashes, not similarity search.
