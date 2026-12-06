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

func verifyAuditEntries(entries []AuditLogRecord) BlackBoxStatus {
	expectedPrevHash := strings.Repeat("0", 64)
	headHash := expectedPrevHash
	for i, entry := range entries {
		expectedEntryHash := computeAuditHash(entry.PrevHash, entry.Timestamp, entry.Action, entry.ParamsJSON, entry.ResultSummary)
		if entry.PrevHash != expectedPrevHash || entry.EntryHash != expectedEntryHash {
			brokenID := entry.ID
			return BlackBoxStatus{
				Valid:        false,
				TotalEntries: i + 1,
				BrokenID:     &brokenID,
				HeadHash:     headHash,
			}
		}
		expectedPrevHash = entry.EntryHash
		headHash = entry.EntryHash
	}
	return BlackBoxStatus{
		Valid:        true,
		TotalEntries: len(entries),
		BrokenID:     nil,
		HeadHash:     headHash,
	}
}

func (server *DashboardServer) verifyBlackBoxChain(ctx context.Context) (BlackBoxStatus, error) {
	entries, err := server.queryAuditLog(ctx, `SELECT id, timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash
		 FROM audit_log ORDER BY id ASC`)
	if err != nil {
		return BlackBoxStatus{}, fmt.Errorf("verify audit_log: %w", err)
	}
	return verifyAuditEntries(entries), nil
}

// handleBlackBoxExport downloads the full audit_log with its verification result, e.g. to save on a USB stick.
// Verification is computed in memory from the same snapshot as entries so concurrent writes cannot cause mismatch.
func (server *DashboardServer) handleBlackBoxExport(writer http.ResponseWriter, request *http.Request) {
	entries, err := server.queryAuditLog(request.Context(), `SELECT id, timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash
		 FROM audit_log ORDER BY id ASC`)
	if err != nil {
		writeJSON(writer, http.StatusInternalServerError, map[string]string{"error": err.Error()})
		return
	}
	verification := verifyAuditEntries(entries)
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
