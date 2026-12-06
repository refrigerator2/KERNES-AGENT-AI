package main

import (
	"os"
	"path/filepath"
	"strings"
)

type ServerConfig struct {
	ListenAddr       string
	DatabasePath     string
	RoadsGeoJSONPath string
	GraphPath        string
	EngineBinaryPath string
	StaticDir        string
	DemoReportsPath  string
	OllamaHost       string
	OllamaModel      string
	AgentPython      string
	AgentScript      string
}

func loadConfigFromEnv() ServerConfig {
	repoRoot := detectRepoRoot()
	dataDir := envOrDefault("CRISIS_DATA_DIR", filepath.Join(repoRoot, "data"))
	graphPath := os.Getenv("CRISIS_GRAPH_PATH")
	if graphPath == "" {
		graphPath = envOrDefault("WARSAW_GRAPH_PATH", filepath.Join(dataDir, "warsaw_graph.json"))
	}
	return ServerConfig{
		ListenAddr:       envOrDefault("DASHBOARD_ADDR", ":8080"),
		DatabasePath:     envOrDefault("CRISIS_DB_PATH", filepath.Join(dataDir, "crisis.db")),
		RoadsGeoJSONPath: envOrDefault("WARSAW_ROADS_GEOJSON_PATH", filepath.Join(dataDir, "warsaw_roads.geojson")),
		GraphPath:        graphPath,
		EngineBinaryPath: envOrDefault("CRISIS_ENGINE_PATH", filepath.Join(repoRoot, "engine", "target", "release", "crisis-engine")),
		StaticDir:        envOrDefault("DASHBOARD_STATIC_DIR", filepath.Join(repoRoot, "dashboard", "static")),
		DemoReportsPath:  envOrDefault("CRISIS_DEMO_REPORTS_PATH", filepath.Join(dataDir, "demo_reports.json")),
		// Same defaults as agent/: the model runs on this machine (or a LAN GPU box), never in the cloud.
		OllamaHost:  strings.TrimRight(envOrDefault("OLLAMA_HOST", "http://127.0.0.1:11434"), "/"),
		OllamaModel: envOrDefault("OLLAMA_MODEL", "qwen2.5:7b"),
		AgentPython: envOrDefault("CRISIS_AGENT_PYTHON", filepath.Join(repoRoot, "agent", ".venv", "bin", "python")),
		AgentScript: envOrDefault("CRISIS_AGENT_SCRIPT", filepath.Join(repoRoot, "agent", "acp_agent.py")),
	}
}

func detectRepoRoot() string {
	cwd, err := os.Getwd()
	if err != nil {
		return "."
	}
	if _, err := os.Stat(filepath.Join(cwd, "data")); err == nil {
		return cwd
	}
	parent := filepath.Dir(cwd)
	if _, err := os.Stat(filepath.Join(parent, "data")); err == nil {
		return parent
	}
	return cwd
}

func envOrDefault(key, fallback string) string {
	if value := strings.TrimSpace(os.Getenv(key)); value != "" {
		return value
	}
	return fallback
}
