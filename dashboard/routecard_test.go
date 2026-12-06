package main

import (
	"net/http"
	"strings"
	"testing"
)

func TestRouteSteps(t *testing.T) {
	md := "1. Idź prosto **310 m** w **Świętokrzyska** (po prawej: [OSM POI #249: Aptekarz])\n\n12. Skręć w LEWO **40 m** w **Nowy Świat**\n"
	got := routeSteps(md)
	want := []string{
		"Idź prosto 310 m w Świętokrzyska (po prawej: [OSM POI #249: Aptekarz])",
		"Skręć w LEWO 40 m w Nowy Świat",
	}
	if len(got) != len(want) || got[0] != want[0] || got[1] != want[1] {
		t.Fatalf("routeSteps:\n got  %q\n want %q", got, want)
	}
	if steps := routeSteps(""); len(steps) != 0 {
		t.Fatalf("empty instructions must give no steps, got %q", steps)
	}
}

func TestRouteCardPrintPage(t *testing.T) {
	server, db, _ := setupTestDashboard(t)

	if rec := serve(server, http.MethodGet, "/route/latest/print", nil); rec.Code != http.StatusNotFound {
		t.Fatalf("no routes yet: expected 404, got %d", rec.Code)
	}
	for _, bad := range []string{"abc", "0", "-3"} {
		if rec := serve(server, http.MethodGet, "/route/"+bad+"/print", nil); rec.Code != http.StatusBadRequest {
			t.Fatalf("id %q: expected 400, got %d", bad, rec.Code)
		}
	}

	_, err := db.Exec(`
		INSERT INTO routes_history (from_label, to_label, mode, coords_json, instructions_md, avoided_blockade_ids_json, created_at) VALUES
		('Rondo ONZ', 'Szpital <b>', 'ambulance', '[]', '1. Jedź prosto **200 m** w **Marszałkowska**', '[7]', '2026-12-06T08:00:00Z'),
		('Plac Zbawiciela', 'Metro Centrum', 'foot', '[]', '1. Idź prosto **90 m** w **Mokotowska**', '[]', '2026-12-06T08:05:00Z');
		INSERT INTO blockades (edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at)
		VALUES ('[]', 'Świętokrzyska', 'fire', 100, 1, 1, 'confirmed', '[3]', 2, '2026-12-06T07:59:00Z');`)
	if err != nil {
		t.Fatal(err)
	}

	rec := serve(server, http.MethodGet, "/route/1/print", nil)
	page := rec.Body.String()
	if rec.Code != http.StatusOK || !strings.HasPrefix(rec.Header().Get("Content-Type"), "text/html") {
		t.Fatalf("expected HTML page, got %d %q", rec.Code, rec.Header().Get("Content-Type"))
	}
	for _, want := range []string{
		"Karta trasy #1", "karetka", "Jedź prosto 200 m w Marszałkowska",
		"[Blokada #7]",                         // avoided blockade citation
		"Świętokrzyska — fire", "[Blokada #1]", // active hazard at print time
		"Szpital &lt;b&gt;", // labels from the DB are escaped
	} {
		if !strings.Contains(page, want) {
			t.Fatalf("route card missing %q:\n%s", want, page)
		}
	}
	if externalLoad.MatchString(page) {
		t.Fatalf("route card must not load external resources")
	}

	latest := serve(server, http.MethodGet, "/route/latest/print", nil).Body.String()
	if !strings.Contains(latest, "Karta trasy #2") || !strings.Contains(latest, "pieszo") || strings.Contains(latest, "omija blokady") {
		t.Fatalf("latest must be route #2 without avoided blockades:\n%s", latest)
	}
	if rec := serve(server, http.MethodGet, "/route/99/print", nil); rec.Code != http.StatusNotFound {
		t.Fatalf("unknown route: expected 404, got %d", rec.Code)
	}
}

func TestModeLabel(t *testing.T) {
	for mode, want := range map[string]string{"foot": "pieszo", "vehicle": "samochód", "ambulance": "karetka", "bike": "bike"} {
		if got := modeLabel(mode); got != want {
			t.Fatalf("modeLabel(%q) = %q, want %q", mode, got, want)
		}
	}
}
