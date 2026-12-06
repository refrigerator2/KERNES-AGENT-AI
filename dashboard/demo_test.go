package main

import (
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestDemoReportsListAndMissingFile(t *testing.T) {
	server, _, tempDir := setupTestDashboard(t)
	server.config.DemoReportsPath = filepath.Join(tempDir, "missing.json")
	if rec := serve(server, http.MethodGet, "/api/demo/reports", nil); rec.Code != http.StatusNotFound {
		t.Fatalf("missing file: expected 404, got %d", rec.Code)
	}
	if rec := serve(server, http.MethodPost, "/api/demo/replay", strings.NewReader(`{"id":1}`)); rec.Code != http.StatusNotFound {
		t.Fatalf("replay with missing file: expected 404, got %d", rec.Code)
	}

	server.config.DemoReportsPath = filepath.Join(tempDir, "broken.json")
	if err := os.WriteFile(server.config.DemoReportsPath, []byte("[{"), 0o600); err != nil {
		t.Fatal(err)
	}
	if rec := serve(server, http.MethodGet, "/api/demo/reports", nil); rec.Code != http.StatusNotFound {
		t.Fatalf("broken file: expected 404, got %d", rec.Code)
	}
}

func TestRepositoryDemoReportsAreReplayable(t *testing.T) {
	// The real data/demo_reports.json drives the live demo, so every entry must parse and map to engine args.
	server, _, _ := setupTestDashboard(t)
	server.config.DemoReportsPath = filepath.Join("..", "data", "demo_reports.json")
	rec := serve(server, http.MethodGet, "/api/demo/reports", nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("GET /api/demo/reports: %d %s", rec.Code, rec.Body.String())
	}
	var list struct {
		Reports []demoReport `json:"reports"`
		Count   int          `json:"count"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &list); err != nil {
		t.Fatal(err)
	}
	if list.Count == 0 || list.Count != len(list.Reports) {
		t.Fatalf("unexpected list: %+v", list)
	}

	engine := installFakeEngine(server, `{"saved":true}`)
	for _, report := range list.Reports {
		if report.RawText == "" || report.StreetNorm == "" || report.HazardType == "" {
			t.Fatalf("report #%d is missing required fields: %+v", report.ID, report)
		}
		before := engine.calls
		body, _ := json.Marshal(map[string]int{"id": report.ID})
		rec := serve(server, http.MethodPost, "/api/demo/replay", strings.NewReader(string(body)))
		if rec.Code != http.StatusOK {
			t.Fatalf("replay #%d: %d %s", report.ID, rec.Code, rec.Body.String())
		}
		if report.HazardType == "lost_user_clues" {
			continue
		}
		if engine.calls != before+1 || engine.lastTool != "add_blockade" || engine.lastArgs["street"] != report.StreetNorm {
			t.Fatalf("replay #%d did not call add_blockade correctly: %#v", report.ID, engine.lastArgs)
		}
	}
}

func TestDemoReplayErrors(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	server.config.DemoReportsPath = filepath.Join("..", "data", "demo_reports.json")
	engine := installFakeEngine(server, "")

	if rec := serve(server, http.MethodPost, "/api/demo/replay", strings.NewReader(`{bad`)); rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400, got %d", rec.Code)
	}
	engine.err = errors.New("engine down")
	rec := serve(server, http.MethodPost, "/api/demo/replay", strings.NewReader(`{"id":1}`))
	out := decodeJSON(t, rec)
	if rec.Code != http.StatusBadGateway || out["error"] != "engine down" || out["report"] == nil {
		t.Fatalf("expected 502 with report context, got %d %v", rec.Code, out)
	}
}
