# P7 coverage-tier bench (VAL-COVISO-003)

Reproducible measurement behind the defer decision in
`docs/verification/bench.md` and ADR-024. The coverage subset tier
is **not shipped**; `--select=coverage` is opt-in and always
resolves to Full with reason `coverage_tier_deferred`.

## Python corpus (`fixture/`, 15 tests)

```
python3 -m venv /tmp/cov-venv
/tmp/cov-venv/bin/pip install coverage pytest-cov pytest
/tmp/cov-venv/bin/python benches/coverage/measure.py
```

`measure.py` is the injection harness: it captures a per-test
coverage-context map from the clean tree (pytest-cov
`--cov-context=test`), applies 9 seeded one-line breakages one at a
time, and reports precision/recall against full-run ground truth,
plus bare-vs-capture wall time (N=20, warmup 3, median+p90). It
prints one JSON object with every number quoted in `bench.md`.

Note: coverage.py/pytest-cov are **not** installed for the system
python in this environment (`import coverage` fails); the venv
above is the only place they exist. That per-repo dependency is
part of the defer rationale.

## Rust probe (`probe-rust.sh`)

```
bash benches/coverage/probe-rust.sh
```

Builds a 2-test throwaway crate and shows that `igl coverage`
aggregate output (LCOV + llvm-cov JSON) has no per-test line
attribution; attribution requires one filtered coverage run per
test. See `bench.md` for the measured costs.
