# Benchmark Assumptions (all [H] until measured)

| # | Assumption | Basis | Measurement that would falsify it |
|---|---|---|---|
| H1 | Failing-run summaries are much smaller than raw output (RTK/testmcp-style claims of 80–90 %) | prior-art claims, not verified | raw vs summary bytes on the failing-run corpus |
| H2 | Grouping by `fp_strict` collapses repeated root causes enough to matter | the "50 identical failures" scenario | groups per failing test on real repos |
| H3 | Wrapper overhead is negligible against test time | sync binary, direct file capture | hyperfine bare vs wrapped |
| H4 | Graph-tier affected selection saves wall time on multi-crate workspaces | crate-level reverse closure | full vs affected time at 100 % recall |
| H5 | pytest has no safe cheap selector, so the full suite is the honest default | testmon misses data-file deps | — (design choice) |
| H6 | rpytest's "1.9x" is not relevant to us | author's claim; we do not run warm daemons | — |
| H7 | trim-2 line selection beats the deterministic excerpt in `detail` | none yet | P9 sidecar A/B on the failing corpus |
