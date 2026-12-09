# Review summary (R1–R3) and decision matrix

Status: R1, R2 and R3 complete. R4 stopped by the user; design frozen (§5).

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
  - A R2: 5 blockers, 9 highs, 7 mediums, 3 lows on the lead; 2 blockers, 4 highs, 5 mediums/lows on B. All absorbed in this round; see §4.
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

## 5. R4 audit
Stopped by the user on 2026-12-09 before results were absorbed. Any R4 file in `reviews/` is unreviewed input for P0, not a resolved finding. The design is frozen at this revision.
