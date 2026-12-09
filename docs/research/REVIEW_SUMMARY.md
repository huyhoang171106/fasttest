# Review summary (R1–R3) and decision matrix

Status: R1, R2 and R3 complete. R4 (`r4-neon.md`) triaged in one pass in §5; design frozen.

## 1. Reviewers and provenance
| Id | Tool | Model as requested | Rounds | Files |
|---|---|---|---|---|
| A | antigravity via `orca-cli` | "Gemini 4 Neon (High)" (display name; the backend model id is not shown by the tool) | R1, R2 | `reviews/r1-agy-neon.md`, `reviews/r2-agy-neon.md` |
| B | opencode via `orca-cli` | `9router/openkodo/deepseek-v4.1-flash-1017` (routing through a proxy; the served model is not independently confirmed) | R1, R2 | `reviews/r1-neon.md`, `reviews/r2-neon.md` |
| O | antigravity, Claude Opus | supplementary R1 only, run before the user asked to use Neon | R1 | `reviews/r1-agy-opus.md` |

Every review file was written by the reviewer process itself. The lead did not edit them. Claims tagged `[V]` in a review are the reviewer's own probe on this host; the lead re-verifies each in P1 fixture capture (ADR-021) and does not count them as verified facts until then.

## 2. Round outcomes
- **R1 (independent proposals).** Three designs. Merged into ADR-001…ADR-020.
- **R2 (adversarial).**
  - B R2: 5 blockers, 11 highs, 13 mediums, plus 14 findings on A/O. All absorbed earlier (ADR-003…ADR-015, ADR-021, ADR-022).
  - A R2: 5 blockers, 9 highs, 7 mediums, 3 lows on the lead; 2 blockers, 4 highs, 5 mediums/lows on B. Absorbed findings are mapped in §4; findings not mapped there (incl. the blanket B row, split in §5 R4-U2) are recorded in §5. §5 findings on A/O were not re-audited in the R4 triage (R4-U5).
- **R3 (decision matrix).** §3 below. Disagreements between reviewers are resolved there.

## 3. Decision matrix for contested choices

Scores: `+` better, `0` neutral, `−` worse, against the chosen criteria. `[V]` = a reviewer probe, `[H]` = hypothesis.

### 3.1 State location (ADR-010)
| Criterion | In-repo `.fasttest/` | XDG state dir |
|---|---|---|
| correctness (history survives `git clean -fdx` [V]) | − | + |
| security (no docker-context / tarball leak of unredacted logs) | − | + |
| reliability (no watcher feedback loops [H]) | − | + |
| agent usability (sandbox allows writes only in repo [H]) | + | − (fallback covers it) |
| ops (discoverable path) | + | 0 (`doctor` prints it) |
| worktrees | 0 | 0 |

**Decision: XDG state by default**, in-repo on opt-in and as the sandbox fallback. This reverses the lead's R1 choice. A argued for XDG in R1 and R2; B accepted in-repo in R1. The security row decided it.

### 3.2 Tree hash (ADR-009)
| Option | Runs repo code | Writes `.git/` | Stale risk | Cost |
|---|---|---|---|---|
| temp index + `git add -A` + `write-tree` (lead R2 draft) | yes [V] | yes [V] | none | 1 git process |
| `git hash-object --stdin-paths`, cached by index stat (B R2) | no | no | **yes**: edits don't touch the index | low |
| `git ls-files` + Rust hashing, per-file stat cache (A R2) | no | no | none beyond stat granularity | one read per changed file |

**Decision: the third.** Baselines become stored manifests, so no git refs are needed.

### 3.3 Output cap (ADR-004)
| Option | Caps artifacts too | Silent truncation | CLI = MCP |
|---|---|---|---|
| `RLIMIT_FSIZE` | yes [V] | yes [V] | no |
| supervisor size poll on stdout+stderr | no | no (overshoot recorded) | yes |

**Decision: size poll.** Default lowered to 64 MiB combined so retention keeps ≥16 runs.

### 3.4 MCP argument policy (ADR-012)
| Option | Blocks `go -exec`, `cargo --config`, `pytest -p`, `vitest --globalSetup` | Agent usability |
|---|---|---|
| output-flag denylist (lead) | no | + |
| argv[0] allowlist + "flags only" (B) | no | + |
| per-adapter flag allowlist + trusted suites (A) | yes | 0 (custom flags go in a trusted suite) |

**Decision: allowlist + `fasttest trust`.** Annotations change to `openWorldHint=true`.

### 3.5 Orphan sweep default (ADR-004, OPEN U5)
| Option | Kills escaped test processes | Kills build daemons |
|---|---|---|
| always (lead) | yes | yes |
| abnormal ends only + warn on clean exit (A) | yes, where it matters | no |

**Decision: abnormal ends only.** U5 is closed.

### 3.6 nextest doctests (ADR-007)
Options: ignore (false green [V]); warn only; run a `--doc` phase in `verify`. **Decision:** `verify` runs the phase; plain `run` warns and is not verified; `--no-doctests` waives.

### 3.7 Exit 7 for subset passes (ADR-008, OPEN U1)
B and A both keep a non-zero code for unverified passes. A adds that humans need an escape. **Decision:** keep 7; add `--allow-unverified` for `run`/`rerun` only.

### 3.8 Points where the lead rejected a reviewer
| Proposal | Reviewer | Why not taken |
|---|---|---|
| ship first release at `schema_version: 2` | B R2 L-B4 | no v1 client exists (A B-H1 agrees) |
| `chunks.idx` cross-stream multiplexer | A R1 | merged streams cover the only proven case; duplicates downgrade to heuristic |
| zstd for old raw logs | A R2 L-M3 | new dependency; the 64 MiB cap already bounds disk |
| trim to 6 MCP tools | A R2 L-L1 | budget raised to 5 KB instead, measured by golden |
| MCP resource templates | B R1 | duplicate surface (A B-M4 agrees) |

## 4. A R2 finding → resolution
| Id | Resolution |
|---|---|
| L-B1 | ADR-009 tree hash rewritten; OPEN rejected-alternatives |
| L-B2 | ADR-003/004 item 10; CONTRACTS `max_raw_bytes = 64MiB` |
| L-B3 | ADR-012 allowlist, trust gate, annotations; SECURITY T1/T1b |
| L-B4 | ADR-007 V1 coverage clause; ADR-021 nextest |
| L-B5 | CONTRACTS DDL (`ecosystem`, `''` defaults, `attempt`, lease PK), `Parser`/`Adapter` split (ADR-001, ARCH §4), `RunPhase`, totals, `diagnostics_total`, `detail` index removed, `--summary-max-bytes`/`--max-raw-bytes`, `verify -- args` |
| L-H1 | ADR-005/021 `igl`; ARCH `Framework::Igl` + adapter row |
| L-H2 | ADR-021 duplicate-name downgrade |
| L-H3 | ADR-005 addopts scan; ADR-021 pytest xunit1/SIGINT/faulthandler, nextest exit policy and profile, vitest dual reporter + `--run`, tsc lookup |
| L-H4 | ADR-006 flat groups + `cluster_id`/`cluster_size`, site fallback, discriminant, no rehash |
| L-H5 | ADR-004 item 6; SECURITY T8; OPEN U5 closed |
| L-H6 | ADR-010; ARCH §7; OPEN |
| L-H7 | ADR-017 opt-in, never in `verify` |
| L-H8 | ADR-012 redaction on all surfaces, widened `read_raw`, `cancel_run`, `max_active_runs`, `verify` flag, cancel race, structured `next[]`; ADR-022 already covered BiDi/`\r` and `isError` |
| L-H9 | ADR-001 purity + `disallowed-methods` |
| L-M1 | ADR-003 self-pipe; ARCH §3 step 4 |
| L-M2 | ADR-007 `status` per suite; ADR-009 `scope_key` normalization |
| L-M3 | ADR-011 pinned-over-budget warning |
| L-M4 | ADR-015 pass 1 |
| L-M5 | ADR-014 top 50 |
| L-M6 | ADR-008 `--allow-unverified` |
| L-M7 | ADR-016 sidecar contract and config ban |
| L-L1 | ADR-012 5 KB |
| L-L2 | CONTRACTS running envelope with nullable counts |
| L-L3 | CONTRACTS error→exit table |
| B-B1 | already resolved: `fp_strict` uses the full message (ADR-006) |
| B-B2 | ADR-003 forbids `pre_exec` |
| B-H1…B-H4, B-M1…B-M4, B-L1 | covered by the rows above or by OPEN rejected alternatives; B-L1 matches ADR-011 leases + `.trash/` |

## 5. R4 audit — one-pass triage of `reviews/r4-neon.md`

Triaged 2026-12-09 (Step 0, before P1 goldens). Scope: `r4-neon.md` only;
`reviews/r4-agy-neon.md` remains unreviewed input and is **not** triaged
here. No settled decision was reopened. Every R4 finding below is either
**Fixed** (diff in the triage commit), **Fixed-as-deliverable** (normative
definition landed now, implementation is the named phase task), **Deferred**
(owning phase decides, recorded so it cannot be silently dropped), or
**Rejected** (reason given). "REAL" fixes are the rows marked Fixed or
Fixed-as-deliverable.

Contract-change note: the Fixed rows align examples and prose to rules
already decided in ADR-001…022 (envelope, structured `next[]`, exit 7,
`<state_dir>` layout) or record clarifications whose ADR basis is cited;
no implemented v1 surface or goldens exist yet (P0 scaffold), so
`schema_version` stays 1 and no golden/ADR triple is triggered by this
pass. Where a clarification becomes load-bearing at implementation time
(G11 runner enum, G14 env join), the owning phase must ship it with its
goldens in that phase's contract change.

| Id | Disposition | Evidence / reason |
|---|---|---|
| R4-C1 | Fixed | `scripts/verify.sh` gate repointed to `crates/fasttest/src/cli` + `.../mcp`, missing dir hard-fails, seeded-violation self-test added; `STANDARDS.md` §1 path corrected |
| R4-C2 | Fixed | CONTRACTS §1: `status` carve-out (0/7, plus 2/3/6 on errors); other read-only commands 0/2/3/6 |
| R4-C3 | Fixed | ADR-011: lock is `<state_dir>/gc.lock` (ARCHITECTURE §7), never in-repo `.fasttest/` |
| R4-C4 | Fixed | ROADMAP P0 task 1 probes `statvfs`, not `setrlimit`; ARCHITECTURE exec row drops `rlimits`; fallback only for wrappers actually used |
| R4-C5 | Fixed | CONTRACTS §2 envelope `next` is now objects; rule + golden assertion (`next[0]` is an object) stated |
| R4-C6 | Fixed | PLAN.md status line corrected to 3 completed rounds + R4 audit triaged here |
| R4-C7 | Fixed | ROADMAP P2 now "the 9 tools" (CONTRACTS §3 / ADR-012) |
| R4-C8 | Fixed | CONTRACTS §1: `--base <run>` = stored run manifest ref, never a git ref; unknown ref exits 2 |
| R4-C9 | Fixed | CONTRACTS §2 error envelope carries `run_id`/`status` nulls + `next: []`; ARCHITECTURE §9 states the same |
| R4-C10 | Fixed | CONTRACTS terminal examples carry `"phase":"done"`; running example keeps `phase:"running"`, no verdict |
| R4-U1 | Fixed-as-deliverable | ADR-001 now "will enforce in P0"; P0 task 2 deliverable defined (fully qualified `clippy.toml` paths, workspace `[lints]`, negative test); STANDARDS §1 path fixed to `crates/fasttest-core` |
| R4-U2 | Fixed | B-M3 mapped by R4-C9 row; B-M1 confirmed resolved by the 12-hex refs in CONTRACTS §1 (`detail` group_ref) and ADR-010 |
| R4-U3 | Fixed | R4-C4 plus `pipe` removed from the pre-approved rustix features in STANDARDS §2.4 (signal-hook self-pipe is unrelated and stays) |
| R4-U4 | Fixed | R4-C5 (also adds the `next[0]`-is-object golden rule) |
| R4-U5 | Fixed | §2 "All absorbed" replaced with the §4/§5 mapping statement above |
| R4-P1 | Fixed | R4-C1 lands in this triage commit, before the first P0 feature commit |
| R4-P2 | Fixed-as-deliverable | Canonical `DeriveInput` field list + verdict/exit mapping added to ARCHITECTURE §2; ROADMAP P0 task 4 makes the proptest assert that exact table |
| R4-P3 | Fixed | R4-C4 (probe no longer includes the forbidden wrapper) |
| R4-P4 | Fixed-as-deliverable | R4-U1 (purity gate is P0 task 2, with negative test) |
| R4-P5 | Fixed | R4-C2 + R4-C3 (both text-only, landed before P1 goldens) |
| R4-F1 | Fixed | ADR-011 "disk is tight" tagged `[H]`; defaults stand on the 1 GiB / 64 MiB arithmetic |
| R4-F2 | Deferred | Tagging the §3.1 security matrix row `[V]`/`[D/H]` is history polish; the XDG decision and its ADR-010 rationale are unaffected. Revisit when §3 is next edited |
| R4-F3 | Deferred | ADR-002 `rmcp` rejected-alternative citation; the decision (hand-written) does not depend on the version claim. Add source URL if ADR-002 is next amended |
| R4-F4 | Fixed | ADR-002 "~700 lines" tagged `[H]` |
| R4-F5 | Deferred | `[D]`/`[H]` split of ADR-001 "Why" is wording polish; mechanism facts and the decision are unchanged |
| R4-F6 | Fixed | PLAN.md reviewer-B line now cites §1 as canonical provenance |
| R4-F7 | Fixed | VERIFICATION.md evidence column now reads "(proposed; not yet in verify.sh)" |
| R4-F8 | Fixed | TESTING.md / BENCHMARKS.md now say P1 will create `scripts/e2e.sh` / `benches/gen/` |
| R4-G1 | Deferred to P5 | `--plugin <pytest\|vitest\|jest>` value enum is defined with the plugin families in P5 (ADR-017); until then bare `--plugin` (none by default, never in `verify`) is retained so P1 goldens do not freeze a value syntax |
| R4-G2 | Fixed | CONTRACTS §1: `[--json]` added to `trust`, `cancel`, `gc`, `reindex`, `doctor` (ARCHITECTURE §9 envelope basis) |
| R4-G3 | Fixed | CONTRACTS §1: CLI `verify --suite` + trailing args is a usage error, matching MCP |
| R4-G4 | Fixed | ADR-008 + CONTRACTS §1 exit-1 row: `PassedWithFlaky` is never `verified`, whatever `--flaky` says |
| R4-G5 | Fixed | R4-C2 |
| R4-G6 | Fixed | With R4-G4: CONTRACTS exit-1 row now states the `--flaky pass` exit-0 case explicitly |
| R4-G7 | Fixed | R4-C5 |
| R4-G8 | Fixed | R4-C9 |
| R4-G9 | Fixed | R4-C10 |
| R4-G10 | Rejected | CONTRACTS §2 invariants already state the sum in field terms (`sum(groups[].count)` over shown+hidden vs totals; `truncated` counts groups/tests separately) and are the normative form goldens assert; ADR-015's shorthand is the same invariant in words. No change needed |
| R4-G11 | Fixed | CONTRACTS §3 enumerates the MCP `runner` enum (15 values, Tier-1+Tier-2) and excludes `generic`; unknown values are usage errors |
| R4-G12 | Fixed | R4-C7 |
| R4-G13 | Deferred to P1 | The 64 KiB page cap already binds in CONTRACTS §2 `detail`; how truncation is reported beside `limit` is defined with the P1 detail goldens, not frozen here |
| R4-G14 | Fixed | CONTRACTS §4: nested env names flatten with `_` (`FASTTEST_SUITES_UNIT_ARGV`); env naming an undefined suite/runner is a config error, never creates one |
| R4-G15 | Fixed | CONTRACTS §4: `--idle-timeout`, `--isolate`, `--allow-empty`, `--explain`, `--plugin` marked CLI-only (no config key, no env mapping) |
| R4-G16 | Fixed | R4-C3 |
| R4-G17 | Deferred to P0 task 5 | Baseline lookup shape (covering index vs `baseline_run_id` in `workspace.json`) is decided when migration 0001 is implemented; no store code exists yet to freeze it against |
| R4-G18 | Deferred to P0 task 5 | CHECK constraints vs Rust-enum-only validation is decided with the migration-0001 implementation |
| R4-G19 | Deferred to P0 task 5 | `manifests.symlink_target` column is decided with the migration-0001 implementation |
| R4-G20 | Rejected | `max_active_runs` is a service-level limit by design (ADR-012 concurrency rule), not a DDL property; SQLite leases only record readers. No DDL change |

The design remains frozen at this revision. Deferred rows are owned by
the phase named in the row and must be ticked off (fixed or re-rejected
with a new reason) when that phase's deliverable lands; they are not open
questions for P0.
