package main

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// writeFakeEngineBinary creates a shell script that behaves like crisis-engine's CLI mode.
func writeFakeEngineBinary(t *testing.T, dir, script string) string {
	t.Helper()
	path := filepath.Join(dir, "crisis-engine")
	if err := os.WriteFile(path, []byte("#!/bin/sh\n"+script), 0o700); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestCallRustEngineCLIPassesToolArgsAndPaths(t *testing.T) {
	server, _, tempDir := setupTestDashboard(t)
	server.config.GraphPath = "/data/warsaw_graph.json"
	server.config.EngineBinaryPath = writeFakeEngineBinary(t, tempDir,
		`printf '{"argv":"%s %s %s","db":"%s","graph":"%s"}' "$1" "$2" "$3" "$CRISIS_DB_PATH" "$WARSAW_GRAPH_PATH"`)

	output, err := server.callRustEngineCLI(context.Background(), "route", map[string]any{"from": "Rondo ONZ"})
	if err != nil {
		t.Fatal(err)
	}
	got := string(output)
	for _, want := range []string{
		`"argv":"call route {"from":"Rondo ONZ"}"`,
		`"db":"` + server.config.DatabasePath + `"`,
		`"graph":"/data/warsaw_graph.json"`,
	} {
		if !strings.Contains(got, want) {
			t.Fatalf("engine output %s does not contain %s", got, want)
		}
	}
}

func TestCallRustEngineCLIErrors(t *testing.T) {
	server, _, tempDir := setupTestDashboard(t)

	server.config.EngineBinaryPath = filepath.Join(tempDir, "missing")
	if _, err := server.callRustEngineCLI(context.Background(), "route", nil); err == nil || !strings.Contains(err.Error(), "not found") {
		t.Fatalf("missing binary: got %v", err)
	}

	// A failing engine must surface its stderr so the operator sees the real reason.
	server.config.EngineBinaryPath = writeFakeEngineBinary(t, tempDir, "echo 'graph file missing' >&2\nexit 3\n")
	_, err := server.callRustEngineCLI(context.Background(), "route", map[string]any{})
	if err == nil || !strings.Contains(err.Error(), "graph file missing") {
		t.Fatalf("expected stderr in error, got %v", err)
	}

	if _, err := server.callRustEngineCLI(context.Background(), "route", map[string]any{"bad": func() {}}); err == nil {
		t.Fatalf("unmarshalable arguments must fail before spawning the engine")
	}
}
