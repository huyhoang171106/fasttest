// Command fasttest-trim is the optional RankHint sidecar (ADR-016).
//
// Contract (JSON over stdio): read one request object from stdin,
// write one response object to stdout, exit.
//
//	Request:  {"schema_version":1,"query":"...","items":[{"id":"...","text":"..."}]}
//	Response: {"ids":["..."]}   // ids in hint order (permutation or subset)
//
// The caller (fasttest) sends REDACTED text only, enforces a 2 s
// timeout and a 1 MiB output cap, and post-validates the result as
// a permutation/subset of the input ids; any violation falls back
// to the deterministic selector. This sidecar reaches the vendored
// trim-2 GBDT scorer only through the replace directive in go.mod;
// trim-2/ itself is never modified (checksum-guarded, VAL-ECO-004).
//
// Scoring: each item's text is one line of a synthetic context;
// trim2.Score ranks the lines for the query, and items are ordered
// by descending score (ties keep input order). On any scorer error
// (oversized/vague input, model failure) the input order is
// returned unchanged — the sidecar fails closed to a permutation.
package main

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"sort"
	"strings"

	trim2 "trim2"
)

const defaultQuery = "test failure severity ranking"

type item struct {
	ID   string `json:"id"`
	Text string `json:"text"`
}

type request struct {
	SchemaVersion int    `json:"schema_version"`
	Query         string `json:"query"`
	Items         []item `json:"items"`
}

type response struct {
	IDs []string `json:"ids"`
}

// orderByScores returns ids ordered by descending score; equal
// scores keep input order (stable). Scores shorter than ids are
// treated as 0 for the missing tail.
func orderByScores(ids []string, scores []float64) []string {
	idx := make([]int, len(ids))
	for i := range idx {
		idx[i] = i
	}
	score := func(i int) float64 {
		if i < len(scores) {
			return scores[i]
		}
		return 0
	}
	sort.SliceStable(idx, func(a, b int) bool {
		return score(idx[a]) > score(idx[b])
	})
	out := make([]string, len(ids))
	for pos, i := range idx {
		out[pos] = ids[i]
	}
	return out
}

// rank scores one line per item and returns the hint order.
func rank(req request) []string {
	ids := make([]string, len(req.Items))
	lines := make([]string, len(req.Items))
	for i, it := range req.Items {
		ids[i] = it.ID
		// One physical line per item so score indices map 1:1.
		lines[i] = strings.Join(strings.Fields(it.Text), " ")
	}
	if len(ids) == 0 {
		return []string{}
	}
	query := req.Query
	if strings.TrimSpace(query) == "" {
		query = defaultQuery
	}
	_, scores, err := trim2.Score(strings.Join(lines, "\n"), query)
	if err != nil || len(scores) != len(ids) {
		return ids
	}
	return orderByScores(ids, scores)
}

func run(in io.Reader, out io.Writer) error {
	data, err := io.ReadAll(io.LimitReader(in, 4<<20))
	if err != nil {
		return fmt.Errorf("read request: %w", err)
	}
	var req request
	if err := json.Unmarshal(data, &req); err != nil {
		return fmt.Errorf("parse request: %w", err)
	}
	enc := json.NewEncoder(out)
	return enc.Encode(response{IDs: rank(req)})
}

func main() {
	if err := run(os.Stdin, os.Stdout); err != nil {
		fmt.Fprintln(os.Stderr, "fasttest-trim:", err)
		os.Exit(1)
	}
}
