# Live agent A/B harness (M4)

- `harness.py`: runs agent x arm x task trials in isolated /tmp workspaces; logs turns, first_loc, 4-way tokens.
- `analyze.py`: medians/IQR, paired Wilcoxon signed-rank, bootstrap 95% CIs.
- `prep.sh`: clones and prepares the M4 snapshots under /tmp/fasttest-wild (nice/ionice; setup only).
- `headroom-test`: headroom reference wrapper, installed to /tmp/ab-competitors by prep.sh.
- `tasks_m4.json`: task definitions (mutations + prompts).

Code only: no caches, transcripts or results here. Results go to benches/perf/results/<date>/m4/.
Thread caps (CARGO_BUILD_JOBS=2, RUST_TEST_THREADS=2, GOMAXPROCS=2) are env vars applied to every arm.

httpx tests bind a fixed 127.0.0.1:8000 (and assert on it), so the httpx task must run with `--max-workers 1`;
concurrent httpx trials collide on the port and fail or hang correct fixes.
