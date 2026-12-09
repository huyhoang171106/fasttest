package main

import (
	"bytes"
	"encoding/json"
	"strings"
	"testing"
)

func TestOrderByScoresDescStableTies(t *testing.T) {
	got := orderByScores([]string{"a", "b", "c"}, []float64{0.1, 0.9, 0.9})
	want := []string{"b", "c", "a"}
	if strings.Join(got, ",") != strings.Join(want, ",") {
		t.Fatalf("orderByScores = %v, want %v", got, want)
	}
}

func TestRunPermutationOrInputOrder(t *testing.T) {
	var buf bytes.Buffer
	req := request{Items: []item{
		{ID: "g1", Text: "assertion failed in login handler"},
		{ID: "g2", Text: "build error cannot find crate"},
		{ID: "g3", Text: "timeout waiting for database"},
	}}
	if err := run(strings.NewReader(mustJSON(req)), &buf); err != nil {
		t.Fatal(err)
	}
	var resp response
	if err := json.Unmarshal(buf.Bytes(), &resp); err != nil {
		t.Fatal(err)
	}
	// Result must be a permutation of the input ids (the caller
	// re-validates this; the sidecar fails closed to input order).
	seen := map[string]bool{}
	for _, id := range resp.IDs {
		seen[id] = true
	}
	if len(resp.IDs) != 3 || !seen["g1"] || !seen["g2"] || !seen["g3"] {
		t.Fatalf("not a permutation: %v", resp.IDs)
	}
}

func TestRunEmptyItems(t *testing.T) {
	var buf bytes.Buffer
	if err := run(strings.NewReader(`{"items":[]}`), &buf); err != nil {
		t.Fatal(err)
	}
	var resp response
	if err := json.Unmarshal(buf.Bytes(), &resp); err != nil {
		t.Fatal(err)
	}
	if len(resp.IDs) != 0 {
		t.Fatalf("want empty, got %v", resp.IDs)
	}
}

func mustJSON(v any) string {
	b, err := json.Marshal(v)
	if err != nil {
		panic(err)
	}
	return string(b)
}
