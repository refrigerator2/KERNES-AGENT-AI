package main

import (
	"context"
	"database/sql"
	"encoding/json"
	"net/http"
	"os"
)

type DashboardServer struct {
	config     ServerConfig
	database   *sql.DB
	engineCall func(ctx context.Context, toolName string, arguments any) ([]byte, error)
	agent      *agentBridge
}

func newDashboardServer(config ServerConfig, database *sql.DB) *DashboardServer {
	server := &DashboardServer{
		config:   config,
		database: database,
		agent:    newAgentBridge(config),
	}
	server.engineCall = server.callRustEngineCLI
	return server
}

func (server *DashboardServer) routes() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /api/health", server.handleHealth)
	mux.HandleFunc("GET /api/roads", server.handleRoadsGeoJSON)
	mux.HandleFunc("GET /api/state", server.handleState)
	mux.HandleFunc("GET /api/pois", server.handlePOIs)
	mux.HandleFunc("GET /api/events", server.handleEventsSSE)
	mux.HandleFunc("POST /api/report", server.handleReport)
	mux.HandleFunc("POST /api/photo", server.handlePhotoUpload)
	mux.HandleFunc("POST /api/route", server.handleRoute)
	mux.HandleFunc("POST /api/find-nearest", server.handleFindNearest)
	mux.HandleFunc("GET /api/ambulance-coverage", server.handleAmbulanceCoverage)
	mux.HandleFunc("POST /api/chat", server.handleChat)
	mux.HandleFunc("POST /api/chat/permission", server.handleChatPermission)
	mux.HandleFunc("GET /api/blackbox/export", server.handleBlackBoxExport)
	mux.HandleFunc("GET /api/backup/db", server.handleDatabaseBackup)
	mux.HandleFunc("GET /api/demo/reports", server.handleDemoReports)
	mux.HandleFunc("POST /api/demo/replay", server.handleDemoReplay)
	mux.HandleFunc("/", server.handleRootOrStatic)
	// Reject cross-site state-changing requests (CSRF) while allowing same-origin UI and local CLI calls.
	return http.NewCrossOriginProtection().Handler(mux)
}

func (server *DashboardServer) handleHealth(writer http.ResponseWriter, request *http.Request) {
	_, roadsErr := os.Stat(server.config.RoadsGeoJSONPath)
	_, engineErr := os.Stat(server.config.EngineBinaryPath)
	dbErr := server.database.PingContext(request.Context())

	status := "ok"
	code := http.StatusOK
	if dbErr != nil {
		status = "degraded"
		code = http.StatusServiceUnavailable
	}
	writeJSON(writer, code, map[string]any{
		"status":               status,
		"db_ok":                dbErr == nil,
		"roads_geojson_exists": roadsErr == nil,
		"engine_available":     engineErr == nil,
		"ollama":               server.checkOllama(request.Context()),
	})
}

func (server *DashboardServer) handleRoadsGeoJSON(writer http.ResponseWriter, request *http.Request) {
	if _, err := os.Stat(server.config.RoadsGeoJSONPath); err != nil {
		writeJSON(writer, http.StatusNotFound, map[string]string{
			"error": "warsaw_roads.geojson not found; run scripts/build_warsaw_data.py",
		})
		return
	}
	writer.Header().Set("Content-Type", "application/geo+json; charset=utf-8")
	writer.Header().Set("Cache-Control", "public, max-age=3600")
	http.ServeFile(writer, request, server.config.RoadsGeoJSONPath)
}

func (server *DashboardServer) handleRootOrStatic(writer http.ResponseWriter, request *http.Request) {
	if info, err := os.Stat(server.config.StaticDir); err == nil && info.IsDir() {
		http.FileServer(http.Dir(server.config.StaticDir)).ServeHTTP(writer, request)
		return
	}
	if request.URL.Path != "/" {
		http.NotFound(writer, request)
		return
	}
	writeJSON(writer, http.StatusOK, map[string]any{
		"service": "nawigator-kryzysowy-dashboard-api",
		"endpoints": []string{
			"GET /api/health",
			"GET /api/roads",
			"GET /api/state",
			"GET /api/pois",
			"GET /api/events",
			"POST /api/report",
			"POST /api/photo",
			"POST /api/route",
			"POST /api/find-nearest",
			"POST /api/chat",
		},
	})
}

func writeJSON(writer http.ResponseWriter, statusCode int, value any) {
	writer.Header().Set("Content-Type", "application/json; charset=utf-8")
	writer.WriteHeader(statusCode)
	_ = json.NewEncoder(writer).Encode(value)
}
