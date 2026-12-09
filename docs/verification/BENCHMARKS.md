# Benchmark Methodology

Measurements go in `docs/verification/bench.md`, one entry per measurement. No number may appear in README, docs or reports without one (AGENTS.md rule 10).

Each entry records:
- host: CPU, RAM, disk, kernel
- fasttest commit and the runner versions
- the target repo and its commit
- the exact command
- N runs and the warmup
- the statistic: median and p90
- raw bytes vs summary bytes, and tokens (tokenizer named)
- bare vs wrapped wall time
- peak RSS

Tools:
- `hyperfine --warmup 3 --runs 20` for timing
- `/usr/bin/time -v` for RSS
- an exact byte count from `wc -c`

**Corpora:**
- **Failing-run corpus.** 3 real repos, one each for Rust, Python and TS. Inject 1, 10 and 100 failures by reverting known fixes or mutating asserts. Record the injection script.
- **Synthetic corpus.** P1 will create the 10k-test and 100 MiB log generators in `benches/gen/` (R4-F8; the path does not exist yet).

**Selection quality (P3, P7):**
- **Recall.** The fraction of seeded breakages caught by `--affected`. The target is 100 % for the graph and native tiers.
- **Savings.** Measured only after recall holds.

Benchmark assumptions are listed in `docs/research/BENCH_ASSUMPTIONS.md`.
