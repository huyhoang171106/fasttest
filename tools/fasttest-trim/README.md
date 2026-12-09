# fasttest-trim — optional RankHint sidecar (ADR-016)

Separately built Go binary that gives fasttest's `RankHint` access
to the vendored `trim-2/` GBDT scorer through a `replace`
directive. `trim-2/` is never modified (checksum guard in
`scripts/verify.sh`, VAL-ECO-004).

## Build

```sh
cd tools/fasttest-trim
go build -o fasttest-trim .
go test ./...
```

Requires Go >= 1.23 (the vendored module's `go` directive). No
network needed: `trim2` is replaced by the in-repo `../../trim-2`.

## Contract (JSON over stdio)

Request (one JSON object on stdin):

```json
{"schema_version":1,"query":"test failure severity ranking",
 "items":[{"id":"<fp_strict>","text":"<redacted group text>"}]}
```

Response (one JSON object on stdout):

```json
{"ids":["<fp_strict>", "..."]}
```

Rules on the fasttest side (ADR-016, VAL-ECO-003): the sidecar is
opt-in via `--rank-hint <path>` or the user-global config key
`[run] sidecar` only — never a repo `fasttest.toml`, never MCP.
Input text is redacted+sanitized before sending. Invocation has a
2 s timeout and a 1 MiB output cap. The returned ids are
post-validated as a permutation or subset of the input ids; any
violation (invented/duplicate ids, timeout, oversize, crash,
non-zero exit) falls back to the deterministic rank order with a
`sidecar_failed` warning. The verdict, groups and counts never
change — the hint can only reorder presentation.

The sidecar itself fails closed: on a scorer error it returns the
input order unchanged. Multiple items are scored as one line each
via `trim2.Score` and ordered by descending score (stable ties).
