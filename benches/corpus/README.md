# Offline corpus gate

`eval_corpora.py` replays real failure logs through shims named like the
runners (pytest, cargo, go, jest, ...). It then scores what each arm (fasttest, rtk, headroom,
caveman, tail -n 60) hands to an agent.

## Data (untrusted, under `/tmp/fasttest-bench-corpora/`)

| Dir | Source (Hugging Face dataset unless noted) | Split |
|---|---|---|
| `logdx-ci/cases/` | `eyuansu71/logdx-ci` | `dev`, `v2/dev` tune; holdout/stress blind |
| `toe-swebench/canonical_{dev,test}.jsonl` | `KRLabsOrg/tool-output-extraction-swebench` | sha256(id)%100<70 dev |
| `bugsinpy-logs/rows.jsonl` | `swesynth/BugsInPy-logs` (parquet → jsonl) | sha256(id)%100<70 dev |
| `logchunks/x/LogChunks/` | LogChunks (Brandt et al., MSR 2020) | sha256(id)%100<70 dev |

Download each into its own empty directory. Run Python on the data only with `-I`.

## Run

```
python3 -I benches/corpus/eval_corpora.py --bin .igel/target/release/fasttest \
  --out /tmp/fasttest-ab/eval.json [--arms fasttest,tail] [--corpora bugsinpy]
```

Results are cached per arm version in `_cache/`. A warm rerun of an
unchanged arm reads only the cache.

Metrics:
- `esr`: share of gold signals present in the output.
- `loc`: file:line recall.
- `root`: root-cause frame recall.
- `cr`: compression ratio.
- `fg`: false-green, meaning a failing log rendered as passing.
- `fgHN`: false-green on hard negatives.
- flaky P/R/F1: from fail/pass/fail replays at one tree.
