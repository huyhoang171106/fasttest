## Tests: use fasttest
- Run tests as `fasttest <your usual command>`: `fasttest cargo test`, `fasttest pytest`, `fasttest go test ./...`, `fasttest npx vitest run`, or `fasttest .venv/bin/python -m pytest`. `fasttest run` auto-detects.
- If `fasttest run` reports a missing module/runner (e.g. wrong Python), pass your working runner to `fasttest` (`fasttest /path/to/python -m pytest`) rather than dropping `fasttest`.
- Output is already bounded (`<=4 KB`); do not pipe through `head`/`tail` or also run the raw test command.
- Read `<site file:line>` first (the bug is usually in the source it calls). Use `fasttest detail <ref>` or `fasttest raw last --stream stdout` only if needed.
- Exit 0 = whole suite verified green. 1 = test failures. 7 = passed only part of the suite (not a crash): finish with `fasttest run`.
- After a fix: if the suite is fast (`<5s`) or has few tests, run `fasttest run` directly; on larger/slower suites, run `fasttest rerun` then `fasttest run`.
