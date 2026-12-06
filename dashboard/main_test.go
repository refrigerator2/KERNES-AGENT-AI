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
