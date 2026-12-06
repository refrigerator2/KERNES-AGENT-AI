# Nawigator Kryzysowy — Offline Crisis Navigator (Warsaw)

> **B#L (BEST Hacking League) — JetBrains AI Track: Lokalni agenci: Modele Odporne na Kryzys**

**Nawigator Kryzysowy** is a **100% offline, GPS-free, internet-free AI navigation & crisis-routing agent** designed for blackouts, cyberattacks, and telecom outages. Built around a real local OpenStreetMap road & landmark graph of **Warsaw**, it runs directly inside **JetBrains IDE (Air)** via **ACP (`stdio`)** alongside a **live offline tactical map dashboard**.

---

## 1. The Problem & Idea

During a blackout or cyberattack, Google Maps, cell networks, and cloud AI vanish instantly. Roads are blocked by fires, fallen trees, or floods, and information arrives in chaotic, fragmented Polish messages (*"Na Marszałkowskiej przy Świętokrzyskiej runęło drzewo, nie da się przejechać!"*). People may not even know their exact street address or have working GPS.

**Nawigator Kryzysowy** solves this with **4 core offline capabilities**:

1. **Lost-User Localization (Text + Photo → Exact Spot, No Photo DB Needed)**
   * A lost user describes nearby surroundings (*"widzę kościół, Żabkę i przystanek tramwajowy"*) **or** uploads a photo of a street sign / storefront / landmark.
   * **Fast OCR (`rapidocr-onnxruntime`)** runs first (~200 ms, 0 VRAM); a lightweight local VLM (`qwen2.5vl:3b` / `gemma3:4b`) runs only as fallback if no text is detected.
   * A deterministic spatial triangulation tool queries the offline Warsaw **SQLite FTS5 + R-Tree** POI database to find intersections where those landmarks co-occur within ~120 m, then asks 1 short confirmation question.
2. **Dynamic Hazard Reporting, Persistent Blockades & Soft Danger Buffers**
   * Users or dispatchers report hazards naturally (*"Nie mogę tu przejść, na Świętokrzyskiej przy Nowym Świecie jest pożar!"*).
   * The agent normalizes Polish street declensions (*Marszałkowskiej → Marszałkowska*), checks for duplicates/conflicts, applies hazard-aware radius rules (e.g., fires hard-block roads within `100 m` for all mobility types; fallen trees block ambulances within `35 m` while allowing pedestrians), and saves blockades to SQLite so **no future route proposes that blocked road again**.
   * **Soft Danger Buffer (`1×..2×` hazard radius):** Around area hazards (`fire`, `gas_leak`, `explosion`, `downed_powerline`, `chemical`), non-blocked streets inside the outer `1×..2× radius_m` zone (e.g., `100–200 m` around a fire) receive a **`2.5×` risk cost penalty**, automatically steering routes away from smoke and crowds when a safer corridor exists without cutting off neighborhoods that have no other exit.
   * Closing a major arterial road on a single unverified report pauses for human confirmation via **ACP `session/request_permission`**.
3. **GPS-Free Landmark Turn-by-Turn Routing + Disjoint Backup Route (*Plan B*)**
   * Deterministic **Dijkstra** on the offline Warsaw road graph guarantees valid, real-world routes (the LLM **cannot** hallucinate roads).
   * Every turn is enriched with **real nearby OpenStreetMap landmarks** (tram/metro stops, pharmacies, churches, parks, shops) and exact meter distances:
     > *"Idź prosto 310 m ul. Świętokrzyską → skręć w LEWO (po prawej: [OSM POI #249: Aptekarz Warszawski])."*
   * **Disjoint Backup Route (*Plan B*):** Every `route` and `find_nearest` call runs a secondary Dijkstra pass penalizing primary edges by `3.0×` to compute a distinct fallback corridor (`backup_route`) in case a fire or flood spreads mid-journey (`null` if only a single corridor/bridge exists).
   * Also supports **`find_nearest(category)`** (closest truly reachable hospital, shelter, pharmacy, or police station around active blockades).
4. **Black Box Audit Trail, Auto-Backups & Live Offline Map**
   * Every tool call, blockade, and operator approval is recorded in a **SHA-256 hash-chained `audit_log`** (tamper-evident Black Box) with automatic SQLite snapshots before critical writes.
   * A **100% offline live dashboard** (zero external map tiles/CDNs) renders the Warsaw road network from local GeoJSON, highlighting blocked roads in **red**, unverified rumors in **yellow**, and the active detour route in **green** — mobile-friendly over a local Wi-Fi hotspot.

---

## 2. Dataset Documentation

> *Required by competition rules: documentation of all datasets used.*

* **Road Network Graph (`data/warsaw_graph.json` & `data/warsaw_roads.geojson`):**
  * **Source:** OpenStreetMap contributors, extracted via `osmnx` (`ox.graph_from_place("Warsaw, Poland", network_type="all")` — or a bounding box around central Warsaw for ultra-fast startup).
  * **Usage:** Offline deterministic Dijkstra routing, street-name geocoding, and offline tactical map rendering without external tile servers.
* **Points of Interest / Landmarks (`pois` table in `data/crisis.db`):**
  * **Source:** OpenStreetMap contributors, extracted via `osmnx.features_from_place("Warsaw, Poland", tags=...)` (amenities, shops, tram/metro/bus stops, parks, healthcare, churches, schools, bridges).
  * **Usage:** Fast offline spatial triangulation (`locate_by_clues`), GPS-free turn-by-turn landmark enrichment, and nearest-safe-point (`find_nearest`) routing.
* **Synthetic Crisis Reports (`data/demo_reports.json`):**
  * Curated realistic Polish crisis messages (with declensions, typos, duplicates, and conflicting reports) created specifically for testing and live demo verification.

---

## 3. System Architecture & Tech Stack

```text
JetBrains IDE (Air) ── stdio / ACP ──> agent/acp_agent.py (Python + Ollama)
                                              │
                              ┌───────────────┼───────────────┐
                              ▼               ▼               ▼
                      extract / LLM    engine/ (Rust)      data/crisis.db
                      (qwen2.5:7b)     (MCP / local RPC)   (SQLite WAL)
                      - Polish NLP     - locate_by_clues   - reports
                      - Tool loop      - geocode (fuzzy)   - blockades
                      - Citations      - route (petgraph)  - pois + FTS5 + R-Tree
                      - Permissions    - landmark_enrich   - audit_log (SHA-256)
                                       - conflict_check           ▲
                                       - OCR / VLM hook           │ (reads WAL)
                                                        dashboard/ (Go binary)
                                                        http://localhost:8080
                                                        (Offline Warsaw GeoJSON map)
```

### Key Stack Choices
* **Local LLM:** Ollama (`qwen2.5:7b` or `qwen3:8b` via `OLLAMA_HOST`; `qwen2.5:3b` laptop fallback).
* **ACP Core (Python — Misha):** `agent-client-protocol` (`stdio` JSON-RPC) + `~/.jetbrains/acp.json`.
* **Geo / Routing Engine (Rust — Tsimur):** Compiled Rust binary (`petgraph` for <2 ms Dijkstra, `rusqlite` with bundled FTS5 + R-Tree, `strsim` for Polish fuzzy matching, `sha2` for Black Box hash chain, `tesseract` / OCR + Ollama VLM fallback) exposed via **MCP over `stdio`** (or local JSON-RPC) so the Warsaw graph stays in memory.
* **One-Time Data Builder (`scripts/`):** Tiny `osmnx` Python script run once before offline mode to export `data/warsaw_graph.json`, `data/warsaw_roads.geojson`, and seed `data/crisis.db`.
* **Live Offline Dashboard (Go — Andrii):** Single static Go binary serving HTML + local GeoJSON canvas/Leaflet map (zero external CDNs/tiles), reading the shared SQLite WAL database.
* **Storage:** Single local SQLite database (`data/crisis.db`) in **WAL mode** — zero Docker/Postgres overhead, crash-safe during sudden power loss.

### JetBrains IDE Configuration (`~/.jetbrains/acp.json`)
```json
{
  "agent_servers": {
    "Nawigator Kryzysowy": {
      "command": "/abs/path/to/.venv/bin/python",
      "args": ["/abs/path/to/KERNES-AGENT-AI/agent/acp_agent.py"],
      "env": {
        "OLLAMA_HOST": "http://127.0.0.1:11434",
        "OLLAMA_MODEL": "qwen2.5:7b",
        "CRISIS_DB_PATH": "/abs/path/to/KERNES-AGENT-AI/data/crisis.db",
        "WARSAW_GRAPH_PATH": "/abs/path/to/KERNES-AGENT-AI/data/warsaw_graph.json"
      }
    }
  }
}
```

### Rust MCP Engine (`engine/target/release/crisis-engine`)
Built by **Tsimur**. Loads `data/warsaw_graph.json` once into `petgraph` memory (~25 ms startup) and speaks **MCP JSON-RPC 2.0 over `stdio`** (zero debug output on `stdout`; diagnostics on `stderr`).

* **Spawn as MCP `stdio` server (for Misha's `agent/acp_agent.py`):**
  ```json
  {
    "mcpServers": {
      "crisis-engine": {
        "command": "/abs/path/to/KERNES-AGENT-AI/engine/target/release/crisis-engine",
        "args": ["mcp"],
        "env": {
          "CRISIS_DATA_DIR": "/abs/path/to/KERNES-AGENT-AI/data",
          "CRISIS_DB_PATH": "/abs/path/to/KERNES-AGENT-AI/data/crisis.db",
          "WARSAW_GRAPH_PATH": "/abs/path/to/KERNES-AGENT-AI/data/warsaw_graph.json",
          "OLLAMA_HOST": "http://127.0.0.1:11434",
          "OLLAMA_VLM_MODEL": "qwen2.5vl:3b"
        }
      }
    }
  }
  ```
* **CLI smoke helpers:** `crisis-engine list-tools`, `crisis-engine call <tool> '<json>'`, `crisis-engine verify-blackbox`.
* **Exposed MCP Tools:** `geocode`, `locate_by_clues`, `analyze_photo`, `check_conflicts`, `add_blockade`, `clear_blockade`, `resolve_conflict`, `route`, `find_nearest`, `list_blockades`, `verify_blackbox`, `impact_preview`.
* **Ambulance access ("Dojazd karetek"):** one multi-source Dijkstra from every hospital (OSM POIs named "Szpital", outpatient clinics excluded) gives each road node its ambulance time at 700 m/min under the active blockades.
  * `impact_preview` takes the same arguments as `add_blockade`, places the hazard on exactly the same edges, and writes nothing (no report, backup or audit entry). It returns `summary_pl` plus counts of crossings that lose access, get ≥30 s slower or drop past the 8-minute EMS norm, and up to three worst places with `[OSM POI #id]` citations. The ACP agent calls it itself before `session/request_permission` for `add_blockade` and shows the summary in the permission window; it is not offered to the model.
  * `ambulance_coverage` (CLI only, `crisis-engine call ambulance_coverage '{}'`, ~1 MB) buckets every open drivable edge by whole minutes and lists edges that active blockades slowed down or cut off. The dashboard serves it at `GET /api/ambulance-coverage` for the "Dojazd karetek" map layer.
* **Route Enrichment Fields:** Both `route` and `find_nearest` return `avoided_blockades` (exact `[Blokada #id, Raport #ids]` citations), `soft_danger_buffer_active` (`bool`), `instructions_md` (with `[OSM POI #id: name]` citations), and `backup_route` (*Plan B* disjoint corridor summary), while storing full polyline coordinates in `routes_history` for the dashboard.
* **Run Engine & Data Builder Test Suites:**
  ```bash
  cargo test --manifest-path engine/Cargo.toml
  python3 -m unittest -v scripts/test_warsaw_engine.py
  ```

---

## 4. Shared SQLite Schema (`data/crisis.db`)

All components share one SQLite database configured with `PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;`:

* `reports(id, raw_text, source_tier, street_norm, cross_street_norm, hazard_type, severity, confidence, created_at)`
* `blockades(id, edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at)` — `status` ∈ `{'unverified', 'confirmed', 'conflict', 'cleared'}`
* `pois(id, osm_id, name, category, street, lat, lon)` + virtual tables `pois_fts` (FTS5) and `pois_rtree` (R-Tree)
* `routes_history(id, from_label, to_label, mode, coords_json, instructions_md, avoided_blockade_ids_json, created_at)`
* `audit_log(id, timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash)` — SHA-256 hash-chained Black Box

---

## 5. Team Task Division (3-Person Parallel Plan)

### Misha — Python ACP Agent Core & LLM Orchestration (`agent/`)
1. **Milestone 1 (Core ACP):** Set up `agent/acp_agent.py` using `agent-client-protocol` over `stdio` + verify it launches and chats inside **JetBrains IDE (Air)** via `~/.jetbrains/acp.json`.
2. **Milestone 2 (Tool Loop & Permissions):** Build the Ollama tool-calling loop (`OLLAMA_HOST` configurable) wiring up `locate_by_clues`, `geocode`, `add_blockade`, `check_conflicts`, `route`, and `find_nearest`. Implement **ACP `session/request_permission`** before closing major arterial roads or resolving conflicts.
3. **Milestone 3 (Polish NLP & Citations):** Tune system prompts so the agent normalizes Polish street names, refuses to guess when ambiguous, and cites exact `[Blokada #id / Raport #id / OSM POI #id]` on every response.

### Tsimur — Rust Geo/Routing Engine, Photo/OCR & Integration (`engine/` & `scripts/`)
1. **Milestone 1 (Offline Warsaw Data + Rust Scaffold):** Run `scripts/build_warsaw_data.py` once to export `data/warsaw_graph.json`, `data/warsaw_roads.geojson`, and seed SQLite `pois` + `pois_fts` + `pois_rtree`. Initialize the Rust crate (`engine/Cargo.toml`) with `rusqlite` (bundled FTS5 + R-Tree), `petgraph`, `strsim`, `sha2`, and `serde`.
2. **Milestone 2 (Fast Core Tools in Rust):** Implement and expose via MCP over `stdio` (keeping the Warsaw graph in memory):
   * `geocode(street, cross_street)` with Polish fuzzy matching (`strsim`).
   * `locate_by_clues(text_clues, landmark_types)` using SQLite FTS5 + R-Tree 120 m spatial co-occurrence.
   * `analyze_photo(image_path)` — fast local OCR (`tesseract` / `rapidocr`) first, Ollama VLM fallback only if no text found.
   * `route(from_node, to_node, mode)` (`petgraph` Dijkstra <2 ms avoiding active blockades + hazard radius) + `enrich_route_with_landmarks()` + `find_nearest(category)`.
3. **Milestone 3 (Resilience & Integration):** Implement the **SHA-256 hash-chained Black Box logger** (`audit_log`), automatic pre-write SQLite snapshots (`data/backups/`), and lead end-to-end testing in JetBrains Air.

### Andrii — Go Live Offline Tactical Map Dashboard (`dashboard/`)
1. **Milestone 1 (Zero-Internet Map):** Build a single Go binary serving `http://localhost:8080` (and LAN IP for local Wi-Fi hotspot phone demo) that renders `data/warsaw_roads.geojson` completely offline (no external map tiles or CDNs!).
2. **Milestone 2 (Live SQLite State Overlay):** Poll/SSE-stream from `data/crisis.db` (WAL mode) to draw:
   * **Red lines/zones:** Confirmed blockades (with hazard icon & report citations on click).
   * **Yellow markers:** Unverified rumors / active conflicts.
   * **Green line:** Latest calculated detour route + landmark pins.
3. **Milestone 3 (Black Box & Mobile Panel):** Add a live sidebar showing the **Black Box audit log** (with hash-chain verification badge) and a simple mobile-friendly view for reporting a hazard or uploading a photo over local Wi-Fi.

---

## 6. Target Repo Structure

```text
KERNES-AGENT-AI/
├── README.md                  # Project overview, dataset docs, team plan
├── AGENTS.md                  # Strict rules for coding agents & runtime AI
├── agent/                     # Misha: Python ACP server & Ollama tool loop
│   ├── acp_agent.py
│   └── prompts.py
├── engine/                    # Tsimur: Rust MCP server (petgraph, rusqlite, Black Box)
│   ├── Cargo.toml
│   └── src/
│       ├── main.rs            # MCP stdio / CLI entrypoint (loads graph once)
│       ├── db.rs              # Shared SQLite WAL + schema + SHA-256 Black Box
│       ├── polish.rs          # Polish declension folding + geo/bearing math
│       ├── locator.rs         # FTS5 + R-Tree spatial triangulation + photo OCR/VLM
│       └── router.rs          # In-memory Warsaw petgraph Dijkstra + landmarks
├── dashboard/                 # Andrii: Go offline tactical map & Black Box UI
│   ├── main.go
│   └── static/                # 100% local HTML/JS/CSS (NO external CDNs)
├── scripts/
│   ├── build_warsaw_data.py   # One-time OSM download & SQLite WAL builder for Warsaw
│   └── test_warsaw_engine.py  # Unit & end-to-end MCP stdio reliability test suite
└── data/                      # Git-ignored large artifacts + demo fixtures
    ├── demo_reports.json
    └── backups/
```

---

## 7. 5-Minute Final Demo Script

1. **Act 1 — Lost Without GPS (1 min):** Upload a photo of a Warsaw street/landmark (or describe surroundings) in JetBrains Air → `rapidocr` + R-Tree triangulates the exact intersection → operator confirms.
2. **Act 2 — Landmark Route + Live Map (1 min):** Ask for the safest route to the nearest hospital → Dijkstra computes a real route, enriches every turn with real Warsaw landmarks, and lights up **green** on the offline Go map.
3. **Act 3 — Dynamic Fire Blockade + ACP Permission (2 min):** Report a chaotic Polish fire message on the route → agent detects a major road closure, pauses via **ACP `session/request_permission`**, operator clicks **Approve** → road turns **red** on the map, route recalculates instantly, and Black Box hash chain updates live.
4. **Act 4 — Proof of Offline Autonomy (1 min):** Show Wi-Fi off, cite exact report/POI IDs, and show the Black Box audit log & auto-backup.
