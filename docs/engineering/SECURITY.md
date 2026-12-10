# Threat Model

**Assets:**
- the user's machine
- secrets in the environment and in output
- the integrity of the verdict (no false green)
- the repo working tree

**Actors:**
- a prompt-injected MCP client
- a malicious repo or dependency (its test output and source are attacker-controlled)
- concurrent fasttest processes

| ID | Threat | Mitigation | ADR | Test |
|---|---|---|---|---|
| T1 | MCP client runs arbitrary code | no `wrap` over MCP; per-adapter flag **allowlist** (`-exec`, `--config`, `-p`, `--globalSetup` … rejected); repo `[suites]` need `fasttest trust`; `argv[0]` must be a registered runner; package runners never auto-allowed; `openWorldHint=true` | 012 | contract: one `command_not_allowed` case per known hook flag, both `--f v` and `--f=v` |
| T1b | cloned repo config runs code (suites, sidecars, plugins) | trust gate keyed by sha256 of `fasttest.toml`; sidecar/plugin paths only from user-global config or CLI | 012/016/017 | contract: `config_untrusted` |
| T1c | tree hash runs repo git filters | `git ls-files` + Rust hashing; never `git add`/`write-tree`; no writes in `.git/` | 009 | `.gitattributes` evil-filter fixture |
| T2 | args redirect artifact writes outside the run dir | `output_flags` denylist; user artifact paths must resolve inside the root | 005 | adapter unit |
| T3 | secret exfiltration via any surface | redaction is self-contained at write time (secrets + `[redact] extra_patterns` from the producing process, applied before persisting) and applied on every write path (`run`, `rerun`, MCP supervise) so a reader in a later session still redacts; `runs/<ulid>/secrets.json` (0600) backs raw windows and fresh snippets; redaction on summary, failures, detail, `fingerprint_inputs`, history, text mode and `read_raw`; `read_raw` redacts a widened window; `--unredacted` CLI only; state outside the repo by default (no docker-context leak); files 0600, dirs 0700 | 010/012/027 | redaction goldens + split-secret slice test + cross-session regression (`cli_contract::env_secret_redaction_survives_a_different_session`, `mcp_contract::mcp_reads_redact_secrets_from_a_prior_session`, `cli_contract::rerun_persists_redacted_pattern_hits`, `cli_contract::rerun_inherits_parent_secrets_from_a_scrubbed_session`, `cli_contract::rerun_preserves_env_allowlist_semantics`, `mcp_contract::mcp_run_tests_applies_configured_redaction_patterns`, `mcp_contract::mcp_rerun_failed_applies_configured_redaction_patterns`) |
| T4 | path traversal or symlink via frame paths in snippets | canonicalize + inside-root check + regular file ≤2 MiB | 014 | traversal fixtures |
| T5 | prompt injection in test output | sanitization; untrusted text only in JSON string fields; tool descriptions flag those fields | 022 | sanitize unit |
| T6 | log bomb or disk fill | supervisor size check on stdout+stderr (64 MiB) → `OutputLimit`; free-space guard; line and message caps; retention; MCP `max_active_runs` + `cancel_run` | 004/011/012 | 1 GB flood test; detached-run limit test |
| T7 | orphan or fork-bomb leak | process group + subreaper sweep (pidfd / starttime check) + optional cgroup | 004 | escapee test |
| T8 | PID reuse kills an unrelated process | pidfd opened **before** the `ppid`+starttime check, signal via the pidfd; no sweep without pidfd; clean exit only counts orphans | 004 | unit |
| T9 | false green | V1, exit code 7, contradiction rules, per-field evidence, `PassedWithFlaky` → 1 | 007/008 | `derive` truth table |
| T10 | stale artifacts are read as current | per-run artifact dirs; mtime ≥ start for fixed-path runners | 005/021 | Maven fixture |
| T11 | test-id argument injection on rerun | ids passed after `--` where supported; ids starting with `-` rejected otherwise | 009 | rerun unit |
| T12 | state dir hijack | refuse a symlinked state dir; create with 0700; check owner | 010 | store unit |
| T13 | supply chain | minimal pre-approved dependencies; `cargo deny` (proposed); `Cargo.lock` committed | STANDARDS §2.4 | verify.sh |

**Out of scope:** sandboxing the tests themselves. fasttest runs what the user would run, with the user's privileges.

**Repo hygiene.** Real secret files exist in this workspace root (`openkodo.txt`, `.env`). They are gitignored and MUST NOT be read, copied or committed by agents. Product code never reads provider keys (ADR-016).
