package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"net/http"
	"strings"
	"time"
)

type BlackBoxStatus struct {
	Valid        bool   `json:"valid"`
	TotalEntries int    `json:"total_entries"`
	BrokenID     *int64 `json:"broken_id"`
	HeadHash     string `json:"head_hash"`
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

// handleBlackBoxExport downloads the full audit_log with its verification result, e.g. to save on a USB stick.
func (server *DashboardServer) handleBlackBoxExport(writer http.ResponseWriter, request *http.Request) {
	verification, err := server.verifyBlackBoxChain(request.Context())
	if err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": err.Error()})
		return
	}
	entries, err := server.queryAuditLog(request.Context(), `SELECT id, timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash
		 FROM audit_log ORDER BY id ASC`)
	if err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": err.Error()})
		return
	}
	exportedAt := time.Now().UTC()
	filename := "blackbox-" + exportedAt.Format("20060102-150405") + ".json"
	writer.Header().Set("Content-Disposition", `attachment; filename="`+filename+`"`)
	writeJSON(writer, http.StatusOK, map[string]any{
		"exported_at":  exportedAt.Format(time.RFC3339),
		"hash_formula": "entry_hash = SHA256(prev_hash || timestamp || action || params_json || result_summary)",
		"verification": verification,
		"entries":      entries,
	})
}
