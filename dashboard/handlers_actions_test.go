package main

import (
	"bytes"
	"errors"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestReportValidationAndDefaults(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	engine := installFakeEngine(server, `{"saved":true}`)

	for _, body := range []string{`{invalid`, `{"street":"Tamka","admin":true}`, `{"street":"   "}`} {
		if rec := serve(server, http.MethodPost, "/api/report", strings.NewReader(body)); rec.Code != http.StatusBadRequest {
			t.Fatalf("body %s: expected 400, got %d", body, rec.Code)
		}
	}
	if engine.calls != 0 {
		t.Fatalf("invalid reports must not reach the engine")
	}

	rec := serve(server, http.MethodPost, "/api/report", strings.NewReader(`{"street":" Tamka "}`))
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d", rec.Code)
	}
	args := engine.lastArgs
	if args["street"] != "Tamka" || args["hazard_type"] != "other" || args["raw_text"] != "Mobile report: other on Tamka" {
		t.Fatalf("defaults not applied: %#v", args)
	}
	if _, present := args["cross_street"]; present {
		t.Fatalf("empty cross_street must be omitted: %#v", args)
	}

	serve(server, http.MethodPost, "/api/report", strings.NewReader(`{"street":"Tamka","cross_street":"Kruczkowskiego","raw_text":"woda!"}`))
	if engine.lastArgs["cross_street"] != "Kruczkowskiego" || engine.lastArgs["raw_text"] != "woda!" {
		t.Fatalf("explicit fields not passed: %#v", engine.lastArgs)
	}
}

func TestReportAttachesAmbulanceImpactWhenPermissionRequired(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	engine := installFakeEngine(server, "")
	engine.byTool = map[string]string{
		"add_blockade":   `{"saved":false,"permission_required":true,"reason":"Główna arteria"}`,
		"impact_preview": `{"found":true,"summary_pl":"Zamknięcie: Marszałkowska. 2 skrzyżowania tracą dojazd karetki."}`,
	}
	rec := serve(server, http.MethodPost, "/api/report", strings.NewReader(`{"street":"Marszałkowska","hazard_type":"fire"}`))
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d: %s", rec.Code, rec.Body.String())
	}
	out := decodeJSON(t, rec)
	if out["permission_required"] != true || out["reason"] != "Główna arteria" {
		t.Fatalf("engine result must pass through unchanged: %#v", out)
	}
	if out["ambulance_impact_pl"] != "Zamknięcie: Marszałkowska. 2 skrzyżowania tracą dojazd karetki." {
		t.Fatalf("impact preview missing: %#v", out)
	}
	if strings.Join(engine.tools, ",") != "add_blockade,impact_preview" {
		t.Fatalf("unexpected engine calls: %v", engine.tools)
	}
	if engine.lastArgs["street"] != "Marszałkowska" || engine.lastArgs["hazard_type"] != "fire" {
		t.Fatalf("preview must use the report's own arguments: %#v", engine.lastArgs)
	}

	engine.tools = nil
	engine.failTool = "impact_preview"
	rec = serve(server, http.MethodPost, "/api/report", strings.NewReader(`{"street":"Marszałkowska","hazard_type":"fire"}`))
	out = decodeJSON(t, rec)
	if rec.Code != http.StatusOK || out["permission_required"] != true {
		t.Fatalf("a failed preview must not fail the report: %d %#v", rec.Code, out)
	}
	if _, present := out["ambulance_impact_pl"]; present {
		t.Fatalf("failed preview must not invent a summary: %#v", out)
	}

	engine.tools = nil
	engine.byTool["add_blockade"] = `{"saved":true,"blockade":{"id":4}}`
	serve(server, http.MethodPost, "/api/report", strings.NewReader(`{"street":"Tamka","hazard_type":"fire"}`))
	if strings.Join(engine.tools, ",") != "add_blockade" {
		t.Fatalf("saved reports need no preview: %v", engine.tools)
	}
}

func TestAmbulanceCoverageIsCompactedAndErrorsAreReported(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	engine := installFakeEngine(server, "{\n  \"hospitals\": 24,\n  \"cut_off_edge_ids\": [\n    \"e_1_0\"\n  ]\n}\n")
	rec := serve(server, http.MethodGet, "/api/ambulance-coverage", nil)
	if rec.Code != http.StatusOK || engine.lastTool != "ambulance_coverage" {
		t.Fatalf("expected 200 from ambulance_coverage, got %d via %q", rec.Code, engine.lastTool)
	}
	if got := rec.Body.String(); got != `{"hospitals":24,"cut_off_edge_ids":["e_1_0"]}` {
		t.Fatalf("coverage not compacted: %q", got)
	}
	if !strings.HasPrefix(rec.Header().Get("Content-Type"), "application/json") {
		t.Fatalf("wrong content type %q", rec.Header().Get("Content-Type"))
	}

	engine.response = "not json"
	if rec := serve(server, http.MethodGet, "/api/ambulance-coverage", nil); rec.Code != http.StatusBadGateway {
		t.Fatalf("invalid engine output must be 502, got %d", rec.Code)
	}
	engine.err = errors.New("engine down")
	if rec := serve(server, http.MethodGet, "/api/ambulance-coverage", nil); rec.Code != http.StatusBadGateway {
		t.Fatalf("engine failure must be 502, got %d", rec.Code)
	}
}

func TestReportBodyTooLarge(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	engine := installFakeEngine(server, `{}`)
	huge := `{"street":"Tamka","raw_text":"` + strings.Repeat("x", maxReportBodyBytes) + `"}`
	if rec := serve(server, http.MethodPost, "/api/report", strings.NewReader(huge)); rec.Code != http.StatusBadRequest || engine.calls != 0 {
		t.Fatalf("expected 400 without engine call, got %d (calls=%d)", rec.Code, engine.calls)
	}
}

func TestEngineFailureReturns502OnEveryAction(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	engine := installFakeEngine(server, "")
	engine.err = errors.New("crisis-engine route failed: graph missing")

	requests := map[string]string{
		"/api/report":       `{"street":"Tamka"}`,
		"/api/route":        `{"from":"A","to":"B"}`,
		"/api/find-nearest": `{"from":"A","category":"hospital"}`,
	}
	for path, body := range requests {
		rec := serve(server, http.MethodPost, path, strings.NewReader(body))
		if rec.Code != http.StatusBadGateway || !strings.Contains(decodeJSON(t, rec)["error"].(string), "graph missing") {
			t.Fatalf("%s: expected 502 with engine error, got %d %s", path, rec.Code, rec.Body.String())
		}
	}

	rec := postPhoto(t, server, "photo", pngBytes())
	if rec.Code != http.StatusBadGateway {
		t.Fatalf("/api/photo: expected 502, got %d", rec.Code)
	}
}

func TestFindNearestDefaultsToFoot(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	engine := installFakeEngine(server, `{"found":true}`)
	if rec := serve(server, http.MethodPost, "/api/find-nearest", strings.NewReader(`{invalid`)); rec.Code != http.StatusBadRequest {
		t.Fatalf("expected 400, got %d", rec.Code)
	}
	serve(server, http.MethodPost, "/api/find-nearest", strings.NewReader(`{"from":" Rondo ONZ ","category":" shelter "}`))
	if engine.lastArgs["mode"] != "foot" || engine.lastArgs["category"] != "shelter" || engine.lastArgs["from"] != "Rondo ONZ" {
		t.Fatalf("unexpected args: %#v", engine.lastArgs)
	}
	serve(server, http.MethodPost, "/api/route", strings.NewReader(`{"from":"A","to":"B","mode":"ambulance"}`))
	if engine.lastArgs["mode"] != "ambulance" {
		t.Fatalf("explicit route mode lost: %#v", engine.lastArgs)
	}
}

func pngBytes() []byte {
	return []byte{0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n', 0, 0, 0, 0}
}

func postPhoto(t *testing.T, server *DashboardServer, field string, content []byte) *httptest.ResponseRecorder {
	t.Helper()
	var body bytes.Buffer
	writer := multipart.NewWriter(&body)
	part, err := writer.CreateFormFile(field, "upload.bin")
	if err != nil {
		t.Fatal(err)
	}
	_, _ = part.Write(content)
	_ = writer.Close()
	request := httptest.NewRequest(http.MethodPost, "/api/photo", &body)
	request.Header.Set("Content-Type", writer.FormDataContentType())
	rec := httptest.NewRecorder()
	server.routes().ServeHTTP(rec, request)
	return rec
}

func TestPhotoUploadValidation(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	engine := installFakeEngine(server, `{"found":false}`)

	jpeg := []byte{0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, 'J', 'F', 'I', 'F', 0}
	if rec := postPhoto(t, server, "image", jpeg); rec.Code != http.StatusOK {
		t.Fatalf("'image' field alias with JPEG: expected 200, got %d %s", rec.Code, rec.Body.String())
	}
	if path, _ := engine.lastArgs["image_path"].(string); !strings.HasSuffix(path, ".jpg") {
		t.Fatalf("temp file must carry the detected extension, got %q", path)
	}

	cases := []struct {
		name  string
		field string
		data  []byte
		want  int
	}{
		{"wrong field name", "file", pngBytes(), http.StatusBadRequest},
		{"empty file", "photo", []byte{}, http.StatusBadRequest},
		{"too large", "photo", append(pngBytes(), make([]byte, maxPhotoUploadSize)...), http.StatusRequestEntityTooLarge},
		{"gif not allowed", "photo", []byte("GIF89a\x01\x00\x01\x00"), http.StatusUnsupportedMediaType},
	}
	for _, tc := range cases {
		before := engine.calls
		if rec := postPhoto(t, server, tc.field, tc.data); rec.Code != tc.want {
			t.Fatalf("%s: expected %d, got %d %s", tc.name, tc.want, rec.Code, rec.Body.String())
		}
		if engine.calls != before {
			t.Fatalf("%s: rejected upload must not reach the engine", tc.name)
		}
	}

	notMultipart := serve(server, http.MethodPost, "/api/photo", strings.NewReader("raw"))
	if notMultipart.Code != http.StatusBadRequest {
		t.Fatalf("non-multipart body: expected 400, got %d", notMultipart.Code)
	}
}

func TestAllowedImageExtension(t *testing.T) {
	cases := map[string]string{"image/png": ".png", "image/jpeg": ".jpg", "image/webp": ".webp"}
	for mime, want := range cases {
		if got, ok := allowedImageExtension(mime); !ok || got != want {
			t.Fatalf("%s: got %q %v", mime, got, ok)
		}
	}
	for _, mime := range []string{"image/gif", "image/svg+xml", "text/html; charset=utf-8", ""} {
		if _, ok := allowedImageExtension(mime); ok {
			t.Fatalf("%s must be rejected", mime)
		}
	}
}
