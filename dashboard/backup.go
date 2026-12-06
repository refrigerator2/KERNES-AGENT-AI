package main

import (
	"io"
	"net/http"
	"os"
	"path/filepath"
	"time"
)

// handleDatabaseBackup streams a consistent snapshot of crisis.db, so an operator can copy it to a USB stick.
// VACUUM INTO is safe while the engine keeps writing in WAL mode and does not block writers for long.
func (server *DashboardServer) handleDatabaseBackup(writer http.ResponseWriter, request *http.Request) {
	tempDir, err := os.MkdirTemp("", "nk_backup_*")
	if err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": "failed creating temp dir"})
		return
	}
	defer os.RemoveAll(tempDir)

	snapshotPath := filepath.Join(tempDir, "snapshot.db")
	if _, err := server.database.ExecContext(request.Context(), "VACUUM INTO ?", snapshotPath); err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": "snapshot failed: " + err.Error()})
		return
	}
	snapshot, err := os.Open(snapshotPath)
	if err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": "failed opening snapshot"})
		return
	}
	defer snapshot.Close()

	filename := "crisis-" + time.Now().UTC().Format("20060102-150405") + ".db"
	writer.Header().Set("Content-Type", "application/vnd.sqlite3")
	writer.Header().Set("Content-Disposition", `attachment; filename="`+filename+`"`)
	_, _ = io.Copy(writer, snapshot)
}
