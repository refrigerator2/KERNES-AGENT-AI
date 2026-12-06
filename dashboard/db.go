package main

import (
	"database/sql"
	"fmt"
	"net/url"

	_ "modernc.org/sqlite"
)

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
