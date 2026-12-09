# Release Gates

| Gate | Required before | Checks |
|---|---|---|
| G0 | merging any change | `verify.sh` green; reported literally |
| G1 | closing a phase | the phase acceptance criteria in ROADMAP; no open Blocker or High finding; ADRs updated |
| G2 | v0.1 (after P2) | everything in G1 for P0–P2; contract goldens frozen at `schema_version` 1; MCP conformance against 2 clients; first `bench.md` entries; threat items T1–T12 tested |
| G3 | v1.0 (after P6) | G2 + the P3 mutation recall of 100 %; 30 days of dogfooding on the fasttest repo itself with no false green observed; fuzz with 1 h per parser and no crash; docs reviewed by both reviewers |
| G4 | every release | `cargo deny` (once installed); `Cargo.lock` committed; trim-2 checksum unchanged; changelog lists contract changes |

**Stop rule.** Any observed false green (exit 0 when tests actually failed or did not run) blocks every release until it has a root cause, a fix and a regression test.
