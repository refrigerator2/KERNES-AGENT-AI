package main

import (
	"bufio"
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

func seedPOIs(t *testing.T, server *DashboardServer) {
	t.Helper()
	_, err := server.database.Exec(`
		INSERT INTO pois (osm_id, name, category, street, lat, lon) VALUES
		('node/1', 'Apteka Centrum', 'pharmacy', 'Marszałkowska', 52.231, 21.011),
		('node/2', 'Apteka Nocna', 'pharmacy', 'Nowy Świat', 52.233, 21.019),
		('node/3', 'Szpital Praski', 'hospital', 'Aleja Solidarności', 52.254, 21.035),
		('node/4', 'Metro Centrum', 'metro', 'Marszałkowska', 52.230, 21.010)`)
	if err != nil {
		t.Fatalf("seed pois: %v", err)
	}
}

func poiNames(t *testing.T, server *DashboardServer, query string) []string {
	t.Helper()
	rec := serve(server, http.MethodGet, "/api/pois"+query, nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("GET /api/pois%s: %d %s", query, rec.Code, rec.Body.String())
	}
	out := decodeJSON(t, rec)
	names := []string{}
	for _, poi := range out["pois"].([]any) {
		names = append(names, poi.(map[string]any)["name"].(string))
	}
	if int(out["count"].(float64)) != len(names) {
		t.Fatalf("count %v does not match %d pois", out["count"], len(names))
	}
	return names
}

func TestPOIsFilters(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	seedPOIs(t, server)

	cases := []struct {
		query string
		want  []string
	}{
		{"", []string{"Apteka Centrum", "Apteka Nocna", "Szpital Praski", "Metro Centrum"}},
		{"?category=pharmacy", []string{"Apteka Centrum", "Apteka Nocna"}},
		{"?q=Marsza%C5%82kowska", []string{"Apteka Centrum", "Metro Centrum"}}, // matches street too
		{"?q=Centrum&category=metro", []string{"Metro Centrum"}},
		{"?q=nic-takiego", []string{}},
		{"?limit=2", []string{"Apteka Centrum", "Apteka Nocna"}},
		{"?limit=0", []string{"Apteka Centrum", "Apteka Nocna", "Szpital Praski", "Metro Centrum"}},    // invalid → default
		{"?limit=9999", []string{"Apteka Centrum", "Apteka Nocna", "Szpital Praski", "Metro Centrum"}}, // over cap → default
		{"?limit=abc", []string{"Apteka Centrum", "Apteka Nocna", "Szpital Praski", "Metro Centrum"}},
	}
	for _, tc := range cases {
		got := poiNames(t, server, tc.query)
		if len(got) != len(tc.want) {
			t.Fatalf("%q: got %v, want %v", tc.query, got, tc.want)
		}
		for i := range got {
			if got[i] != tc.want[i] {
				t.Fatalf("%q: got %v, want %v", tc.query, got, tc.want)
			}
		}
	}
}

func TestPOIsDatabaseErrorReturns500(t *testing.T) {
	server, db, _ := setupTestDashboard(t)
	_ = db.Close()
	if rec := serve(server, http.MethodGet, "/api/pois", nil); rec.Code != http.StatusInternalServerError {
		t.Fatalf("expected 500, got %d", rec.Code)
	}
	if rec := serve(server, http.MethodGet, "/api/state", nil); rec.Code != http.StatusInternalServerError {
		t.Fatalf("expected 500 from /api/state, got %d", rec.Code)
	}
}

func TestStateHidesClearedUnlessRequested(t *testing.T) {
	server, db, _ := setupTestDashboard(t)
	_, err := db.Exec(`
		INSERT INTO blockades (edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at)
		VALUES ('["e1"]', 'Tamka', 'flood', 45, 0, 1, 'cleared', '[1]', 1, '2026-12-06T00:00:00Z'),
		       ('not json', 'Mokotowska', 'downed_powerline', 65, 1, 1, 'conflict', '', 1, '2026-12-06T00:01:00Z');
		INSERT INTO reports (raw_text, source_tier, street_norm, cross_street_norm, hazard_type, severity, confidence, created_at)
		VALUES ('Woda na Tamce', 'citizen', 'Tamka', NULL, 'flood', 'vehicle_blocked', 0.65, '2026-12-06T00:00:00Z')`)
	if err != nil {
		t.Fatalf("seed: %v", err)
	}

	state, err := server.loadDashboardState(t.Context(), false)
	if err != nil {
		t.Fatal(err)
	}
	if len(state.Blockades) != 1 || state.Blockades[0].StreetName != "Mokotowska" {
		t.Fatalf("cleared blockade must be hidden, got %+v", state.Blockades)
	}
	// Malformed JSON columns degrade to empty lists instead of breaking the whole dashboard.
	blk := state.Blockades[0]
	if blk.Color != "yellow" || blk.EdgeIDs == nil || len(blk.EdgeIDs) != 0 || blk.ReportIDs == nil {
		t.Fatalf("unexpected conflict blockade: %+v", blk)
	}
	if !blk.BlocksFoot || !blk.BlocksVehicle {
		t.Fatalf("integer flags not mapped to bools: %+v", blk)
	}
	if len(state.Reports) != 1 || state.Reports[0].CrossStreetNorm != "" {
		t.Fatalf("NULL cross street must become empty string, got %+v", state.Reports)
	}
	if state.LatestRoute != nil || state.RoutesHistory == nil {
		t.Fatalf("no routes: latest must be nil and history an empty list, got %+v / %v", state.LatestRoute, state.RoutesHistory)
	}

	all, err := server.loadDashboardState(t.Context(), true)
	if err != nil {
		t.Fatal(err)
	}
	if len(all.Blockades) != 2 || all.Blockades[1].Color != "gray" {
		t.Fatalf("include_cleared must return the gray cleared blockade, got %+v", all.Blockades)
	}
	rec := serve(server, http.MethodGet, "/api/state?include_cleared=1", nil)
	if blockades := decodeJSON(t, rec)["blockades"].([]any); len(blockades) != 2 {
		t.Fatalf("query param include_cleared=1 ignored, got %d blockades", len(blockades))
	}
}

func TestBlockadeColor(t *testing.T) {
	for status, want := range map[string]string{
		"confirmed": "red", "unverified": "yellow", "conflict": "yellow", "cleared": "gray", "": "gray",
	} {
		if got := blockadeColor(status); got != want {
			t.Fatalf("blockadeColor(%q) = %q, want %q", status, got, want)
		}
	}
}

func TestStateFingerprintChangesOnEveryKindOfWrite(t *testing.T) {
	server, db, _ := setupTestDashboard(t)
	ctx := t.Context()
	previous, err := server.stateFingerprint(ctx)
	if err != nil {
		t.Fatal(err)
	}
	writes := []string{
		`INSERT INTO reports (raw_text, source_tier, street_norm, hazard_type, severity, confidence, created_at)
		 VALUES ('x', 'citizen', 'Tamka', 'flood', 'vehicle_blocked', 0.6, '2026-12-06T00:00:00Z')`,
		`INSERT INTO blockades (edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at)
		 VALUES ('[]', 'Tamka', 'flood', 45, 0, 1, 'unverified', '[1]', 1, '2026-12-06T00:00:00Z')`,
		`UPDATE blockades SET status = 'confirmed', updated_at = '2026-12-06T00:05:00Z'`,
		`INSERT INTO routes_history (from_label, to_label, mode, coords_json, instructions_md, created_at)
		 VALUES ('A', 'B', 'foot', '[]', '', '2026-12-06T00:06:00Z')`,
		`INSERT INTO audit_log (timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash)
		 VALUES ('t', 'agent', 'route', '{}', 'ok', 'p', 'h')`,
	}
	for _, statement := range writes {
		if _, err := db.Exec(statement); err != nil {
			t.Fatalf("%s: %v", statement, err)
		}
		current, err := server.stateFingerprint(ctx)
		if err != nil {
			t.Fatal(err)
		}
		if current == previous {
			t.Fatalf("fingerprint did not change after: %s", statement)
		}
		previous = current
	}
}

func TestBlackBoxDetectsBrokenLink(t *testing.T) {
	server, db, _ := setupTestDashboard(t)
	genesis := "0000000000000000000000000000000000000000000000000000000000000000"
	hash1 := computeAuditHash(genesis, "t1", "a", "{}", "r")
	// Entry 2 has a self-consistent hash but points at a wrong predecessor (a deleted row in between).
	hash2 := computeAuditHash("deadbeef", "t2", "a", "{}", "r")
	if _, err := db.Exec(`INSERT INTO audit_log (timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash)
		VALUES ('t1','agent','a','{}','r',?,?), ('t2','agent','a','{}','r','deadbeef',?)`, genesis, hash1, hash2); err != nil {
		t.Fatal(err)
	}
	status, err := server.verifyBlackBoxChain(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	if status.Valid || status.BrokenID == nil || *status.BrokenID != 2 || status.HeadHash != hash1 {
		t.Fatalf("expected break at #2 with head at #1, got %+v", status)
	}
}

func TestComputeAuditHashMatchesRustEngine(t *testing.T) {
	// Same inputs as engine/src/db.rs compute_audit_hash: SHA256 of the plain concatenation.
	got := computeAuditHash("", "", "", "", "")
	if got != "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855" {
		t.Fatalf("empty-input hash = %s", got)
	}
	if computeAuditHash("a", "b", "", "", "") != computeAuditHash("", "ab", "", "", "") {
		t.Fatalf("hash must be over the plain concatenation, as in the Rust engine")
	}
}

func TestSSEPushesNewStateAfterDatabaseWrite(t *testing.T) {
	server, db, _ := setupTestDashboard(t)
	ts := httptest.NewServer(server.routes())
	defer ts.Close()

	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	request, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/api/events", nil)
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	if ct := response.Header.Get("Content-Type"); ct != "text/event-stream" {
		t.Fatalf("Content-Type = %q", ct)
	}

	frames := make(chan string, 4)
	go func() {
		scanner := bufio.NewScanner(response.Body)
		scanner.Buffer(make([]byte, 0, 64*1024), 1<<20)
		for scanner.Scan() {
			if line := scanner.Text(); strings.HasPrefix(line, "data: ") {
				frames <- line
			}
		}
		close(frames)
	}()

	if first := <-frames; strings.Contains(first, "Marszałkowska") {
		t.Fatalf("initial frame already has the blockade: %s", first)
	}
	// Another process (the Rust engine) writes a blockade; the open dashboard must receive it without reloading.
	if _, err := db.Exec(`INSERT INTO blockades (edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at)
		VALUES ('[]', 'Marszałkowska', 'fire', 100, 1, 1, 'confirmed', '[1]', 1, '2026-12-06T00:00:00Z')`); err != nil {
		t.Fatal(err)
	}
	select {
	case frame, ok := <-frames:
		if !ok || !strings.Contains(frame, "Marszałkowska") {
			t.Fatalf("expected pushed state with the new blockade, got %q (open=%v)", frame, ok)
		}
	case <-ctx.Done():
		t.Fatal("no SSE update within 5s of the database write")
	}
}
