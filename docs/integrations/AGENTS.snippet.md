## Tests: use fasttest
- Run tests as `fasttest <your usual command>`: `fasttest cargo test`, `fasttest pytest`, `fasttest go test ./...`, `fasttest npx vitest run`, or `fasttest .venv/bin/python -m pytest`. `fasttest run` auto-detects.
- If `fasttest run` reports a missing module/runner (e.g. wrong Python), pass your working runner to `fasttest` (`fasttest /path/to/python -m pytest`) rather than dropping `fasttest`.
- Output is already bounded (`<=4 KB`); do not pipe through `head`/`tail` or also run the raw test command.
- Many failures: the summary groups them by cause and lists the rest under `more causes:`; fix every cause listed. `fasttest failures --page N` pages through all groups.
- Read `<site file:line>` first (the bug is usually in the source it calls). Use `fasttest detail <ref>` or `fasttest raw last --stream stdout` only if needed.
- Exit 0 = passed. 1 = test failures. 7 = passed but unverified (not a crash, not a failure).
- Keep the scope you were given: after a fix, rerun the same command (or `fasttest rerun` for only the failed tests, then that command). Do not widen to `fasttest run` unless the task asks for the whole suite.
