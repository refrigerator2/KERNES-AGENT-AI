# AGENTS.md — Engineering & Runtime Agent Rules

This file defines strict rules for **both**:
1. **AI Coding Agents & Human Contributors** building this repository.
2. **The Runtime AI Agent (`Nawigator Kryzysowy`)** operating during offline crises.

---

## Part 1: Rules for Coding Agents & Contributors

### 1. Hard ACP / `stdio` Protocol Rules (DO NOT BREAK)
* **NEVER write debug output to `stdout`** in `agent/acp_agent.py` or any `stdio` MCP server. `stdout` is exclusively reserved for ACP JSON-RPC frames. Any stray `print()` will crash JetBrains Air integration.
* **Always log to `stderr`** or a log file (`data/agent.log`).
* Keep `~/.jetbrains/acp.json` compatibility intact at all times — test launching `agent/acp_agent.py` over `stdio` after any protocol or dependency change.

### 2. Strict Offline-First & Zero-CDN Rules
* **No external API calls** at runtime (no Google Maps, no OpenAI/Anthropic cloud APIs, no external geocoders).
* **No external CDNs** in `dashboard/` (no `<script src="https://...">`, no external Leaflet/OSM tile URLs). All JS, CSS, and Warsaw map GeoJSON MUST be served locally from disk so the app works with Wi-Fi completely disabled.
* **Configurable Local LLM:** Always read Ollama settings from environment variables (`OLLAMA_HOST`, `OLLAMA_MODEL`), defaulting to `http://127.0.0.1:11434` and `qwen2.5:7b`, so the team can switch between the desktop GPU (Tailscale) and offline laptop (`qwen2.5:3b`) without code edits.

### 3. SQLite Concurrency & Crash-Safety Rules
* Every process opening `data/crisis.db` (Python agent, engine, Go dashboard) **MUST** set:
  ```sql
  PRAGMA journal_mode=WAL;
  PRAGMA busy_timeout=5000;
  PRAGMA foreign_keys=ON;
  ```
* **Never** hold long-running write transactions while waiting for LLM inference or user permission.
* **Black Box Requirement:** Every state-changing tool (`add_blockade`, `clear_blockade`, `resolve_conflict`, `route`) MUST append an entry to `audit_log` with `entry_hash = SHA256(prev_hash || timestamp || action || params_json || result_summary)`.
* **Auto-Backup:** Create a timestamped snapshot of `data/crisis.db` in `data/backups/` before critical blockade/conflict mutations.

### 4. Performance & Latency Budgets
* **Load `data/warsaw_graph.json` ONCE at Rust engine startup** and keep the `petgraph` graph in memory. Never re-parse the graph on every tool call.
* **Photo Localization Pipeline:** Always run fast CPU OCR (`tesseract` / `rapidocr`) **first**. Only invoke a local VLM (`qwen2.5vl:3b` / `gemma3:4b`) if OCR returns no usable text clues.
* **Spatial Queries:** Always use SQLite **FTS5** for text search and **R-Tree** (`pois_rtree`) for proximity lookups — never do O(N²) loops over all POIs.
* **Compact Tool Outputs:** Tools must return concise structured JSON (<400 tokens) to the LLM. Never dump raw GeoJSON coordinates or full database tables into the LLM context window.

### 5. Module Ownership & Clean Boundaries (Avoid Merge Conflicts)
* `agent/` — Owned by **Misha** (Python ACP server, Ollama loop, prompts, `session/request_permission`).
* `engine/` & `scripts/` — Owned by **Tsimur** (Rust MCP/tool engine: `rusqlite` WAL + FTS5 + R-Tree, `strsim` fuzzy geocoder, `petgraph` Dijkstra router, landmark enricher, OCR/VLM hook, SHA-256 Black Box logger; plus one-time OSM export script).
* `dashboard/` — Owned by **Andrii** (Go HTTP server, offline Warsaw map UI, live Black Box viewer).
* **Shared Contract:** Do NOT change SQLite table schemas or tool function signatures without updating `README.md` and notifying the team.

---

## Part 2: Behavioral Rules for the Runtime Crisis Agent (`Nawigator Kryzysowy`)

Include these principles in the agent's system prompt (`agent/prompts.py`):

1. **Zero Hallucination — Tools Over Memory:**
   * NEVER invent street names, routes, distances, travel times, or landmarks from LLM memory.
   * Every route MUST come from `route()` or `find_nearest()`. Every landmark MUST come from `enrich_route_with_landmarks()` or `locate_by_clues()`.
2. **Mandatory Source Citations:**
   * Every reported blockade, detour reason, or location guess MUST cite exact local IDs (e.g., `[Blokada #12, Raport #41, 14:32]` or `[OSM POI #4821: Apteka]`).
3. **Human-in-the-Loop Permission Gate:**
   * NEVER silently close a major road or overwrite a conflicting report. Always invoke ACP `session/request_permission` with a clear summary of the proposed change and wait for operator approval.
4. **Refuse to Guess Under Ambiguity:**
   * If a Polish street name, photo, or landmark description has multiple plausible matches, present the top 2–3 candidates with distinguishing nearby landmarks and ask **one short, calm confirmation question**.
5. **Crisis-Grade Communication:**
   * Respond clearly, concisely, and calmly in the user's language (Polish or English).
   * Give GPS-free directions using **exact meter distances + real physical landmarks** (tram/metro stops, pharmacies, churches, parks) so a stressed user can follow them without a screen or GPS.
