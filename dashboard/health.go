package main

import (
	"context"
	"encoding/json"
	"net/http"
	"time"
)

type ollamaStatus struct {
	Reachable bool   `json:"reachable"`
	Model     string `json:"model"`
	ModelOK   bool   `json:"model_ok"`
}

// checkOllama asks the local Ollama server which models are pulled. Only OLLAMA_HOST is contacted.
func (server *DashboardServer) checkOllama(ctx context.Context) ollamaStatus {
	status := ollamaStatus{Model: server.config.OllamaModel}
	checkCtx, cancel := context.WithTimeout(ctx, 1500*time.Millisecond)
	defer cancel()
	request, err := http.NewRequestWithContext(checkCtx, http.MethodGet, server.config.OllamaHost+"/api/tags", nil)
	if err != nil {
		return status
	}
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		return status
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return status
	}
	status.Reachable = true
	var tags struct {
		Models []struct {
			Name string `json:"name"`
		} `json:"models"`
	}
	if err := json.NewDecoder(response.Body).Decode(&tags); err != nil {
		return status
	}
	for _, model := range tags.Models {
		if model.Name == status.Model || model.Name == status.Model+":latest" {
			status.ModelOK = true
			break
		}
	}
	return status
}
