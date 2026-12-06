# Nawigator Kryzysowy — Frontend Design Handoff

> **Status:** Approved Final Design (V4 Islands Dark primary + V3 PyCharm Light toggle)
> **Rule Reminder:** 100% offline, **ZERO external CDNs / external map tiles / external fonts**. Bundle `tokens.css` and local OSM GeoJSON (`data/warsaw_roads.geojson`) directly from the Go binary (`dashboard/static/`).

---

## 1. Live Figma Links & Prototypes

- **Primary Dark Theme (`V4 · Tactical IDE Precision / JB-02 Islands Dark`, 21 screens):**
  - Canvas: https://www.figma.com/design/Ndp7ycCmVyTcsjMvSBbrX5/Nawigator-Kryzysowy?node-id=40-1343
  - Prototype (Laptop): https://www.figma.com/proto/Ndp7ycCmVyTcsjMvSBbrX5/Nawigator-Kryzysowy?node-id=40-1349&page-id=0%3A1
  - Prototype (iPhone 18 Pro): https://www.figma.com/proto/Ndp7ycCmVyTcsjMvSBbrX5/Nawigator-Kryzysowy?node-id=40-2183&page-id=0%3A1
  - Prototype (Google Pixel 11 Pro): https://www.figma.com/proto/Ndp7ycCmVyTcsjMvSBbrX5/Nawigator-Kryzysowy?node-id=42-1837&page-id=0%3A1
- **Light Theme (`V3 · JetBrains AI Glow / JB-04 PyCharm Emerald Light`, 21 screens):**
  - Canvas: https://www.figma.com/design/Ndp7ycCmVyTcsjMvSBbrX5/Nawigator-Kryzysowy?node-id=39-1343
  - Prototype (Laptop): https://www.figma.com/proto/Ndp7ycCmVyTcsjMvSBbrX5/Nawigator-Kryzysowy?node-id=39-1349&page-id=0%3A1
  - Prototype (iPhone 18 Pro): https://www.figma.com/proto/Ndp7ycCmVyTcsjMvSBbrX5/Nawigator-Kryzysowy?node-id=39-2128&page-id=0%3A1
  - Prototype (Google Pixel 11 Pro): https://www.figma.com/proto/Ndp7ycCmVyTcsjMvSBbrX5/Nawigator-Kryzysowy?node-id=43-1796&page-id=0%3A1
- **Offline Visual Previews:**
  - `design/previews/v4-islands-dark.png`
  - `design/previews/v3-pycharm-light.png`

---

## 2. Visual Language (Apple Maps Lightness × JetBrains DNA)

1. **CSS Tokens:** Import `design/tokens.css` directly into `dashboard/static/`. Switch themes by toggling `data-theme="dark"` (default) / `data-theme="light"` on `<html>`.
2. **Typography:**
   - **UI Headings & Body:** `Inter` (fallback: system-ui).
   - **Telemetry / Distances / IDs / Shortcuts / SHA-256:** `JetBrains Mono` (`.nk-mono`) — e.g., `16 min · 1.3 km`, `250m`, `BLOCKADE #12`, `PLAN_B +3m`, `⌘K`, `sha256: 9f4a…c81e`.
3. **Layout Shell:**
   - **Desktop (`>= 960px`):** Full-bleed neutral offline OSM map + floating left glass sidebar (`400px` wide, inset `18px`, `backdrop-filter: blur(24px)`) + floating top-center **`⌘K` Command Bar** (with 1.5px AI gradient border) + top-right **`OFFLINE · OSM · SHA-256 ✓`** status pill + stacked right map controls (Layers / Locate) + bottom `JetBrains Mono` telemetry bar (`[OFFLINE] ENGINE: petgraph <2ms · DB: SQLite WAL · BLACKBOX: … ✓`).
   - **Mobile (`< 960px`, iPhone & Pixel):** Full-bleed map + top-left floating `OSM · LOCAL · WAL` pill + frosted bottom sheet with top grabber handle (collapsed summary → expanded step list / blockade detail / OCR / Wi-Fi report).
4. **Map Route & Hazard Styling:**
   - **Pedestrian Route (`Pieszo`) — Apple Maps Dotted Line:** Render as evenly spaced circles (`8–11px` diameter, `12–16px` center-to-center) filled with `--nk-route` and `2px` `--nk-dot-casing` stroke, plus a subtle wide glow underneath (`opacity: 0.22`).
   - **Vehicle / Ambulance Route (`Samochód`) — Solid Line:** Continuous `--nk-plan-b` line (`8–10px`) with crisp white outer casing (`12–14px`) so walking vs driving is unmistakable at a glance.
   - **Plan B (Disjoint Backup Corridor):** Dashed line (`stroke-dasharray: 8 7`) in `--nk-plan-b` with `PLAN_B +3m` mono tag.
   - **Confirmed Blockade + Soft Danger Buffer (`1×..2×`):** Dashed `--nk-danger` segment + translucent outer risk circle (`12%–19%` fill, dashed border) + `POŻAR · 100m` pill.
   - **Unverified / Conflict Rumor:** Amber `--nk-warning` pill (`▲ UNVERIFIED`).

---

## 3. Complete Screen & Feature Checklist (Polish UI)

| # | View / Tab | Core Elements to Wire to Backend (`crisis.db` WAL / API) |
| :--- | :--- | :--- |
| 01 | **Trasa piesza + Plan B** | Hero route card (`16 min · 1.3 km · PIESZO`), `Idź →` CTA, `Plan B` corridor toggle, active fire detour alert (`Blokada #12 · Raport #41`), numbered `01–04` turn-by-turn steps with `[OSM POI #id]` and meter badges |
| 02 | **Zgłoszenia + ACP Gate** | Pending `ACP · session/request_permission` approval card (`Zatwierdź ✓` / `Odrzuć`), list of confirmed blockades & unverified conflicts |
| 03 | **Lokalizacja bez GPS (Foto OCR)** | Photo upload / text clues → RapidOCR latency (`190ms`) + R-Tree `120m` radius circle on map + 1-question candidate confirmation (`Tak, jestem tutaj → Wyznacz trasę`) |
| 04 | **Black Box (SHA-256)** | `VERIFY_BLACKBOX: PASS` banner, latest SQLite WAL backup path (`data/backups/`), chronological `audit_log` with truncated SHA-256 hashes |
| 05 | **Command Bar (`⌘K`)** | Keyboard shortcut `Cmd/Ctrl+K` modal with `find_nearest(category)` quick results (`SZPITAL`, `SCHRON`, `APTEKA`, `POLICJA`) avoiding active blockades |
| 06–07 | **Scenariusz objazdu** | Live state transitions: `Trasa wyznaczona` (original) → `Wymaga przeliczenia` (stale greyed route when new blockade intersects) → `Trasa przeliczona` (new detour) |
| 08 | **Warstwy mapy** | Layer filter toggles: Confirmed blockades, Soft Danger Buffer, Plan B, Unverified rumors (hide/show), Shelters & Hospitals |
| 09 | **Tryb trasy (Pieszo / Samochód)** | Mode toggle switching dotted pedestrian route (`Pieszo •••`) ↔ solid vehicle/ambulance route (`Samochód ━━`) |
| 10 | **Zapisane + Mapa offline** | Saved favorite places + local offline data status (`warsaw_graph.json + crisis.db WAL`, node/POI counts, zero CDN badge) |
| M5 | **Mobile: Zgłoś zagrożenie (Wi-Fi)** | Quick mobile form over local Wi-Fi hotspot: Polish text report + hazard type chips (`Pożar`, `Drzewo`, `Powódź`, `Prąd`) + photo upload button |
