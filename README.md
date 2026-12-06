# Nawigator Kryzysowy — Offline Crisis Navigator (Warsaw)

> **B#L (BEST Hacking League) — JetBrains AI Track: *Lokalni agenci: Modele Odporne na Kryzys***

**Nawigator Kryzysowy** is a **100% offline, GPS-free, internet-free AI navigation & crisis-routing agent** built for blackouts, cyberattacks, and telecom/GPS jamming. Powered by a local OpenStreetMap road & landmark graph of **Warsaw**, it runs inside **JetBrains IDE (Air)** via **ACP (`stdio`)** alongside a **zero-CDN offline tactical map dashboard** with live ambulance response-time analysis, offline voice transcription, photo localization, and a tamper-evident SHA-256 Black Box.

![Live Offline Dashboard — Warsaw](screenshots/01_live_dashboard_warsaw.png)

---

## 1. Problem & Solution

During a blackout, cyberattack, or electronic-warfare GPS jam, cloud maps, cell networks, and cloud LLMs disappear instantly. Roads are blocked by fires, fallen trees, or floods, and reports arrive as chaotic, fragmented Polish messages (*"Na Marszałkowskiej przy Świętokrzyskiej pożar, nie da się przejść!"*). People often do not know their exact street address and have no GPS blue dot.

**Nawigator Kryzysowy** solves this completely offline with **5 core capabilities**:

1. **GPS-Free Lost-User Localization (Text + Photo + Voice → Exact Intersection)**
   * **Text clues:** Describe two nearby landmarks (*"Widzę Rotundę i wejście do metra Centrum"*) → deterministic **SQLite FTS5 + R-Tree** spatial triangulation finds the exact intersection within ~150 m and asks one calm confirmation question when multiple candidates match.
   * **Photo localization (`analyze_photo`):** Runs fast CPU **Tesseract OCR** (`data/tessdata/pol.traineddata`, ~300 ms, 0 VRAM) with word-confidence filtering (`>= 70%`) and road-sign destination filtering first; falls back to a local VLM (`qwen2.5vl:3b` via Ollama) with a 3-step anti-hallucination verification pipeline only when OCR yields no grounded match.
   * **Offline voice input (`agent/voice.py`):** Local **Whisper (`faster-whisper`)** transcribes Polish/English voice recordings from the dashboard microphone or ACP audio blocks with zero cloud calls.
2. **Dynamic Hazard Reporting, Persistent Blockades & Soft Danger Buffers**
   * Normalizes Polish street declensions (*Marszałkowskiej → Marszałkowska*, *Świętokrzyskiej → Świętokrzyska*), checks duplicates/conflicts (`check_conflicts`), and saves blockades in SQLite WAL so no future route crosses a blocked road.
   * **Soft Danger Buffer (`1×..2×` hazard radius):** Area hazards (`fire`, `gas_leak`, `explosion`, `downed_powerline`, `chemical`) apply a **`2.5×` cost penalty** to nearby open edges, automatically steering routes away from smoke/danger without isolating neighborhoods.
   * **Human-in-the-Loop Operator Control (`ACP session/request_permission`):** Every write (`add_blockade`, `clear_blockade`, `resolve_conflict`) pauses for explicit operator approval in JetBrains Air or the dashboard, showing a live **Ambulance Impact Preview (`impact_preview`)** before committing.
3. **Deterministic Landmark Routing + Disjoint *Plan B* (Rust `< 2 ms`)**
   * In-memory **`petgraph` Dijkstra** on the real Warsaw road network guarantees the LLM **cannot hallucinate streets or distances** (enforced by both a routing tool guard and a citation-without-tool guard in `agent/acp_agent.py`).
   * Every step cites real nearby OpenStreetMap landmarks verbatim (`[OSM POI #id: name]`), plus an automatic disjoint **Plan B** (`backup_route`, computed by penalizing primary edges `3.0×`) and **`find_nearest(category)`** (hospital, pharmacy, shelter, police, fire station, metro).
4. **Ambulance Access Analysis (*Dojazd karetek*)**
   * Multi-source Dijkstra from all **11 Warsaw hospitals** computes real-time ambulance response times (`700 m/min`) across every drivable street, highlighting delayed and cut-off areas on the map (`GET /api/ambulance-coverage`) and previewing exact EMS impact before any blockade is approved (`impact_preview`).
5. **SHA-256 Black Box, Auto-Backups & Zero-CDN Offline Map**
   * Every state-changing action appends to `audit_log` with `entry_hash = SHA256(prev_hash || timestamp || action || params_json || result_summary)`, verified independently by both Rust (`verify_blackbox`) and Go (`GET /api/blackbox/export`).
   * Automatic timestamped SQLite backups (`data/backups/`) run before critical writes, plus one-click consistent `VACUUM INTO` DB export (`GET /api/backup/db`).
   * Pure **HTML5 Canvas** offline map served by a single Go binary (zero external tiles, zero external CDNs, locally bundled `InterVariable.woff2`, Light/Dark themes, mobile-friendly over a local Wi-Fi hotspot).

---

## 2. Dataset Documentation

> *Required by competition rules: documentation of all datasets used.*

* **Warsaw Road Network (`data/warsaw_graph.json` & `data/warsaw_roads.geojson`):**
  * **Source:** © OpenStreetMap contributors (ODbL), exported once before offline operation via `scripts/build_warsaw_data.py` (`osmnx`, central Warsaw bounding box `52.180–52.285 N, 20.920–21.100 E`).
  * **Scale:** **16,584 road nodes**, **34,640 directed edges**, **17,320 rendered road features**, **490 named streets**.
  * **Usage:** In-memory deterministic Dijkstra routing, Polish fuzzy street geocoding, ambulance coverage modeling, and 100% offline Canvas map rendering.
* **Warsaw Points of Interest (`pois`, `pois_fts`, `pois_rtree` in `data/crisis.db`):**
  * **Source:** © OpenStreetMap contributors (ODbL), extracted via `scripts/build_warsaw_data.py`.
  * **Scale:** **3,460 indexed POIs** (including **11 hospitals**, pharmacies, metro/tram/bus stops, shelters, churches, schools, parks, shops, and landmarks).
  * **Usage:** Sub-millisecond FTS5 text search + R-Tree proximity lookups for `locate_by_clues`, `analyze_photo`, landmark turn-by-turn enrichment, and `find_nearest`.
* **Curated Polish Crisis Reports (`data/demo_reports.json`):**
  * **Scale:** **8 realistic Polish crisis scenarios** (declensions, typos, duplicates, and conflicting reports) for automated testing and one-click live demo replay.
* **Offline Models & OCR Data:**
  * Local Ollama models (`qwen3:8b` / `qwen2.5:7b` for chat & tool calling; `qwen2.5vl:3b` for VLM photo fallback), local Tesseract Polish/English traineddata (`data/tessdata/`), and local `faster-whisper` small model (`data/whisper/`).

---

## 3. Quickstart & Verification

### Prerequisites
* **Rust** (`cargo`), **Go** (1.22+), **Python 3.12+**, **Tesseract OCR**, and **Ollama** running locally (or on a LAN/Tailscale GPU host).

### 1. Build the Offline Data & Rust Engine
```bash
# Optional (only needed once if data/warsaw_graph.json & data/crisis.db are not present):
python3 scripts/build_warsaw_data.py

# Build the release Rust MCP/routing engine:
cargo build --release --manifest-path engine/Cargo.toml
```

### 2. Install Python ACP Agent Dependencies
```bash
python3 -m venv agent/.venv
agent/.venv/bin/pip install -r agent/requirements.txt
```

### 3. Configure JetBrains IDE (Air) — `~/.jetbrains/acp.json`
Use `scripts/setup_jetbrains.py` or copy [agent/acp.example.json](agent/acp.example.json) to `~/.jetbrains/acp.json`:
```json
{
  "agent_servers": {
    "Nawigator Kryzysowy": {
      "command": "/abs/path/to/KERNES-AGENT-AI/agent/.venv/bin/python",
      "args": ["/abs/path/to/KERNES-AGENT-AI/agent/acp_agent.py"],
      "env": {
        "OLLAMA_HOST": "http://127.0.0.1:11434",
        "OLLAMA_MODEL": "qwen3:8b",
        "OLLAMA_VLM_MODEL": "qwen2.5vl:3b",
        "CRISIS_ENGINE_PATH": "/abs/path/to/KERNES-AGENT-AI/engine/target/release/crisis-engine",
        "CRISIS_DB_PATH": "/abs/path/to/KERNES-AGENT-AI/data/crisis.db"
      },
      "use_idea_mcp": false,
      "use_custom_mcp": false
    }
  }
}
```
> **Hardware portability note:** All Ollama endpoints are configured via `OLLAMA_HOST`, `OLLAMA_MODEL`, and `OLLAMA_VLM_MODEL` with zero code edits. During demos we can point `OLLAMA_HOST` to a LAN/Tailscale desktop GPU (`qwen3:8b` + `qwen2.5vl:3b`), while on a standalone offline laptop it runs locally on `127.0.0.1:11434` (`qwen2.5:3b` / `qwen3:8b`).

### 4. Start the Offline Tactical Map Dashboard
```bash
cd dashboard
OLLAMA_HOST=http://127.0.0.1:11434 OLLAMA_MODEL=qwen3:8b OLLAMA_VLM_MODEL=qwen2.5vl:3b go run .
# Open http://localhost:8080 (works with Wi-Fi completely disabled)
```

### 5. Run the Full-Stack Verification Suite
```bash
bash scripts/verify_all.sh
# Runs: Rust unit & routing tests (34), Go dashboard & race/Black Box tests,
# Warsaw OSM/MCP/ACP integration tests (12), Python ACP/Whisper smoke tests (22),
# and cross-language WAL concurrency & adversarial tests (7).
```

---

## 4. Architecture & Shared Contract

```text
JetBrains IDE (Air) ── ACP (stdio JSON-RPC) ──┐
                                              ▼
Offline Browser UI ── HTTP/NDJSON/SSE ──> dashboard/ (Go binary, :8080)
  (HTML5 Canvas,                              │  ├── agent_bridge.go (ACP stdio)
   zero CDN, local                            │  ├── reads SQLite WAL + GeoJSON
   Inter font)                                ▼  └── /api/health, /api/backup/db,
                                       agent/acp_agent.py (Python + Ollama)
                                              │  ├── local Whisper voice (voice.py)
                                              │  ├── routing & citation guards
                                              │  └── ACP session/request_permission
                                              ▼ (MCP over stdio)
                                       engine/ (Rust release binary)
                                              │  ├── petgraph Dijkstra (<2 ms)
                                              │  ├── multi-source EMS impact
                                              │  ├── Tesseract OCR + Ollama VLM
                                              │  └── SHA-256 Black Box + backups
                                              ▼
                                       data/crisis.db (SQLite WAL + FTS5 + R-Tree)
```

### Exposed Rust MCP Tools (12 Tools + Dashboard CLI)
* **Localization:** `geocode`, `locate_by_clues`, `analyze_photo`
* **Hazards & Governance:** `check_conflicts`, `add_blockade`, `impact_preview` (read-only EMS preview before permission), `clear_blockade`, `resolve_conflict`, `list_blockades`
* **Routing:** `route` (primary + disjoint *Plan B*), `find_nearest`
* **Integrity:** `verify_blackbox`
* **Dashboard CLI-only:** `ambulance_coverage` (served at `GET /api/ambulance-coverage`)

### Shared SQLite Schema (`data/crisis.db`, WAL + `busy_timeout=5000` + `foreign_keys=ON`)
* `reports(id, raw_text, source_tier, street_norm, cross_street_norm, hazard_type, severity, confidence, created_at)`
* `blockades(id, edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at)`
* `pois(id, osm_id, name, category, street, lat, lon)` + virtual tables `pois_fts` (FTS5) and `pois_rtree` (R-Tree)
* `routes_history(id, from_label, to_label, mode, coords_json, instructions_md, avoided_blockade_ids_json, created_at)`
* `audit_log(id, timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash)` — SHA-256 hash-chained Black Box

---

## 5. Repository Structure

```text
KERNES-AGENT-AI/
├── README.md                         # Project documentation, dataset docs, quickstart
├── AGENTS.md                         # Engineering & runtime safety rules
├── agent/                            # Misha: Python ACP server, Ollama loop, Whisper voice
│   ├── acp_agent.py                  # ACP stdio server, routing/citation guards, HITL gate
│   ├── engine.py                     # MCP stdio client to Rust crisis-engine
│   ├── prompts.py                    # Crisis-grade Polish/English system prompt
│   ├── voice.py                      # Offline faster-whisper transcription
│   ├── acp.example.json              # Ready-to-use JetBrains Air ACP config
│   └── tests/                        # 22 ACP, permission, voice & guard unit tests
├── engine/                           # Tsimur: Rust MCP/CLI geo & routing engine
│   └── src/
│       ├── main.rs                   # MCP stdio / CLI entrypoint (loads graph once)
│       ├── db.rs                     # SQLite WAL, FTS5, R-Tree, SHA-256 Black Box, backups
│       ├── router.rs                 # In-memory petgraph Dijkstra, Plan B, landmark enricher
│       ├── impact.rs                 # Multi-source hospital Dijkstra (Dojazd karetek)
│       ├── locator.rs                # Spatial triangulation + Tesseract OCR + Ollama VLM
│       └── polish.rs                 # Polish declension folding & geo math
├── dashboard/                        # Andrii: Go offline tactical map & ACP web bridge
│   ├── main.go, server.go, config.go # HTTP server, CSRF protection, static asset serving
│   ├── agent_bridge.go               # Persistent ACP stdio bridge for browser chat & HITL
│   ├── state.go, handlers_actions.go # Live SSE state, routing, reports, photo & EMS APIs
│   ├── blackbox.go, backup.go        # Audit verification/export & VACUUM INTO DB backup
│   ├── health.go, demo.go, db.go     # Local Ollama health probe & demo scenario replay
│   └── static/                       # 100% offline HTML5 Canvas UI + local InterVariable.woff2
├── docs/
│   └── OFFLINE_SYNC_ARCHITECTURE.md  # Spec for peer-to-peer BLE/hotspot hazard sync
├── scripts/
│   ├── build_warsaw_data.py          # One-time OSM export & SQLite WAL seeder
│   ├── setup_jetbrains.py            # Helper to generate ~/.jetbrains/acp.json
│   ├── verify_all.sh                 # Full-stack 5-suite reliability runner
│   ├── test_warsaw_engine.py         # Warsaw OSM/MCP/ACP integration tests
│   └── test_brutal_reliability.py    # Cross-language Black Box, WAL & adversarial tests
├── screenshots/                      # Live dashboard screenshots & demo video
└── data/                             # Local demo_reports.json + git-ignored runtime DB/graph
```
