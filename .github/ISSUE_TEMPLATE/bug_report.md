---
name: Bug report
about: Something fasttest reported incorrectly (worst case: a false green, exit 0 on a failed run)
labels: bug
---

## What happened

<!-- Exact command run, expected vs actual verdict/exit code. -->

## Evidence

<!-- fasttest summary JSON, run_id, and `raw` excerpt if available. Never paste secrets. -->

## Runner environment

<!-- Framework + version (`fasttest doctor` once it exists), OS, invocation kind. -->

## False-green check

- [ ] This bug makes fasttest report `verified: true` or exit 0 for a run that actually failed
      (if checked: stop feature work, regression test first, see goal.md false-green rule)
