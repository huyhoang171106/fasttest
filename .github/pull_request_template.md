## What and why

<!-- One paragraph. Link the roadmap phase / ADR / issue it serves. -->

## Verification

- [ ] `scripts/verify.sh` run locally, result: <!-- paste OK / failing steps -->
- [ ] Behavior change ships with a test; bug fix ships with a regression test that fails before the fix (AGENTS.md rule 7)
- [ ] `trim-2/` untouched; no `.env` / `openkodo.txt` staged (AGENTS.md rules 3-4)
- [ ] Public contract changed? Then schema_version bumped + goldens updated + ADR added in this same PR (AGENTS.md rule 6)
- [ ] No performance/token numbers claimed without a `docs/verification/bench.md` measurement (AGENTS.md rule 12)
