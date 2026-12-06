package main

import (
	"html/template"
	"net/http"
	"regexp"
	"strconv"
	"strings"
)

// routeCardTemplate is a self-contained printable page (no external CSS/JS) for when screens and batteries die.
var routeCardTemplate = template.Must(template.New("card").Parse(`<!DOCTYPE html>
<html lang="pl">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Karta trasy #{{.Route.ID}} — Nawigator Kryzysowy</title>
<style>
  body { font: 18px/1.5 system-ui, sans-serif; color: #000; background: #fff; max-width: 760px; margin: 24px auto; padding: 0 16px; }
  h1 { font-size: 26px; margin: 0 0 4px; }
  .meta { color: #333; font-size: 15px; margin-bottom: 16px; }
  .box { border: 2px solid #000; padding: 10px 14px; margin: 14px 0; }
  .warn { border-color: #b00; }
  ol li { margin: 8px 0; }
  .cite { font-family: ui-monospace, monospace; font-size: 14px; }
  button { font-size: 18px; padding: 8px 16px; }
  @media print { button { display: none; } body { margin: 0; } }
</style>
</head>
<body>
<button type="button" onclick="window.print()">🖨 Drukuj</button>
<h1>{{.Route.FromLabel}} → {{.Route.ToLabel}}</h1>
<div class="meta">Karta trasy #{{.Route.ID}} · {{.ModeLabel}} · wyznaczono {{.Route.CreatedAt}} · tryb offline (OSM + Dijkstra)</div>

{{if .Route.AvoidedBlockadeIDs}}<div class="box warn"><strong>Trasa omija blokady:</strong>
  <span class="cite">{{range $i, $id := .Route.AvoidedBlockadeIDs}}{{if $i}}, {{end}}[Blokada #{{$id}}]{{end}}</span></div>{{end}}

<ol>
{{range .Steps}}  <li>{{.}}</li>
{{else}}  <li>Brak zapisanych wskazówek dla tej trasy.</li>
{{end}}</ol>

{{if .Blockades}}<div class="box warn"><strong>Aktywne zagrożenia w chwili wydruku:</strong>
<ul>{{range .Blockades}}<li>{{.StreetName}} — {{.HazardType}} ({{.Status}}, promień {{printf "%.0f" .RadiusM}} m) <span class="cite">[Blokada #{{.ID}}]</span></li>{{end}}</ul></div>{{end}}

<div class="meta">Odległości i punkty orientacyjne pochodzą z lokalnej bazy OpenStreetMap; numery w nawiasach pozwalają je sprawdzić w Czarnej Skrzynce.</div>
</body>
</html>
`))

var stepNumberPrefix = regexp.MustCompile(`^\s*\d+\.\s*`)

// routeSteps turns the engine's instructions_md ("1. Idź prosto **310 m** w **Świętokrzyska**") into plain list items.
func routeSteps(instructionsMD string) []string {
	steps := []string{}
	for _, line := range strings.Split(instructionsMD, "\n") {
		line = strings.ReplaceAll(stepNumberPrefix.ReplaceAllString(line, ""), "**", "")
		if line = strings.TrimSpace(line); line != "" {
			steps = append(steps, line)
		}
	}
	return steps
}

func modeLabel(mode string) string {
	switch mode {
	case "foot":
		return "pieszo"
	case "vehicle":
		return "samochód"
	case "ambulance":
		return "karetka"
	default:
		return mode
	}
}

// handleRouteCard serves /route/{id}/print, where id is a routes_history id or "latest".
func (server *DashboardServer) handleRouteCard(writer http.ResponseWriter, request *http.Request) {
	rawID := request.PathValue("id")
	query, args := routeColumns+` ORDER BY id DESC LIMIT 1`, []any{}
	if rawID != "latest" {
		id, err := strconv.ParseInt(rawID, 10, 64)
		if err != nil || id <= 0 {
			http.Error(writer, "Nieprawidłowy numer trasy.", http.StatusBadRequest)
			return
		}
		query, args = routeColumns+` WHERE id = ?`, []any{id}
	}
	routes, err := server.queryRoutes(request.Context(), query, args...)
	if err != nil {
		http.Error(writer, err.Error(), http.StatusInternalServerError)
		return
	}
	if len(routes) == 0 {
		http.Error(writer, "Nie znaleziono trasy. Najpierw wyznacz trasę.", http.StatusNotFound)
		return
	}
	blockades, err := server.queryBlockades(request.Context(), false)
	if err != nil {
		http.Error(writer, err.Error(), http.StatusInternalServerError)
		return
	}
	writer.Header().Set("Content-Type", "text/html; charset=utf-8")
	_ = routeCardTemplate.Execute(writer, map[string]any{
		"Route":     routes[0],
		"ModeLabel": modeLabel(routes[0].Mode),
		"Steps":     routeSteps(routes[0].InstructionsMD),
		"Blockades": blockades,
	})
}
