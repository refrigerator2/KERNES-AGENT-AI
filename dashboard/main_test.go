package main

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func setupTestDashboard(t *testing.T) (*DashboardServer, *sql.DB, string) {
	t.Helper()
	tempDir := t.TempDir()
	dbPath := filepath.Join(tempDir, "crisis.db")
	roadsPath := filepath.Join(tempDir, "warsaw_roads.geojson")
	if err := os.WriteFile(roadsPath, []byte(`{"type":"FeatureCollection","features":[]}`), 0o600); err != nil {
		t.Fatalf("write geojson: %v", err)
	}

	db, err := openCrisisSQLite(dbPath)
	if err != nil {
		t.Fatalf("open sqlite: %v", err)
	}
	t.Cleanup(func() { _ = db.Close() })

	schema := `
	CREATE TABLE reports (
		id INTEGER PRIMARY KEY AUTOINCREMENT,
		raw_text TEXT NOT NULL,
		source_tier TEXT NOT NULL,
		street_norm TEXT NOT NULL,
		cross_street_norm TEXT,
		hazard_type TEXT NOT NULL,
		severity TEXT NOT NULL,
		confidence REAL NOT NULL DEFAULT 0.5,
		created_at TEXT NOT NULL
	);
	CREATE TABLE blockades (
		id INTEGER PRIMARY KEY AUTOINCREMENT,
		edge_ids_json TEXT NOT NULL,
		street_name TEXT NOT NULL,
		hazard_type TEXT NOT NULL,
		radius_m REAL NOT NULL DEFAULT 30.0,
		blocks_foot INTEGER NOT NULL DEFAULT 0,
		blocks_vehicle INTEGER NOT NULL DEFAULT 1,
		status TEXT NOT NULL DEFAULT 'unverified',
		report_ids_json TEXT NOT NULL DEFAULT '[]',
		confirmed_count INTEGER NOT NULL DEFAULT 1,
		updated_at TEXT NOT NULL
	);
	CREATE TABLE pois (
		id INTEGER PRIMARY KEY AUTOINCREMENT,
		osm_id TEXT NOT NULL,
		name TEXT NOT NULL,
		category TEXT NOT NULL,
		street TEXT NOT NULL DEFAULT '',
		lat REAL NOT NULL,
		lon REAL NOT NULL
	);
	CREATE TABLE routes_history (
		id INTEGER PRIMARY KEY AUTOINCREMENT,
		from_label TEXT NOT NULL,
		to_label TEXT NOT NULL,
		mode TEXT NOT NULL,
		coords_json TEXT NOT NULL,
		instructions_md TEXT NOT NULL,
		avoided_blockade_ids_json TEXT NOT NULL DEFAULT '[]',
		created_at TEXT NOT NULL
	);
	CREATE TABLE audit_log (
		id INTEGER PRIMARY KEY AUTOINCREMENT,
		timestamp TEXT NOT NULL,
		actor TEXT NOT NULL,
		action TEXT NOT NULL,
		params_json TEXT NOT NULL,
		result_summary TEXT NOT NULL,
		prev_hash TEXT NOT NULL,
		entry_hash TEXT NOT NULL
	);`
	if _, err := db.Exec(schema); err != nil {
		t.Fatalf("create schema: %v", err)
	}

	cfg := ServerConfig{
		ListenAddr:       ":0",
		DatabasePath:     dbPath,
		RoadsGeoJSONPath: roadsPath,
		StaticDir:        filepath.Join(tempDir, "missing-static"),
	}
	return newDashboardServer(cfg, db), db, tempDir
}

func TestStateAndBlackBoxVerification(t *testing.T) {
	server, db, _ := setupTestDashboard(t)

	// Verify WAL mode is active.
	var journalMode string
	if err := db.QueryRow("PRAGMA journal_mode;").Scan(&journalMode); err != nil {
		t.Fatalf("check journal_mode: %v", err)
	}
	if strings.ToLower(journalMode) != "wal" {
		t.Fatalf("expected WAL journal_mode, got %q", journalMode)
	}

	_, err := db.Exec(`
		INSERT INTO blockades (edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at)
		VALUES ('["e1","e2"]', 'Marszałkowska', 'fire', 100, 1, 1, 'confirmed', '[1]', 2, '2026-12-06T00:00:00Z'),
		       ('["e3"]', 'Tamka', 'fallen_tree', 35, 0, 1, 'unverified', '[2]', 1, '2026-12-06T00:01:00Z');
		INSERT INTO routes_history (from_label, to_label, mode, coords_json, instructions_md, avoided_blockade_ids_json, created_at)
		VALUES ('Rondo ONZ', 'Nowy Świat', 'ambulance', '[[52.23,21.00],[52.235,21.01]]', 'Idź prosto 200 m', '[1]', '2026-12-06T00:02:00Z');
		INSERT INTO pois (osm_id, name, category, street, lat, lon)
		VALUES ('node/1', 'Apteka Centrum', 'pharmacy', 'Marszałkowska', 52.231, 21.011);
	`)
	if err != nil {
		t.Fatalf("seed db: %v", err)
	}

	genesis := strings.Repeat("0", 64)
	ts1 := "2026-12-06T00:00:00.000Z"
	hash1 := computeAuditHash(genesis, ts1, "add_blockade", `{"street":"Marszałkowska"}`, "saved blockade #1")
	ts2 := "2026-12-06T00:02:00.000Z"
	hash2 := computeAuditHash(hash1, ts2, "route", `{"mode":"ambulance"}`, "route 200m")

	_, err = db.Exec(
		`INSERT INTO audit_log (timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash) VALUES
		 (?, 'agent', 'add_blockade', '{"street":"Marszałkowska"}', 'saved blockade #1', ?, ?),
		 (?, 'agent', 'route', '{"mode":"ambulance"}', 'route 200m', ?, ?)`,
		ts1, genesis, hash1, ts2, hash1, hash2,
	)
	if err != nil {
		t.Fatalf("seed audit_log: %v", err)
	}

	req := httptest.NewRequest(http.MethodGet, "/api/state", nil)
	rec := httptest.NewRecorder()
	server.routes().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d: %s", rec.Code, rec.Body.String())
	}

	var state DashboardState
	if err := json.Unmarshal(rec.Body.Bytes(), &state); err != nil {
		t.Fatalf("decode state: %v", err)
	}
	if len(state.Blockades) != 2 {
		t.Fatalf("expected 2 blockades, got %d", len(state.Blockades))
	}
	if state.Blockades[0].Color != "yellow" || state.Blockades[1].Color != "red" {
		t.Fatalf("unexpected blockade colors: %+v", state.Blockades)
	}
	if state.LatestRoute == nil || len(state.LatestRoute.Coords) != 2 {
		t.Fatalf("expected latest_route with 2 coords, got %+v", state.LatestRoute)
	}
	if !state.BlackBox.Valid || state.BlackBox.TotalEntries != 2 || state.BlackBox.HeadHash != hash2 {
		t.Fatalf("expected valid blackbox chain, got %+v", state.BlackBox)
	}
	if state.POICount != 1 {
		t.Fatalf("expected poi_count=1, got %d", state.POICount)
	}

	// Tamper with audit_log row 2 and verify BlackBox detects it.
	if _, err := db.Exec(`UPDATE audit_log SET result_summary = 'TAMPERED' WHERE id = 2`); err != nil {
		t.Fatalf("tamper audit_log: %v", err)
	}
	rec2 := httptest.NewRecorder()
	server.routes().ServeHTTP(rec2, httptest.NewRequest(http.MethodGet, "/api/state", nil))
	var tampered DashboardState
	if err := json.Unmarshal(rec2.Body.Bytes(), &tampered); err != nil {
		t.Fatalf("decode tampered state: %v", err)
	}
	if tampered.BlackBox.Valid || tampered.BlackBox.BrokenID == nil || *tampered.BlackBox.BrokenID != 2 {
		t.Fatalf("expected broken_id=2, got %+v", tampered.BlackBox)
	}
}

func TestRoadsAndSSE(t *testing.T) {
	server, _, _ := setupTestDashboard(t)

	roadsRec := httptest.NewRecorder()
	server.routes().ServeHTTP(roadsRec, httptest.NewRequest(http.MethodGet, "/api/roads", nil))
	if roadsRec.Code != http.StatusOK || !strings.Contains(roadsRec.Header().Get("Content-Type"), "application/geo+json") {
		t.Fatalf("unexpected /api/roads response: code=%d ct=%q", roadsRec.Code, roadsRec.Header().Get("Content-Type"))
	}

	ts := httptest.NewServer(server.routes())
	defer ts.Close()

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	sseReq, err := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/api/events", nil)
	if err != nil {
		t.Fatalf("new sse request: %v", err)
	}
	sseResp, err := http.DefaultClient.Do(sseReq)
	if err != nil {
		t.Fatalf("connect /api/events: %v", err)
	}
	defer sseResp.Body.Close()

	buf := make([]byte, 512)
	n, err := sseResp.Body.Read(buf)
	cancel()
	if err != nil && n == 0 {
		t.Fatalf("read initial SSE frame: %v", err)
	}
	if !strings.Contains(string(buf[:n]), "event: state\ndata: ") {
		t.Fatalf("expected initial SSE state frame, got %q", string(buf[:n]))
	}
}

func TestReportAndPhotoValidationAndDelegation(t *testing.T) {
	server, _, _ := setupTestDashboard(t)

	var lastTool string
	var lastArgs map[string]any
	server.engineCall = func(_ context.Context, toolName string, arguments any) ([]byte, error) {
		lastTool = toolName
		raw, _ := json.Marshal(arguments)
		_ = json.Unmarshal(raw, &lastArgs)
		return []byte(`{"saved":true,"status":"unverified"}`), nil
	}

	// Missing street must return 400.
	badReq := httptest.NewRequest(http.MethodPost, "/api/report", strings.NewReader(`{"hazard_type":"fire"}`))
	badRec := httptest.NewRecorder()
	server.routes().ServeHTTP(badRec, badReq)
	if badRec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for missing street, got %d", badRec.Code)
	}

	// Valid mobile report must delegate with operator_approved=false.
	goodReq := httptest.NewRequest(http.MethodPost, "/api/report", strings.NewReader(`{"street":"Marszałkowska","hazard_type":"fire"}`))
	goodRec := httptest.NewRecorder()
	server.routes().ServeHTTP(goodRec, goodReq)
	if goodRec.Code != http.StatusOK || lastTool != "add_blockade" {
		t.Fatalf("expected 200 add_blockade, got code=%d tool=%q body=%s", goodRec.Code, lastTool, goodRec.Body.String())
	}
	if approved, ok := lastArgs["operator_approved"].(bool); !ok || approved {
		t.Fatalf("expected operator_approved=false for mobile citizen report, got %#v", lastArgs["operator_approved"])
	}

	// Photo upload rejects non-image text payload.
	var textBuf bytes.Buffer
	textWriter := multipart.NewWriter(&textBuf)
	part, _ := textWriter.CreateFormFile("photo", "notes.txt")
	_, _ = part.Write([]byte("not an image"))
	_ = textWriter.Close()
	textReq := httptest.NewRequest(http.MethodPost, "/api/photo", &textBuf)
	textReq.Header.Set("Content-Type", textWriter.FormDataContentType())
	textRec := httptest.NewRecorder()
	server.routes().ServeHTTP(textRec, textReq)
	if textRec.Code != http.StatusUnsupportedMediaType {
		t.Fatalf("expected 415 for text upload, got %d: %s", textRec.Code, textRec.Body.String())
	}

	// Photo upload accepts valid PNG header, calls analyze_photo, and removes temp file.
	var uploadedPath string
	server.engineCall = func(_ context.Context, toolName string, arguments any) ([]byte, error) {
		lastTool = toolName
		m := arguments.(map[string]any)
		uploadedPath = m["image_path"].(string)
		if _, err := os.Stat(uploadedPath); err != nil {
			t.Errorf("temp upload file missing during engine call: %v", err)
		}
		return []byte(`{"ocr_text":"APTEKA","candidates":[]}`), nil
	}

	var pngBuf bytes.Buffer
	pngWriter := multipart.NewWriter(&pngBuf)
	pngPart, _ := pngWriter.CreateFormFile("photo", "sign.png")
	// Minimal PNG magic header.
	_, _ = pngPart.Write([]byte{0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n', 0, 0, 0, 0})
	_ = pngWriter.Close()
	pngReq := httptest.NewRequest(http.MethodPost, "/api/photo", &pngBuf)
	pngReq.Header.Set("Content-Type", pngWriter.FormDataContentType())
	pngRec := httptest.NewRecorder()
	server.routes().ServeHTTP(pngRec, pngReq)
	if pngRec.Code != http.StatusOK || lastTool != "analyze_photo" {
		t.Fatalf("expected 200 analyze_photo, got code=%d tool=%q body=%s", pngRec.Code, lastTool, pngRec.Body.String())
	}
	if _, err := os.Stat(uploadedPath); !os.IsNotExist(err) {
		t.Fatalf("expected temp upload file %s to be deleted after request", uploadedPath)
	}
}

func TestRouteAndFindNearestValidationAndDelegation(t *testing.T) {
	server, _, _ := setupTestDashboard(t)

	var lastTool string
	var lastArgs map[string]any
	server.engineCall = func(_ context.Context, toolName string, arguments any) ([]byte, error) {
		lastTool = toolName
		raw, _ := json.Marshal(arguments)
		_ = json.Unmarshal(raw, &lastArgs)
		return []byte(`{"found":true,"mode":"foot"}`), nil
	}

	// /api/route rejects missing destination and invalid JSON.
	for _, body := range []string{`{"from":"Rondo ONZ"}`, `{invalid`} {
		rec := httptest.NewRecorder()
		server.routes().ServeHTTP(rec, httptest.NewRequest(http.MethodPost, "/api/route", strings.NewReader(body)))
		if rec.Code != http.StatusBadRequest {
			t.Fatalf("expected 400 for /api/route body %s, got %d", body, rec.Code)
		}
	}

	// /api/route delegates with trimmed fields and default foot mode.
	routeRec := httptest.NewRecorder()
	server.routes().ServeHTTP(routeRec, httptest.NewRequest(http.MethodPost, "/api/route", strings.NewReader(`{"from":" Rondo ONZ ","to":" Nowy Świat "}`)))
	if routeRec.Code != http.StatusOK || lastTool != "route" {
		t.Fatalf("expected 200 route, got code=%d tool=%q body=%s", routeRec.Code, lastTool, routeRec.Body.String())
	}
	if lastArgs["from"] != "Rondo ONZ" || lastArgs["to"] != "Nowy Świat" || lastArgs["mode"] != "foot" {
		t.Fatalf("unexpected route args: %#v", lastArgs)
	}

	// /api/find-nearest rejects missing category.
	badNearestRec := httptest.NewRecorder()
	server.routes().ServeHTTP(badNearestRec, httptest.NewRequest(http.MethodPost, "/api/find-nearest", strings.NewReader(`{"from":"Rondo ONZ"}`)))
	if badNearestRec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for missing category, got %d", badNearestRec.Code)
	}

	// /api/find-nearest delegates cleanly with explicit mode.
	nearestRec := httptest.NewRecorder()
	server.routes().ServeHTTP(nearestRec, httptest.NewRequest(http.MethodPost, "/api/find-nearest", strings.NewReader(`{"from":"Rondo ONZ","category":"hospital","mode":"ambulance"}`)))
	if nearestRec.Code != http.StatusOK || lastTool != "find_nearest" {
		t.Fatalf("expected 200 find_nearest, got code=%d tool=%q body=%s", nearestRec.Code, lastTool, nearestRec.Body.String())
	}
	if lastArgs["from"] != "Rondo ONZ" || lastArgs["category"] != "hospital" || lastArgs["mode"] != "ambulance" {
		t.Fatalf("unexpected find_nearest args: %#v", lastArgs)
	}
}

func TestReportForcesCitizenTierAndNoCORS(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	var lastArgs map[string]any
	calls := 0
	server.engineCall = func(_ context.Context, _ string, arguments any) ([]byte, error) {
		calls++
		raw, _ := json.Marshal(arguments)
		_ = json.Unmarshal(raw, &lastArgs)
		return []byte(`{"saved":false,"permission_required":true}`), nil
	}

	// Same-origin client claiming to be a responder must not bypass the engine's major-road permission gate.
	req := httptest.NewRequest(http.MethodPost, "/api/report",
		strings.NewReader(`{"street":"Marszałkowska","hazard_type":"fire","source_tier":"responder"}`))
	rec := httptest.NewRecorder()
	server.routes().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d: %s", rec.Code, rec.Body.String())
	}
	if lastArgs["source_tier"] != "citizen" {
		t.Fatalf("expected source_tier forced to citizen, got %#v", lastArgs["source_tier"])
	}
	if got := rec.Header().Get("Access-Control-Allow-Origin"); got != "" {
		t.Fatalf("expected no CORS header, got %q", got)
	}

	// Cross-origin POST must be blocked by CrossOriginProtection without reaching the engine.
	callsBefore := calls
	crossReq := httptest.NewRequest(http.MethodPost, "/api/report",
		strings.NewReader(`{"street":"Marszałkowska","hazard_type":"fire"}`))
	crossReq.Header.Set("Origin", "http://evil.example")
	crossRec := httptest.NewRecorder()
	server.routes().ServeHTTP(crossRec, crossReq)
	if crossRec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for cross-origin POST, got %d: %s", crossRec.Code, crossRec.Body.String())
	}
	if got := crossRec.Header().Get("Access-Control-Allow-Origin"); got != "" {
		t.Fatalf("expected no CORS header on cross-origin rejection, got %q", got)
	}
	if calls != callsBefore {
		t.Fatalf("cross-origin POST reached engine (%d -> %d)", callsBefore, calls)
	}
}

func TestEngineCallSurvivesClientDisconnect(t *testing.T) {
	server, _, tempDir := setupTestDashboard(t)
	marker := filepath.Join(tempDir, "engine-finished")
	fakeEngine := filepath.Join(tempDir, "fake-engine.sh")
	script := "#!/bin/sh\nsleep 0.3\necho done > " + marker + "\necho '{}'\n"
	if err := os.WriteFile(fakeEngine, []byte(script), 0o700); err != nil {
		t.Fatalf("write fake engine: %v", err)
	}
	server.config.EngineBinaryPath = fakeEngine

	ctx, cancel := context.WithCancel(context.Background())
	cancel() // the client is already gone when the engine starts
	if _, err := server.callRustEngineCLI(ctx, "add_blockade", map[string]any{}); err != nil {
		t.Fatalf("engine call should finish despite cancelled request: %v", err)
	}
	if _, err := os.Stat(marker); err != nil {
		t.Fatalf("engine was killed before finishing: %v", err)
	}
}

func TestDemoReplayFeedsCuratedReportThroughPermissionGate(t *testing.T) {
	server, _, tempDir := setupTestDashboard(t)
	server.config.DemoReportsPath = filepath.Join(tempDir, "demo_reports.json")
	demo := `[
	 {"id":1,"raw_text":"Na Marszałkowskiej runęło drzewo","source_tier":"responder","street_norm":"Marszałkowska",
	  "cross_street_norm":"Świętokrzyska","hazard_type":"fallen_tree","severity":"vehicle_blocked","confidence":0.95,"notes":"n"},
	 {"id":8,"raw_text":"widzę kościół","source_tier":"citizen","street_norm":"Świętokrzyska",
	  "cross_street_norm":null,"hazard_type":"lost_user_clues","severity":"info","confidence":0.5,"notes":"n"}]`
	if err := os.WriteFile(server.config.DemoReportsPath, []byte(demo), 0o600); err != nil {
		t.Fatalf("write demo reports: %v", err)
	}
	var calls int
	var lastArgs map[string]any
	server.engineCall = func(_ context.Context, toolName string, arguments any) ([]byte, error) {
		calls++
		raw, _ := json.Marshal(arguments)
		_ = json.Unmarshal(raw, &lastArgs)
		return []byte(`{"saved":true,"citation":"[Blokada #1], [Raport #1]"}`), nil
	}
	replay := func(body string) (int, map[string]any) {
		rec := httptest.NewRecorder()
		server.routes().ServeHTTP(rec, httptest.NewRequest(http.MethodPost, "/api/demo/replay", strings.NewReader(body)))
		var out map[string]any
		_ = json.Unmarshal(rec.Body.Bytes(), &out)
		return rec.Code, out
	}

	code, out := replay(`{"id":1}`)
	if code != http.StatusOK || calls != 1 {
		t.Fatalf("expected engine call for report #1, got code=%d calls=%d out=%v", code, calls, out)
	}
	if lastArgs["operator_approved"] != false || lastArgs["cross_street"] != "Świętokrzyska" || lastArgs["source_tier"] != "responder" {
		t.Fatalf("unexpected engine args: %#v", lastArgs)
	}
	if result, _ := out["result"].(map[string]any); result["citation"] != "[Blokada #1], [Raport #1]" {
		t.Fatalf("engine result not passed through: %v", out)
	}

	// Lost-user queries are not blockades and must not reach add_blockade.
	if code, out = replay(`{"id":8}`); code != http.StatusOK || out["skipped"] != true || calls != 1 {
		t.Fatalf("expected report #8 skipped, got code=%d calls=%d out=%v", code, calls, out)
	}
	if code, _ = replay(`{"id":99}`); code != http.StatusNotFound {
		t.Fatalf("expected 404 for unknown id, got %d", code)
	}
}

func TestBlackBoxExportAndOllamaHealth(t *testing.T) {
	server, db, _ := setupTestDashboard(t)
	genesis := strings.Repeat("0", 64)
	ts := "2026-12-06T00:00:00.000Z"
	hash := computeAuditHash(genesis, ts, "route", `{}`, "ok")
	if _, err := db.Exec(`INSERT INTO audit_log (timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash)
		VALUES (?, 'agent', 'route', '{}', 'ok', ?, ?)`, ts, genesis, hash); err != nil {
		t.Fatalf("seed audit_log: %v", err)
	}

	rec := httptest.NewRecorder()
	server.routes().ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/api/blackbox/export", nil))
	if rec.Code != http.StatusOK || !strings.Contains(rec.Header().Get("Content-Disposition"), "attachment") {
		t.Fatalf("expected attachment download, got %d %q", rec.Code, rec.Header().Get("Content-Disposition"))
	}
	var export struct {
		Verification BlackBoxStatus   `json:"verification"`
		Entries      []AuditLogRecord `json:"entries"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &export); err != nil {
		t.Fatalf("decode export: %v", err)
	}
	if !export.Verification.Valid || len(export.Entries) != 1 || export.Entries[0].EntryHash != hash {
		t.Fatalf("unexpected export: %+v", export)
	}

	fakeOllama := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte(`{"models":[{"name":"qwen2.5:7b"}]}`))
	}))
	defer fakeOllama.Close()
	server.config.OllamaHost = fakeOllama.URL
	server.config.OllamaModel = "qwen2.5:7b"
	if status := server.checkOllama(context.Background()); !status.Reachable || !status.ModelOK {
		t.Fatalf("expected model found, got %+v", status)
	}
	server.config.OllamaModel = "qwen2.5:3b"
	if status := server.checkOllama(context.Background()); !status.Reachable || status.ModelOK {
		t.Fatalf("expected reachable without model, got %+v", status)
	}
	fakeOllama.Close()
	if status := server.checkOllama(context.Background()); status.Reachable {
		t.Fatalf("expected unreachable Ollama, got %+v", status)
	}
}
