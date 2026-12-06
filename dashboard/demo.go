package main

import (
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"strings"
)

// demoReport mirrors one entry of data/demo_reports.json (curated chaotic Polish crisis messages).
type demoReport struct {
	ID              int     `json:"id"`
	RawText         string  `json:"raw_text"`
	SourceTier      string  `json:"source_tier"`
	StreetNorm      string  `json:"street_norm"`
	CrossStreetNorm *string `json:"cross_street_norm"`
	HazardType      string  `json:"hazard_type"`
	Severity        string  `json:"severity"`
	Confidence      float64 `json:"confidence"`
	Notes           string  `json:"notes"`
}

func (server *DashboardServer) loadDemoReports() ([]demoReport, error) {
	raw, err := os.ReadFile(server.config.DemoReportsPath)
	if err != nil {
		return nil, fmt.Errorf("read demo reports: %w", err)
	}
	var reports []demoReport
	if err := json.Unmarshal(raw, &reports); err != nil {
		return nil, fmt.Errorf("parse demo reports: %w", err)
	}
	return reports, nil
}

func (server *DashboardServer) handleDemoReports(writer http.ResponseWriter, _ *http.Request) {
	reports, err := server.loadDemoReports()
	if err != nil {
		writeJSON(writer, http.StatusNotFound, map[string]string{"error": err.Error()})
		return
	}
	writeJSON(writer, http.StatusOK, map[string]any{"reports": reports, "count": len(reports)})
}

// handleDemoReplay feeds one curated report into the engine. Clients send only an id, never report content,
// so this endpoint cannot be used to inject arbitrary blockades. The browser paces the replay.
func (server *DashboardServer) handleDemoReplay(writer http.ResponseWriter, request *http.Request) {
	request.Body = http.MaxBytesReader(writer, request.Body, maxReportBodyBytes)
	var payload struct {
		ID int `json:"id"`
	}
	if err := json.NewDecoder(request.Body).Decode(&payload); err != nil {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "invalid JSON body"})
		return
	}
	reports, err := server.loadDemoReports()
	if err != nil {
		writeJSON(writer, http.StatusNotFound, map[string]string{"error": err.Error()})
		return
	}
	var report *demoReport
	for index := range reports {
		if reports[index].ID == payload.ID {
			report = &reports[index]
			break
		}
	}
	if report == nil {
		writeJSON(writer, http.StatusNotFound, map[string]string{"error": fmt.Sprintf("demo report #%d not found", payload.ID)})
		return
	}

	// Not a hazard: a lost-user description needs the LLM to extract clues, so it is left to the ACP agent.
	if report.HazardType == "lost_user_clues" {
		writeJSON(writer, http.StatusOK, map[string]any{
			"report":  report,
			"skipped": true,
			"reason":  "Zapytanie lokalizacyjne: obsługuje agent ACP (locate_by_clues).",
		})
		return
	}

	engineArgs := map[string]any{
		"raw_text":          report.RawText,
		"street":            report.StreetNorm,
		"hazard_type":       report.HazardType,
		"source_tier":       report.SourceTier,
		"operator_approved": false, // replay goes through the same permission gate as live reports
	}
	if report.CrossStreetNorm != nil && strings.TrimSpace(*report.CrossStreetNorm) != "" {
		engineArgs["cross_street"] = *report.CrossStreetNorm
	}
	if report.Severity != "" {
		engineArgs["severity"] = report.Severity
	}
	if report.Confidence > 0 {
		engineArgs["confidence"] = report.Confidence
	}

	rawResult, err := server.engineCall(request.Context(), "add_blockade", engineArgs)
	if err != nil {
		writeJSON(writer, http.StatusBadGateway, map[string]any{"report": report, "error": err.Error()})
		return
	}
	writeJSON(writer, http.StatusOK, map[string]any{
		"report":  report,
		"skipped": false,
		"result":  json.RawMessage(rawResult),
	})
}
