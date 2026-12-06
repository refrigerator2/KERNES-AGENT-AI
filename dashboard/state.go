package main

import (
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"time"
)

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
		if parsed, err := strconv.Atoi(rawLimit); err == nil && parsed > 0 && parsed <= 2000 {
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

const routeColumns = `SELECT id, from_label, to_label, mode, coords_json, instructions_md, avoided_blockade_ids_json, created_at
		 FROM routes_history`

func (server *DashboardServer) queryRoutesHistory(ctx context.Context) ([]RouteRecord, error) {
	return server.queryRoutes(ctx, routeColumns+` ORDER BY id DESC LIMIT 10`)
}

func (server *DashboardServer) queryRoutes(ctx context.Context, query string, args ...any) ([]RouteRecord, error) {
	rows, err := server.database.QueryContext(ctx, query, args...)
	if err != nil {
		return nil, fmt.Errorf("query routes_history: %w", err)
	}
	defer rows.Close()

	routes := make([]RouteRecord, 0)
	for rows.Next() {
		var (
			record      RouteRecord
			coordsJSON  string
			avoidedJSON string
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
	return server.queryAuditLog(ctx, `SELECT id, timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash
		 FROM audit_log ORDER BY id DESC LIMIT 100`)
}

func (server *DashboardServer) queryAuditLog(ctx context.Context, query string) ([]AuditLogRecord, error) {
	rows, err := server.database.QueryContext(ctx, query)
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
