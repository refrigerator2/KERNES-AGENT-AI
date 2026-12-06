package main

import (
	"os"
	"path/filepath"
	"testing"
)

func clearConfigEnv(t *testing.T) {
	for _, key := range []string{
		"CRISIS_DATA_DIR", "CRISIS_GRAPH_PATH", "WARSAW_GRAPH_PATH", "DASHBOARD_ADDR", "CRISIS_DB_PATH",
		"WARSAW_ROADS_GEOJSON_PATH", "CRISIS_ENGINE_PATH", "DASHBOARD_STATIC_DIR", "CRISIS_DEMO_REPORTS_PATH",
		"OLLAMA_HOST", "OLLAMA_MODEL", "CRISIS_AGENT_PYTHON", "CRISIS_AGENT_SCRIPT",
	} {
		t.Setenv(key, "")
	}
}

func TestLoadConfigDefaultsFromRepoRoot(t *testing.T) {
	clearConfigEnv(t)
	repo := t.TempDir()
	if err := os.Mkdir(filepath.Join(repo, "data"), 0o700); err != nil {
		t.Fatal(err)
	}
	t.Chdir(repo)

	cfg := loadConfigFromEnv()
	data := filepath.Join(repo, "data")
	want := ServerConfig{
		ListenAddr:       ":8080",
		DatabasePath:     filepath.Join(data, "crisis.db"),
		RoadsGeoJSONPath: filepath.Join(data, "warsaw_roads.geojson"),
		GraphPath:        filepath.Join(data, "warsaw_graph.json"),
		EngineBinaryPath: filepath.Join(repo, "engine", "target", "release", "crisis-engine"),
		StaticDir:        filepath.Join(repo, "dashboard", "static"),
		DemoReportsPath:  filepath.Join(data, "demo_reports.json"),
		OllamaHost:       "http://127.0.0.1:11434",
		OllamaModel:      "qwen2.5:7b",
		AgentPython:      filepath.Join(repo, "agent", ".venv", "bin", "python"),
		AgentScript:      filepath.Join(repo, "agent", "acp_agent.py"),
	}
	if cfg != want {
		t.Fatalf("unexpected defaults:\n got  %+v\n want %+v", cfg, want)
	}
}

func TestLoadConfigEnvOverrides(t *testing.T) {
	clearConfigEnv(t)
	t.Chdir(t.TempDir())
	t.Setenv("CRISIS_DATA_DIR", "/srv/crisis")
	t.Setenv("DASHBOARD_ADDR", " 0.0.0.0:9000 ") // whitespace from shell configs is trimmed
	t.Setenv("WARSAW_GRAPH_PATH", "/graphs/warsaw.json")
	t.Setenv("OLLAMA_HOST", "http://100.64.0.2:11434/")
	t.Setenv("OLLAMA_MODEL", "qwen2.5:3b")

	cfg := loadConfigFromEnv()
	if cfg.ListenAddr != "0.0.0.0:9000" {
		t.Fatalf("ListenAddr = %q", cfg.ListenAddr)
	}
	if cfg.DatabasePath != "/srv/crisis/crisis.db" || cfg.DemoReportsPath != "/srv/crisis/demo_reports.json" {
		t.Fatalf("data dir not applied: %+v", cfg)
	}
	if cfg.GraphPath != "/graphs/warsaw.json" {
		t.Fatalf("GraphPath = %q", cfg.GraphPath)
	}
	if cfg.OllamaHost != "http://100.64.0.2:11434" || cfg.OllamaModel != "qwen2.5:3b" {
		t.Fatalf("Ollama config = %q %q (trailing slash must be trimmed)", cfg.OllamaHost, cfg.OllamaModel)
	}

	// CRISIS_GRAPH_PATH wins over WARSAW_GRAPH_PATH, matching the Rust engine.
	t.Setenv("CRISIS_GRAPH_PATH", "/graphs/crisis.json")
	if got := loadConfigFromEnv().GraphPath; got != "/graphs/crisis.json" {
		t.Fatalf("GraphPath precedence = %q", got)
	}
}

func TestDetectRepoRoot(t *testing.T) {
	repo := t.TempDir()
	if err := os.Mkdir(filepath.Join(repo, "data"), 0o700); err != nil {
		t.Fatal(err)
	}
	dashboardDir := filepath.Join(repo, "dashboard")
	if err := os.Mkdir(dashboardDir, 0o700); err != nil {
		t.Fatal(err)
	}

	t.Chdir(repo)
	if got := detectRepoRoot(); got != repo {
		t.Fatalf("from repo root: got %q", got)
	}
	t.Chdir(dashboardDir) // `go run .` inside dashboard/
	if got := detectRepoRoot(); got != repo {
		t.Fatalf("from dashboard/: got %q", got)
	}
	elsewhere := t.TempDir()
	t.Chdir(elsewhere)
	if got := detectRepoRoot(); got != elsewhere {
		t.Fatalf("without data/: got %q, want cwd", got)
	}
}
