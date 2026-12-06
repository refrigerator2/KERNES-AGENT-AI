package main

import (
	"database/sql"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestDatabaseBackupIsAConsistentSQLiteCopy(t *testing.T) {
	server, db, tempDir := setupTestDashboard(t)
	if _, err := db.Exec(`INSERT INTO blockades (edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at)
		VALUES ('[]', 'Tamka', 'flood', 45, 0, 1, 'confirmed', '[1]', 2, '2026-12-06T00:00:00Z')`); err != nil {
		t.Fatal(err)
	}

	rec := serve(server, http.MethodGet, "/api/backup/db", nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d %s", rec.Code, rec.Body.String())
	}
	if disposition := rec.Header().Get("Content-Disposition"); !strings.Contains(disposition, `attachment; filename="crisis-`) {
		t.Fatalf("Content-Disposition = %q", disposition)
	}
	if !strings.HasPrefix(rec.Body.String(), "SQLite format 3\x00") {
		t.Fatalf("download is not an SQLite file")
	}

	// The downloaded file must open on its own (e.g. on another laptop) and contain the live data.
	copyPath := filepath.Join(tempDir, "from-usb.db")
	if err := os.WriteFile(copyPath, rec.Body.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
	restored, err := sql.Open("sqlite", copyPath)
	if err != nil {
		t.Fatal(err)
	}
	defer restored.Close()
	var street string
	if err := restored.QueryRow(`SELECT street_name FROM blockades`).Scan(&street); err != nil || street != "Tamka" {
		t.Fatalf("restored copy: street=%q err=%v", street, err)
	}
}

func TestDatabaseBackupFailsCleanlyWhenDatabaseIsClosed(t *testing.T) {
	server, db, _ := setupTestDashboard(t)
	_ = db.Close()
	rec := serve(server, http.MethodGet, "/api/backup/db", nil)
	if rec.Code != http.StatusInternalServerError || !strings.Contains(rec.Body.String(), "snapshot failed") {
		t.Fatalf("expected 500 JSON error, got %d %s", rec.Code, rec.Body.String())
	}
}
