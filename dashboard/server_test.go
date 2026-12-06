package main

import (
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

// externalLoad matches places where a browser would fetch a remote resource (comments with links are fine).
var externalLoad = regexp.MustCompile(`(?i)(src|href)\s*=\s*["']?https?://|url\(\s*["']?https?://|@import\s+["']?(url\()?https?://|(fetch|EventSource)\(\s*["'\x60]https?://`)

func TestHealthReportsComponents(t *testing.T) {
	server, db, tempDir := setupTestDashboard(t)
	server.config.EngineBinaryPath = filepath.Join(tempDir, "missing-engine")
	server.config.OllamaHost = "http://127.0.0.1:1" // nothing listens here

	rec := serve(server, http.MethodGet, "/api/health", nil)
	out := decodeJSON(t, rec)
	if rec.Code != http.StatusOK || out["status"] != "ok" || out["db_ok"] != true {
		t.Fatalf("healthy DB expected, got %d %v", rec.Code, out)
	}
	if out["roads_geojson_exists"] != true || out["engine_available"] != false {
		t.Fatalf("file checks wrong: %v", out)
	}
	if ollama, _ := out["ollama"].(map[string]any); ollama["reachable"] != false {
		t.Fatalf("expected unreachable Ollama, got %v", out["ollama"])
	}

	_ = db.Close()
	rec = serve(server, http.MethodGet, "/api/health", nil)
	if out := decodeJSON(t, rec); rec.Code != http.StatusServiceUnavailable || out["status"] != "degraded" {
		t.Fatalf("closed DB must report 503 degraded, got %d %v", rec.Code, out)
	}
}

func TestRoadsMissingFileReturns404(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	_ = os.Remove(server.config.RoadsGeoJSONPath)
	rec := serve(server, http.MethodGet, "/api/roads", nil)
	if rec.Code != http.StatusNotFound || !strings.Contains(rec.Body.String(), "build_warsaw_data.py") {
		t.Fatalf("expected 404 with build hint, got %d %s", rec.Code, rec.Body.String())
	}
}

func TestRootServesStaticFilesOrAPIIndex(t *testing.T) {
	server, _, tempDir := setupTestDashboard(t)

	// Without a static dir: "/" lists the API, other paths are 404.
	rec := serve(server, http.MethodGet, "/", nil)
	if out := decodeJSON(t, rec); rec.Code != http.StatusOK || out["service"] != "nawigator-kryzysowy-dashboard-api" {
		t.Fatalf("API index expected, got %d %v", rec.Code, out)
	}
	if rec := serve(server, http.MethodGet, "/nope.js", nil); rec.Code != http.StatusNotFound {
		t.Fatalf("expected 404, got %d", rec.Code)
	}

	// With a static dir: files are served, and nothing outside it is reachable.
	staticDir := filepath.Join(tempDir, "static")
	if err := os.Mkdir(staticDir, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(staticDir, "index.html"), []byte("<h1>NK</h1>"), 0o600); err != nil {
		t.Fatal(err)
	}
	server.config.StaticDir = staticDir
	if rec := serve(server, http.MethodGet, "/", nil); rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), "<h1>NK</h1>") {
		t.Fatalf("index.html expected, got %d %q", rec.Code, rec.Body.String())
	}
	if rec := serve(server, http.MethodGet, "/../crisis.db", nil); rec.Code == http.StatusOK && strings.Contains(rec.Body.String(), "SQLite") {
		t.Fatalf("path traversal served the database")
	}
}

func TestStaticFilesHaveNoExternalURLs(t *testing.T) {
	// AGENTS.md: the dashboard must work with Wi-Fi off, so no CDN or remote asset may be referenced.
	for _, sample := range []string{
		`<script src="https://unpkg.com/leaflet.js">`, `<link href='http://cdn/x.css'>`,
		`background: url(https://tile.osm.org/1.png)`, `@import "https://fonts.googleapis.com/css"`,
		"fetch(`https://api.example/x`)",
	} {
		if externalLoad.FindString(sample) == "" {
			t.Fatalf("offline check misses %s", sample)
		}
	}
	for _, name := range []string{"index.html", "app.js", "styles.css", "tokens.css"} {
		raw, err := os.ReadFile(filepath.Join("static", name))
		if err != nil {
			t.Fatalf("read %s: %v", name, err)
		}
		if match := externalLoad.Find(raw); match != nil {
			t.Fatalf("%s loads an external resource (%q); the dashboard must stay fully offline", name, match)
		}
	}
}

func TestGetOnWriteEndpointsNeverReachesEngine(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	engine := installFakeEngine(server, `{"saved":true}`)
	for _, path := range []string{"/api/report", "/api/route", "/api/find-nearest", "/api/photo", "/api/demo/replay"} {
		if rec := serve(server, http.MethodGet, path, nil); rec.Code == http.StatusOK {
			t.Fatalf("GET %s must not succeed, got 200", path)
		}
	}
	if engine.calls != 0 {
		t.Fatalf("GET requests triggered %d engine calls", engine.calls)
	}
}

func TestHealthDetectsReachableOllamaAndModel(t *testing.T) {
	fakeOllama := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/tags" {
			http.NotFound(w, r)
			return
		}
		_, _ = w.Write([]byte(`{"models":[{"name":"qwen2.5vl:3b"},{"name":"qwen3:8b"}]}`))
	}))
	defer fakeOllama.Close()

	server, _, _ := setupTestDashboard(t)
	server.config.OllamaHost = fakeOllama.URL
	server.config.OllamaModel = "qwen3:8b"

	rec := serve(server, http.MethodGet, "/api/health", nil)
	out := decodeJSON(t, rec)
	ollama, _ := out["ollama"].(map[string]any)
	if ollama["reachable"] != true || ollama["model_ok"] != true {
		t.Fatalf("expected reachable + model_ok for qwen3:8b, got %v", ollama)
	}

	server.config.OllamaModel = "missing:7b"
	rec = serve(server, http.MethodGet, "/api/health", nil)
	out = decodeJSON(t, rec)
	ollama, _ = out["ollama"].(map[string]any)
	if ollama["reachable"] != true || ollama["model_ok"] != false {
		t.Fatalf("expected reachable + model_ok=false for missing model, got %v", ollama)
	}
}
