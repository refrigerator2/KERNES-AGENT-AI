package main

import (
	"errors"
	"log"
	"net/http"
	"time"
)

const (
	maxReportBodyBytes = 64 * 1024
	maxPhotoUploadSize = 10 * 1024 * 1024
	engineCallTimeout  = 45 * time.Second
)

func main() {
	config := loadConfigFromEnv()
	database, err := openCrisisSQLite(config.DatabasePath)
	if err != nil {
		log.Fatalf("failed to open crisis database: %v", err)
	}
	defer database.Close()

	server := newDashboardServer(config, database)
	defer server.agent.close()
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
