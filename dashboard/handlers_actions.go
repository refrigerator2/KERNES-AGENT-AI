package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"strings"
)

type HazardReportRequest struct {
	RawText     string `json:"raw_text"`
	Street      string `json:"street"`
	CrossStreet string `json:"cross_street"`
	HazardType  string `json:"hazard_type"`
	SourceTier  string `json:"source_tier"` // accepted for compatibility, ignored (see handleReport)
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

	if payload.Street == "" {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "street is required"})
		return
	}
	if payload.HazardType == "" {
		payload.HazardType = "other"
	}
	if payload.RawText == "" {
		payload.RawText = fmt.Sprintf("Mobile report: %s on %s", payload.HazardType, payload.Street)
	}

	// Mobile reports are untrusted external input: the client-sent source_tier is ignored, because
	// the engine skips the major-road permission gate for any tier other than "citizen".
	engineArgs := map[string]any{
		"raw_text":          payload.RawText,
		"street":            payload.Street,
		"hazard_type":       payload.HazardType,
		"source_tier":       "citizen",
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
	_, _ = writer.Write(server.withAmbulanceImpact(request, rawResult, engineArgs))
}

// withAmbulanceImpact adds the engine's read-only impact preview to a report that waits for the dispatcher,
// so the dispatcher sees what the closure would do to ambulances. Any preview failure leaves the result as is.
func (server *DashboardServer) withAmbulanceImpact(request *http.Request, rawResult []byte, engineArgs map[string]any) []byte {
	var result map[string]json.RawMessage
	if json.Unmarshal(rawResult, &result) != nil || string(result["permission_required"]) != "true" {
		return rawResult
	}
	rawPreview, err := server.engineCall(request.Context(), "impact_preview", engineArgs)
	if err != nil {
		log.Printf("[dashboard] impact preview failed: %v", err)
		return rawResult
	}
	var preview struct {
		Summary string `json:"summary_pl"`
	}
	if json.Unmarshal(rawPreview, &preview) != nil || preview.Summary == "" {
		return rawResult
	}
	result["ambulance_impact_pl"], _ = json.Marshal(preview.Summary)
	merged, err := json.Marshal(result)
	if err != nil {
		return rawResult
	}
	return merged
}

// handleAmbulanceCoverage serves the "Dojazd karetek" map layer: road edges bucketed by minutes from the
// nearest hospital under the current blockades. Compacted because the engine prints indented JSON (~2 MB).
func (server *DashboardServer) handleAmbulanceCoverage(writer http.ResponseWriter, request *http.Request) {
	rawResult, err := server.engineCall(request.Context(), "ambulance_coverage", map[string]any{})
	if err != nil {
		writeJSON(writer, http.StatusBadGateway, map[string]string{"error": err.Error()})
		return
	}
	var compact bytes.Buffer
	if err := json.Compact(&compact, rawResult); err != nil {
		writeJSON(writer, http.StatusBadGateway, map[string]string{"error": "engine returned invalid JSON"})
		return
	}
	writer.Header().Set("Content-Type", "application/json; charset=utf-8")
	writer.WriteHeader(http.StatusOK)
	_, _ = writer.Write(compact.Bytes())
}

func (server *DashboardServer) handlePhotoUpload(writer http.ResponseWriter, request *http.Request) {
	request.Body = http.MaxBytesReader(writer, request.Body, maxPhotoUploadSize+64*1024)
	if err := request.ParseMultipartForm(maxPhotoUploadSize); err != nil {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "invalid multipart upload: " + err.Error()})
		return
	}
	defer request.MultipartForm.RemoveAll()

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
