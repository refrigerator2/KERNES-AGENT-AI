package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"strings"
)

func (server *DashboardServer) callRustEngineCLI(ctx context.Context, toolName string, arguments any) ([]byte, error) {
	if _, err := os.Stat(server.config.EngineBinaryPath); err != nil {
		return nil, fmt.Errorf("crisis-engine binary not found at %s: %w", server.config.EngineBinaryPath, err)
	}
	encodedArgs, err := json.Marshal(arguments)
	if err != nil {
		return nil, fmt.Errorf("marshal tool arguments: %w", err)
	}

	// WithoutCancel: a client disconnect must not SIGKILL the engine between its DB write and audit_log entry.
	callCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), engineCallTimeout)
	defer cancel()

	// shortcut: spawns crisis-engine per mobile report/photo; upgrade to persistent MCP worker if mobile upload QPS > 1/s
	cmd := exec.CommandContext(callCtx, server.config.EngineBinaryPath, "call", toolName, string(encodedArgs))
	cmd.Env = append(
		os.Environ(),
		"CRISIS_DB_PATH="+server.config.DatabasePath,
		"CRISIS_GRAPH_PATH="+server.config.GraphPath,
		"WARSAW_GRAPH_PATH="+server.config.GraphPath,
	)
	output, err := cmd.Output()
	if err != nil {
		var exitErr *exec.ExitError
		if errors.As(err, &exitErr) {
			return nil, fmt.Errorf("crisis-engine %s failed: %s", toolName, strings.TrimSpace(string(exitErr.Stderr)))
		}
		return nil, fmt.Errorf("run crisis-engine %s: %w", toolName, err)
	}
	return output, nil
}
