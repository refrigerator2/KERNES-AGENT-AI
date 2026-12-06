package main

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	_ "modernc.org/sqlite"
)

const (
	maxReportBodyBytes = 64 * 1024
	maxPhotoUploadSize = 10 * 1024 * 1024
	engineCallTimeout  = 45 * time.Second
)

type ServerConfig struct {
	ListenAddr       string
	DatabasePath     string
	RoadsGeoJSONPath string
	GraphPath        string
	EngineBinaryPath string
	StaticDir        string
}

type DashboardServer struct {
	config     ServerConfig
	database   *sql.DB
	engineCall func(ctx context.Context, toolName string, arguments any) ([]byte, error)
}

type BlockadeRecord struct {
	ID             int64    `json:"id"`
	EdgeIDs        []string `json:"edge_ids"`
	StreetName     string   `json:"street_name"`
	HazardType     string   `json:"hazard_type"`
	RadiusM        float64  `json:"radius_m"`
	BlocksFoot     bool     `json:"blocks_foot"`
	BlocksVehicle  bool     `json:"blocks_vehicle"`
	Status         string   `json:"status"`
	Color          string   `json:"color"`
	ReportIDs      []int64  `json:"report_ids"`
	ConfirmedCount int64    `json:"confirmed_count"`
	UpdatedAt      string   `json:"updated_at"`
}

type ReportRecord struct {
	ID              int64   `json:"id"`
	RawText         string  `json:"raw_text"`
	SourceTier      string  `json:"source_tier"`
	StreetNorm      string  `json:"street_norm"`
	CrossStreetNorm string  `json:"cross_street_norm"`
	HazardType      string  `json:"hazard_type"`
	Severity        string  `json:"severity"`
	Confidence      float64 `json:"confidence"`
	CreatedAt       string  `json:"created_at"`
}

type RouteRecord struct {
	ID                 int64       `json:"id"`
	FromLabel          string      `json:"from_label"`
	ToLabel            string      `json:"to_label"`
	Mode               string      `json:"mode"`
	Coords             [][]float64 `json:"coords"`
	InstructionsMD     string      `json:"instructions_md"`
	AvoidedBlockadeIDs []int64     `json:"avoided_blockade_ids"`
	CreatedAt          string      `json:"created_at"`
}

type AuditLogRecord struct {
	ID            int64  `json:"id"`
	Timestamp     string `json:"timestamp"`
	Actor         string `json:"actor"`
	Action        string `json:"action"`
	ParamsJSON    string `json:"params_json"`
	ResultSummary string `json:"result_summary"`
	PrevHash      string `json:"prev_hash"`
	EntryHash     string `json:"entry_hash"`
}

type BlackBoxStatus struct {
	Valid        bool   `json:"valid"`
	TotalEntries int    `json:"total_entries"`
	BrokenID     *int64 `json:"broken_id"`
	HeadHash     string `json:"head_hash"`
}

type POIRecord struct {
	ID       int64   `json:"id"`
	OSMID    string  `json:"osm_id"`
	Name     string  `json:"name"`
	Category string  `json:"category"`
	Street   string  `json:"street"`
	Lat      float64 `json:"lat"`
	Lon      float64 `json:"lon"`
}

type DashboardState struct {
	GeneratedAt   string           `json:"generated_at"`
	Blockades     []BlockadeRecord `json:"blockades"`
	Reports       []ReportRecord   `json:"reports"`
	LatestRoute   *RouteRecord     `json:"latest_route"`
	RoutesHistory []RouteRecord    `json:"routes_history"`
	AuditLog      []AuditLogRecord `json:"audit_log"`
	BlackBox      BlackBoxStatus   `json:"blackbox"`
	POICount      int64            `json:"poi_count"`
}

type HazardReportRequest struct {
	RawText     string `json:"raw_text"`
	Street      string `json:"street"`
	CrossStreet string `json:"cross_street"`
	HazardType  string `json:"hazard_type"`
	SourceTier  string `json:"source_tier"`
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

func openCrisisSQLite(databasePath string) (*sql.DB, error) {
	queryParams := url.Values{}
	queryParams.Add("_pragma", "journal_mode(WAL)")
	queryParams.Add("_pragma", "busy_timeout(5000)")
	queryParams.Add("_pragma", "foreign_keys(ON)")
	dsn := "file:" + databasePath + "?" + queryParams.Encode()

	database, err := sql.Open("sqlite", dsn)
	if err != nil {
		return nil, fmt.Errorf("open sqlite %s: %w", databasePath, err)
	}
	// Apply pragmas explicitly on the initial connection to guarantee WAL/timeouts immediately.
	for _, pragma := range []string{
		"PRAGMA journal_mode=WAL;",
		"PRAGMA busy_timeout=5000;",
		"PRAGMA foreign_keys=ON;",
	} {
		if _, err := database.Exec(pragma); err != nil {
			_ = database.Close()
			return nil, fmt.Errorf("exec %s: %w", pragma, err)
		}
	}
	return database, nil
}

func newDashboardServer(config ServerConfig, database *sql.DB) *DashboardServer {
	server := &DashboardServer{
		config:   config,
		database: database,
	}
	server.engineCall = server.callRustEngineCLI
	return server
}

func (server *DashboardServer) callRustEngineCLI(ctx context.Context, toolName string, arguments any) ([]byte, error) {
	if _, err := os.Stat(server.config.EngineBinaryPath); err != nil {
		return nil, fmt.Errorf("crisis-engine binary not found at %s: %w", server.config.EngineBinaryPath, err)
	}
	encodedArgs, err := json.Marshal(arguments)
	if err != nil {
		return nil, fmt.Errorf("marshal tool arguments: %w", err)
	}

	callCtx, cancel := context.WithTimeout(ctx, engineCallTimeout)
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
	mux.HandleFunc("/", server.handleRootOrStatic)
	return withLocalCORS(mux)
}

func withLocalCORS(next http.Handler) http.Handler {
	return http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		writer.Header().Set("Access-Control-Allow-Origin", "*")
		writer.Header().Set("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
		writer.Header().Set("Access-Control-Allow-Headers", "Content-Type")
		if request.Method == http.MethodOptions {
			writer.WriteHeader(http.StatusNoContent)
			return
		}
		next.ServeHTTP(writer, request)
	})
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

func (server *DashboardServer) handleState(writer http.ResponseWriter, request *http.Request) {
	includeCleared := request.URL.Query().Get("include_cleared") == "1"
	state, err := server.loadDashboardState(request.Context(), includeCleared)
	if err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": err.Error()})
		return
	}
	writeJSON(writer, http.StatusOK, state)
}

func (server *DashboardServer) handlePOIs(writer http.ResponseWriter, request *http.Request) {
	query := strings.TrimSpace(request.URL.Query().Get("q"))
	category := strings.TrimSpace(request.URL.Query().Get("category"))
	limit := 200
	if rawLimit := request.URL.Query().Get("limit"); rawLimit != "" {
		if parsed, err := strconv.Atoi(rawLimit); err == nil && parsed > 0 && parsed <= 500 {
			limit = parsed
		}
	}

	var (
		rows *sql.Rows
		err  error
	)
	switch {
	case category != "" && query != "":
		rows, err = server.database.QueryContext(
			request.Context(),
			`SELECT id, osm_id, name, category, street, lat, lon FROM pois
			 WHERE category = ? AND (name LIKE ? OR street LIKE ?)
			 ORDER BY id ASC LIMIT ?`,
			category, "%"+query+"%", "%"+query+"%", limit,
		)
	case category != "":
		rows, err = server.database.QueryContext(
			request.Context(),
			`SELECT id, osm_id, name, category, street, lat, lon FROM pois
			 WHERE category = ? ORDER BY id ASC LIMIT ?`,
			category, limit,
		)
	case query != "":
		rows, err = server.database.QueryContext(
			request.Context(),
			`SELECT id, osm_id, name, category, street, lat, lon FROM pois
			 WHERE name LIKE ? OR street LIKE ? ORDER BY id ASC LIMIT ?`,
			"%"+query+"%", "%"+query+"%", limit,
		)
	default:
		rows, err = server.database.QueryContext(
			request.Context(),
			`SELECT id, osm_id, name, category, street, lat, lon FROM pois ORDER BY id ASC LIMIT ?`,
			limit,
		)
	}
	if err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": err.Error()})
		return
	}
	defer rows.Close()

	pois := make([]POIRecord, 0)
	for rows.Next() {
		var poi POIRecord
		if err := rows.Scan(&poi.ID, &poi.OSMID, &poi.Name, &poi.Category, &poi.Street, &poi.Lat, &poi.Lon); err != nil {
			writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": err.Error()})
			return
		}
		pois = append(pois, poi)
	}
	if err := rows.Err(); err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": err.Error()})
		return
	}
	writeJSON(writer, http.StatusOK, map[string]any{"pois": pois, "count": len(pois)})
}

func (server *DashboardServer) handleEventsSSE(writer http.ResponseWriter, request *http.Request) {
	flusher, ok := writer.(http.Flusher)
	if !ok {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": "streaming unsupported"})
		return
	}

	writer.Header().Set("Content-Type", "text/event-stream")
	writer.Header().Set("Cache-Control", "no-cache")
	writer.Header().Set("Connection", "keep-alive")

	sendStateEvent := func() error {
		state, err := server.loadDashboardState(request.Context(), false)
		if err != nil {
			return err
		}
		payload, err := json.Marshal(state)
		if err != nil {
			return err
		}
		if _, err := fmt.Fprintf(writer, "event: state\ndata: %s\n\n", payload); err != nil {
			return err
		}
		flusher.Flush()
		return nil
	}

	lastFingerprint, _ := server.stateFingerprint(request.Context())
	if err := sendStateEvent(); err != nil {
		return
	}

	pollTicker := time.NewTicker(1 * time.Second)
	heartbeatTicker := time.NewTicker(20 * time.Second)
	defer pollTicker.Stop()
	defer heartbeatTicker.Stop()

	for {
		select {
		case <-request.Context().Done():
			return
		case <-pollTicker.C:
			currentFingerprint, err := server.stateFingerprint(request.Context())
			if err != nil || currentFingerprint == lastFingerprint {
				continue
			}
			lastFingerprint = currentFingerprint
			if err := sendStateEvent(); err != nil {
				return
			}
		case <-heartbeatTicker.C:
			if _, err := fmt.Fprint(writer, ": keepalive\n\n"); err != nil {
				return
			}
			flusher.Flush()
		}
	}
}

func (server *DashboardServer) handleReport(writer http.ResponseWriter, request *http.Request) {
	request.Body = http.MaxBytesReader(writer, request.Body, maxReportBodyBytes)
	var payload HazardReportRequest
	decoder := json.NewDecoder(request.Body)
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&payload); err != nil {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "invalid JSON body: " + err.Error()})
		return
	}

	payload.Street = strings.TrimSpace(payload.Street)
	payload.CrossStreet = strings.TrimSpace(payload.CrossStreet)
	payload.HazardType = strings.TrimSpace(payload.HazardType)
	payload.RawText = strings.TrimSpace(payload.RawText)
	payload.SourceTier = strings.TrimSpace(payload.SourceTier)

	if payload.Street == "" {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "street is required"})
		return
	}
	if payload.HazardType == "" {
		payload.HazardType = "other"
	}
	if payload.SourceTier == "" {
		payload.SourceTier = "citizen"
	}
	if payload.RawText == "" {
		payload.RawText = fmt.Sprintf("Mobile report: %s on %s", payload.HazardType, payload.Street)
	}

	// Mobile reports are untrusted external input, so never auto-approve major road closures.
	engineArgs := map[string]any{
		"raw_text":          payload.RawText,
		"street":            payload.Street,
		"hazard_type":       payload.HazardType,
		"source_tier":       payload.SourceTier,
		"operator_approved": false,
	}
	if payload.CrossStreet != "" {
		engineArgs["cross_street"] = payload.CrossStreet
	}

	rawResult, err := server.engineCall(request.Context(), "add_blockade", engineArgs)
	if err != nil {
		writeJSON(writer, http.StatusBadGateway, map[string]string{"error": err.Error()})
		return
	}
	writer.Header().Set("Content-Type", "application/json; charset=utf-8")
	writer.WriteHeader(http.StatusOK)
	_, _ = writer.Write(rawResult)
}

func (server *DashboardServer) handlePhotoUpload(writer http.ResponseWriter, request *http.Request) {
	request.Body = http.MaxBytesReader(writer, request.Body, maxPhotoUploadSize+64*1024)
	if err := request.ParseMultipartForm(maxPhotoUploadSize); err != nil {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "invalid multipart upload: " + err.Error()})
		return
	}

	file, _, err := request.FormFile("photo")
	if err != nil {
		file, _, err = request.FormFile("image")
		if err != nil {
			writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "missing multipart file field 'photo' or 'image'"})
			return
		}
	}
	defer file.Close()

	imageBytes, err := io.ReadAll(io.LimitReader(file, maxPhotoUploadSize+1))
	if err != nil {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "failed reading uploaded image"})
		return
	}
	if len(imageBytes) == 0 {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "uploaded image is empty"})
		return
	}
	if len(imageBytes) > maxPhotoUploadSize {
		writeJSON(writer, http.StatusRequestEntityTooLarge, map[string]string{"error": "image exceeds 10 MiB limit"})
		return
	}

	detectedType := http.DetectContentType(imageBytes)
	extension, allowed := allowedImageExtension(detectedType)
	if !allowed {
		writeJSON(writer, http.StatusUnsupportedMediaType, map[string]string{
			"error": "unsupported image type " + detectedType + " (allowed: image/png, image/jpeg, image/webp)",
		})
		return
	}

	tempFile, err := os.CreateTemp("", "nk_photo_*"+extension)
	if err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": "failed creating temp file"})
		return
	}
	tempPath := tempFile.Name()
	defer os.Remove(tempPath)

	if _, err := tempFile.Write(imageBytes); err != nil {
		_ = tempFile.Close()
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": "failed saving uploaded image"})
		return
	}
	if err := tempFile.Close(); err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": "failed flushing uploaded image"})
		return
	}

	rawResult, err := server.engineCall(request.Context(), "analyze_photo", map[string]any{
		"image_path": tempPath,
	})
	if err != nil {
		writeJSON(writer, http.StatusBadGateway, map[string]string{"error": err.Error()})
		return
	}
	writer.Header().Set("Content-Type", "application/json; charset=utf-8")
	writer.WriteHeader(http.StatusOK)
	_, _ = writer.Write(rawResult)
}

func (server *DashboardServer) handleRoute(writer http.ResponseWriter, request *http.Request) {
	request.Body = http.MaxBytesReader(writer, request.Body, maxReportBodyBytes)
	var payload struct {
		From string `json:"from"`
		To   string `json:"to"`
		Mode string `json:"mode"`
	}
	if err := json.NewDecoder(request.Body).Decode(&payload); err != nil {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "invalid JSON body"})
		return
	}
	payload.From = strings.TrimSpace(payload.From)
	payload.To = strings.TrimSpace(payload.To)
	payload.Mode = strings.TrimSpace(payload.Mode)
	if payload.From == "" || payload.To == "" {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "from and to are required"})
		return
	}
	if payload.Mode == "" {
		payload.Mode = "foot"
	}
	rawResult, err := server.engineCall(request.Context(), "route", map[string]any{
		"from": payload.From,
		"to":   payload.To,
		"mode": payload.Mode,
	})
	if err != nil {
		writeJSON(writer, http.StatusBadGateway, map[string]string{"error": err.Error()})
		return
	}
	writer.Header().Set("Content-Type", "application/json; charset=utf-8")
	writer.WriteHeader(http.StatusOK)
	_, _ = writer.Write(rawResult)
}

func (server *DashboardServer) handleFindNearest(writer http.ResponseWriter, request *http.Request) {
	request.Body = http.MaxBytesReader(writer, request.Body, maxReportBodyBytes)
	var payload struct {
		From     string `json:"from"`
		Category string `json:"category"`
		Mode     string `json:"mode"`
	}
	if err := json.NewDecoder(request.Body).Decode(&payload); err != nil {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "invalid JSON body"})
		return
	}
	payload.From = strings.TrimSpace(payload.From)
	payload.Category = strings.TrimSpace(payload.Category)
	payload.Mode = strings.TrimSpace(payload.Mode)
	if payload.From == "" || payload.Category == "" {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "from and category are required"})
		return
	}
	if payload.Mode == "" {
		payload.Mode = "foot"
	}
	rawResult, err := server.engineCall(request.Context(), "find_nearest", map[string]any{
		"from":     payload.From,
		"category": payload.Category,
		"mode":     payload.Mode,
	})
	if err != nil {
		writeJSON(writer, http.StatusBadGateway, map[string]string{"error": err.Error()})
		return
	}
	writer.Header().Set("Content-Type", "application/json; charset=utf-8")
	writer.WriteHeader(http.StatusOK)
	_, _ = writer.Write(rawResult)
}

func allowedImageExtension(mimeType string) (string, bool) {
	switch mimeType {
	case "image/png":
		return ".png", true
	case "image/jpeg":
		return ".jpg", true
	case "image/webp":
		return ".webp", true
	default:
		return "", false
	}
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
		},
	})
}

func (server *DashboardServer) stateFingerprint(ctx context.Context) (string, error) {
	var (
		auditMaxID     sql.NullInt64
		blockadeMaxUpd sql.NullString
		blockadeCount  int64
		routeMaxID     sql.NullInt64
		reportMaxID    sql.NullInt64
	)
	err := server.database.QueryRowContext(ctx, `
		SELECT
			(SELECT MAX(id) FROM audit_log),
			(SELECT MAX(updated_at) FROM blockades),
			(SELECT COUNT(*) FROM blockades),
			(SELECT MAX(id) FROM routes_history),
			(SELECT MAX(id) FROM reports)
	`).Scan(&auditMaxID, &blockadeMaxUpd, &blockadeCount, &routeMaxID, &reportMaxID)
	if err != nil {
		return "", err
	}
	return fmt.Sprintf("%d|%s|%d|%d|%d", auditMaxID.Int64, blockadeMaxUpd.String, blockadeCount, routeMaxID.Int64, reportMaxID.Int64), nil
}

func (server *DashboardServer) loadDashboardState(ctx context.Context, includeCleared bool) (DashboardState, error) {
	blockades, err := server.queryBlockades(ctx, includeCleared)
	if err != nil {
		return DashboardState{}, err
	}
	reports, err := server.queryReports(ctx)
	if err != nil {
		return DashboardState{}, err
	}
	routesHistory, err := server.queryRoutesHistory(ctx)
	if err != nil {
		return DashboardState{}, err
	}
	auditLog, err := server.queryRecentAuditLog(ctx)
	if err != nil {
		return DashboardState{}, err
	}
	blackbox, err := server.verifyBlackBoxChain(ctx)
	if err != nil {
		return DashboardState{}, err
	}
	var poiCount int64
	if err := server.database.QueryRowContext(ctx, "SELECT COUNT(*) FROM pois").Scan(&poiCount); err != nil {
		return DashboardState{}, err
	}

	var latestRoute *RouteRecord
	if len(routesHistory) > 0 {
		routeCopy := routesHistory[0]
		latestRoute = &routeCopy
	}

	return DashboardState{
		GeneratedAt:   time.Now().UTC().Format(time.RFC3339),
		Blockades:     blockades,
		Reports:       reports,
		LatestRoute:   latestRoute,
		RoutesHistory: routesHistory,
		AuditLog:      auditLog,
		BlackBox:      blackbox,
		POICount:      poiCount,
	}, nil
}

func (server *DashboardServer) queryBlockades(ctx context.Context, includeCleared bool) ([]BlockadeRecord, error) {
	query := `SELECT id, edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at
	          FROM blockades`
	if !includeCleared {
		query += ` WHERE status != 'cleared'`
	}
	query += ` ORDER BY id DESC`

	rows, err := server.database.QueryContext(ctx, query)
	if err != nil {
		return nil, fmt.Errorf("query blockades: %w", err)
	}
	defer rows.Close()

	blockades := make([]BlockadeRecord, 0)
	for rows.Next() {
		var (
			record        BlockadeRecord
			edgeIDsJSON   string
			reportIDsJSON string
			blocksFoot    int
			blocksVehicle int
		)
		if err := rows.Scan(
			&record.ID, &edgeIDsJSON, &record.StreetName, &record.HazardType,
			&record.RadiusM, &blocksFoot, &blocksVehicle, &record.Status,
			&reportIDsJSON, &record.ConfirmedCount, &record.UpdatedAt,
		); err != nil {
			return nil, fmt.Errorf("scan blockade: %w", err)
		}
		record.BlocksFoot = blocksFoot != 0
		record.BlocksVehicle = blocksVehicle != 0
		record.Color = blockadeColor(record.Status)
		_ = json.Unmarshal([]byte(edgeIDsJSON), &record.EdgeIDs)
		if record.EdgeIDs == nil {
			record.EdgeIDs = []string{}
		}
		_ = json.Unmarshal([]byte(reportIDsJSON), &record.ReportIDs)
		if record.ReportIDs == nil {
			record.ReportIDs = []int64{}
		}
		blockades = append(blockades, record)
	}
	return blockades, rows.Err()
}

func blockadeColor(status string) string {
	switch status {
	case "confirmed":
		return "red"
	case "unverified", "conflict":
		return "yellow"
	default:
		return "gray"
	}
}

func (server *DashboardServer) queryReports(ctx context.Context) ([]ReportRecord, error) {
	rows, err := server.database.QueryContext(
		ctx,
		`SELECT id, raw_text, source_tier, street_norm, COALESCE(cross_street_norm, ''), hazard_type, severity, confidence, created_at
		 FROM reports ORDER BY id DESC LIMIT 50`,
	)
	if err != nil {
		return nil, fmt.Errorf("query reports: %w", err)
	}
	defer rows.Close()

	reports := make([]ReportRecord, 0)
	for rows.Next() {
		var record ReportRecord
		if err := rows.Scan(
			&record.ID, &record.RawText, &record.SourceTier, &record.StreetNorm,
			&record.CrossStreetNorm, &record.HazardType, &record.Severity,
			&record.Confidence, &record.CreatedAt,
		); err != nil {
			return nil, fmt.Errorf("scan report: %w", err)
		}
		reports = append(reports, record)
	}
	return reports, rows.Err()
}

func (server *DashboardServer) queryRoutesHistory(ctx context.Context) ([]RouteRecord, error) {
	rows, err := server.database.QueryContext(
		ctx,
		`SELECT id, from_label, to_label, mode, coords_json, instructions_md, avoided_blockade_ids_json, created_at
		 FROM routes_history ORDER BY id DESC LIMIT 10`,
	)
	if err != nil {
		return nil, fmt.Errorf("query routes_history: %w", err)
	}
	defer rows.Close()

	routes := make([]RouteRecord, 0)
	for rows.Next() {
		var (
			record       RouteRecord
			coordsJSON   string
			avoidedJSON  string
		)
		if err := rows.Scan(
			&record.ID, &record.FromLabel, &record.ToLabel, &record.Mode,
			&coordsJSON, &record.InstructionsMD, &avoidedJSON, &record.CreatedAt,
		); err != nil {
			return nil, fmt.Errorf("scan route: %w", err)
		}
		_ = json.Unmarshal([]byte(coordsJSON), &record.Coords)
		if record.Coords == nil {
			record.Coords = [][]float64{}
		}
		_ = json.Unmarshal([]byte(avoidedJSON), &record.AvoidedBlockadeIDs)
		if record.AvoidedBlockadeIDs == nil {
			record.AvoidedBlockadeIDs = []int64{}
		}
		routes = append(routes, record)
	}
	return routes, rows.Err()
}

func (server *DashboardServer) queryRecentAuditLog(ctx context.Context) ([]AuditLogRecord, error) {
	rows, err := server.database.QueryContext(
		ctx,
		`SELECT id, timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash
		 FROM audit_log ORDER BY id DESC LIMIT 100`,
	)
	if err != nil {
		return nil, fmt.Errorf("query audit_log: %w", err)
	}
	defer rows.Close()

	entries := make([]AuditLogRecord, 0)
	for rows.Next() {
		var entry AuditLogRecord
		if err := rows.Scan(
			&entry.ID, &entry.Timestamp, &entry.Actor, &entry.Action,
			&entry.ParamsJSON, &entry.ResultSummary, &entry.PrevHash, &entry.EntryHash,
		); err != nil {
			return nil, fmt.Errorf("scan audit_log: %w", err)
		}
		entries = append(entries, entry)
	}
	return entries, rows.Err()
}

func computeAuditHash(prevHash, timestamp, action, paramsJSON, resultSummary string) string {
	hasher := sha256.New()
	hasher.Write([]byte(prevHash))
	hasher.Write([]byte(timestamp))
	hasher.Write([]byte(action))
	hasher.Write([]byte(paramsJSON))
	hasher.Write([]byte(resultSummary))
	return hex.EncodeToString(hasher.Sum(nil))
}

func (server *DashboardServer) verifyBlackBoxChain(ctx context.Context) (BlackBoxStatus, error) {
	rows, err := server.database.QueryContext(
		ctx,
		`SELECT id, timestamp, action, params_json, result_summary, prev_hash, entry_hash
		 FROM audit_log ORDER BY id ASC`,
	)
	if err != nil {
		return BlackBoxStatus{}, fmt.Errorf("verify audit_log: %w", err)
	}
	defer rows.Close()

	expectedPrevHash := strings.Repeat("0", 64)
	headHash := expectedPrevHash
	totalEntries := 0

	for rows.Next() {
		var (
			id            int64
			timestamp     string
			action        string
			paramsJSON    string
			resultSummary string
			prevHash      string
			entryHash     string
		)
		if err := rows.Scan(&id, &timestamp, &action, &paramsJSON, &resultSummary, &prevHash, &entryHash); err != nil {
			return BlackBoxStatus{}, fmt.Errorf("scan audit_log verification row: %w", err)
		}
		totalEntries++
		expectedEntryHash := computeAuditHash(prevHash, timestamp, action, paramsJSON, resultSummary)
		if prevHash != expectedPrevHash || entryHash != expectedEntryHash {
			brokenID := id
			return BlackBoxStatus{
				Valid:        false,
				TotalEntries: totalEntries,
				BrokenID:     &brokenID,
				HeadHash:     headHash,
			}, nil
		}
		expectedPrevHash = entryHash
		headHash = entryHash
	}
	if err := rows.Err(); err != nil {
		return BlackBoxStatus{}, err
	}
	return BlackBoxStatus{
		Valid:        true,
		TotalEntries: totalEntries,
		BrokenID:     nil,
		HeadHash:     headHash,
	}, nil
}

func writeJSON(writer http.ResponseWriter, statusCode int, value any) {
	writer.Header().Set("Content-Type", "application/json; charset=utf-8")
	writer.WriteHeader(statusCode)
	_ = json.NewEncoder(writer).Encode(value)
}

func main() {
	config := loadConfigFromEnv()
	database, err := openCrisisSQLite(config.DatabasePath)
	if err != nil {
		log.Fatalf("failed to open crisis database: %v", err)
	}
	defer database.Close()

	server := newDashboardServer(config, database)
	httpServer := &http.Server{
		Addr:              config.ListenAddr,
		Handler:           server.routes(),
		ReadHeaderTimeout: 10 * time.Second,
	}

	log.Printf("[dashboard] listening on %s (db=%s, roads=%s)", config.ListenAddr, config.DatabasePath, config.RoadsGeoJSONPath)
	if err := httpServer.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
		log.Fatalf("server error: %v", err)
	}
}
