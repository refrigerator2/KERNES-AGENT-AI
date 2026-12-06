#!/usr/bin/env python3
"""Comprehensive unit and end-to-end reliability tests for Tsimur's part:
  - scripts/build_warsaw_data.py (OSM processing, Polish folding, SQLite WAL/FTS5/R-Tree)
  - engine/target/release/crisis-engine (MCP stdio NDJSON & Content-Length framing,
    all 11 tools, permission gate, conflict lifecycle, Black Box integrity, <50ms latency)
"""

from __future__ import annotations

import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPTS_DIR = REPO_ROOT / "scripts"
DATA_DIR = REPO_ROOT / "data"
ENGINE_BINARY = REPO_ROOT / "engine" / "target" / "release" / "crisis-engine"

if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import build_warsaw_data  # noqa: E402


class TestBuildWarsawDataUnit(unittest.TestCase):
    def test_fold_polish_ascii_all_diacritics_including_l(self) -> None:
        self.assertEqual(build_warsaw_data.fold_polish_ascii("Marszałkowska"), "marszalkowska")
        self.assertEqual(build_warsaw_data.fold_polish_ascii("Świętokrzyska"), "swietokrzyska")
        self.assertEqual(build_warsaw_data.fold_polish_ascii("Żabka / Łódź"), "zabka / lodz")
        self.assertEqual(build_warsaw_data.fold_polish_ascii("  Ćma ĄĘŃÓŹ  "), "cma aenoz")

    def test_haversine_meters_known_warsaw_distance(self) -> None:
        # Marszałkowska/Świętokrzyska -> Nowy Świat/Świętokrzyska (~570 m)
        distance_meters = build_warsaw_data.haversine_meters(52.2348, 21.0085, 52.2356, 21.0168)
        self.assertGreater(distance_meters, 520.0)
        self.assertLess(distance_meters, 630.0)

    def test_normalize_poi_category_mappings(self) -> None:
        cases = [
            ({"amenity": "hospital"}, "hospital"),
            ({"amenity": "clinic"}, "hospital"),
            ({"amenity": "pharmacy"}, "pharmacy"),
            ({"shop": "chemist"}, "pharmacy"),
            ({"railway": "station", "station": "subway"}, "metro_station"),
            ({"railway": "subway_entrance"}, "metro_station"),
            ({"railway": "tram_stop"}, "tram_stop"),
            ({"highway": "bus_stop"}, "bus_stop"),
            ({"amenity": "place_of_worship"}, "church"),
            ({"leisure": "park"}, "park"),
            ({"shop": "convenience"}, "convenience"),
            ({"shop": "supermarket"}, "supermarket"),
            ({"amenity": "school"}, "school"),
            ({"amenity": "shelter"}, "shelter"),
            ({"amenity": "police"}, "police"),
            ({"amenity": "fire_station"}, "fire_station"),
            ({"amenity": "fuel"}, "fuel"),
            ({"tourism": "museum"}, "landmark"),
            ({"amenity": "bench"}, None),
        ]
        for osm_tags, expected_category in cases:
            with self.subTest(osm_tags=osm_tags):
                self.assertEqual(
                    build_warsaw_data.normalize_poi_category(osm_tags), expected_category
                )

    def test_process_roads_oneway_pedestrian_pruning_and_edge_alignment(self) -> None:
        raw_roads = {
            "elements": [
                # Main connected component (4 nodes)
                {"type": "node", "id": 1, "lat": 52.2340, "lon": 21.0080},
                {"type": "node", "id": 2, "lat": 52.2340, "lon": 21.0100},
                {"type": "node", "id": 3, "lat": 52.2350, "lon": 21.0100},
                {"type": "node", "id": 4, "lat": 52.2350, "lon": 21.0080},
                # Disconnected 2-node island (must be pruned)
                {"type": "node", "id": 99, "lat": 52.2500, "lon": 21.0400},
                {"type": "node", "id": 100, "lat": 52.2505, "lon": 21.0405},
                {
                    "type": "way",
                    "id": 10,
                    "nodes": [1, 2],
                    "tags": {"highway": "primary", "name": "Marszałkowska", "oneway": "yes"},
                },
                {
                    "type": "way",
                    "id": 11,
                    "nodes": [2, 3, 4],
                    "tags": {"highway": "pedestrian", "name": "Chmielna"},
                },
                {
                    "type": "way",
                    "id": 999,
                    "nodes": [99, 100],
                    "tags": {"highway": "residential", "name": "Odcięta"},
                },
            ]
        }
        graph_json, roads_geojson = build_warsaw_data.process_roads(raw_roads)

        node_ids = {node["id"] for node in graph_json["nodes"]}
        self.assertEqual(node_ids, {1, 2, 3, 4})
        self.assertNotIn(99, node_ids)

        # Verify 100% edge_id alignment between graph and GeoJSON
        graph_edge_ids = {edge["edge_id"] for edge in graph_json["edges"]}
        geojson_edge_ids = {
            feature["properties"]["edge_id"] for feature in roads_geojson["features"]
        }
        self.assertEqual(graph_edge_ids, geojson_edge_ids)

        # Check oneway=yes on way 10: forward drivable=True, reverse drivable=False, both walkable=True
        forward_edge = next(
            edge for edge in graph_json["edges"] if edge["from"] == 1 and edge["to"] == 2
        )
        reverse_edge = next(
            edge for edge in graph_json["edges"] if edge["from"] == 2 and edge["to"] == 1
        )
        self.assertTrue(forward_edge["drivable"])
        self.assertFalse(reverse_edge["drivable"])
        self.assertTrue(forward_edge["walkable"])
        self.assertTrue(reverse_edge["walkable"])
        self.assertTrue(forward_edge["major"])

        # Check pedestrian way 11: drivable=False, walkable=True
        pedestrian_edges = [
            edge for edge in graph_json["edges"] if edge["street"] == "Chmielna"
        ]
        self.assertTrue(len(pedestrian_edges) == 4)
        self.assertTrue(all(not edge["drivable"] and edge["walkable"] for edge in pedestrian_edges))

    def test_process_pois_deduplication_and_fallback_names(self) -> None:
        raw_pois = {
            "elements": [
                {
                    "type": "node",
                    "id": 500,
                    "lat": 52.235,
                    "lon": 21.008,
                    "tags": {"amenity": "pharmacy", "addr:street": "Świętokrzyska"},
                },
                # Duplicate osm_id must be skipped
                {
                    "type": "node",
                    "id": 500,
                    "lat": 52.235,
                    "lon": 21.008,
                    "tags": {"amenity": "pharmacy", "name": "Duplicate"},
                },
                # Way element with center
                {
                    "type": "way",
                    "id": 501,
                    "center": {"lat": 52.236, "lon": 21.009},
                    "tags": {"leisure": "park", "name": "Ogród Saski"},
                },
            ]
        }
        poi_rows = build_warsaw_data.process_pois(raw_pois)
        self.assertEqual(len(poi_rows), 2)
        self.assertEqual(poi_rows[0][1], "Apteka (Świętokrzyska)")
        self.assertEqual(poi_rows[1][1], "Ogród Saski")
        self.assertEqual(poi_rows[1][2], "park")

    def test_init_sqlite_db_wal_fts5_rtree_and_schema(self) -> None:
        with tempfile.TemporaryDirectory(prefix="nk_py_db_") as temp_dir:
            database_path = Path(temp_dir) / "crisis.db"
            sample_pois = [
                ("node/1", "Żabka", "convenience", "Marszałkowska", 52.2349, 21.0086),
                ("node/2", "Apteka Świętokrzyska", "pharmacy", "Świętokrzyska", 52.2351, 21.0089),
            ]
            inserted_count = build_warsaw_data.init_sqlite_db(database_path, sample_pois)
            self.assertEqual(inserted_count, 2)

            connection = sqlite3.connect(str(database_path))
            try:
                journal_mode = connection.execute("PRAGMA journal_mode;").fetchone()[0]
                self.assertEqual(journal_mode.lower(), "wal")

                # Polish ł folding check via FTS5
                fts_rows = connection.execute(
                    "SELECT p.name FROM pois_fts f JOIN pois p ON p.id = f.rowid "
                    "WHERE pois_fts MATCH 'marszalkowsk*'"
                ).fetchall()
                self.assertEqual(fts_rows, [("Żabka",)])

                # R-Tree spatial bounding-box check
                rtree_rows = connection.execute(
                    "SELECT p.name FROM pois_rtree r JOIN pois p ON p.id = r.id "
                    "WHERE r.min_lat >= 52.2350 AND r.max_lat <= 52.2355 "
                    "AND r.min_lon >= 21.0085 AND r.max_lon <= 21.0095"
                ).fetchall()
                self.assertEqual(rtree_rows, [("Apteka Świętokrzyska",)])
            finally:
                connection.close()


class TestRustMcpEngineReliability(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        if not ENGINE_BINARY.exists():
            raise unittest.SkipTest(f"Release binary not found at {ENGINE_BINARY}")
        if not (DATA_DIR / "crisis.db").exists() or not (DATA_DIR / "warsaw_graph.json").exists():
            raise unittest.SkipTest("Offline Warsaw data not built yet; run build_warsaw_data.py")

    def _spawn_mcp(self, temp_dir: Path) -> subprocess.Popen[str]:
        temp_backups = temp_dir / "backups"
        temp_backups.mkdir(parents=True, exist_ok=True)
        temp_db = temp_dir / "crisis.db"
        shutil.copy2(DATA_DIR / "crisis.db", temp_db)

        process_env = os.environ.copy()
        process_env["CRISIS_DB_PATH"] = str(temp_db)
        process_env["CRISIS_BACKUP_DIR"] = str(temp_backups)
        process_env["WARSAW_GRAPH_PATH"] = str(DATA_DIR / "warsaw_graph.json")
        process_env["CRISIS_DATA_DIR"] = str(DATA_DIR)

        return subprocess.Popen(
            [str(ENGINE_BINARY), "mcp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=process_env,
        )

    def test_mcp_stdio_ndjson_full_lifecycle_and_error_handling(self) -> None:
        with tempfile.TemporaryDirectory(prefix="nk_mcp_e2e_") as temp_dir_str:
            temp_dir = Path(temp_dir_str)
            process = self._spawn_mcp(temp_dir)
            assert process.stdin is not None and process.stdout is not None and process.stderr is not None

            def send_rpc(request_id: int | None, method: str, params: dict | None = None) -> tuple[dict | None, float]:
                payload: dict = {"jsonrpc": "2.0", "method": method}
                if request_id is not None:
                    payload["id"] = request_id
                if params is not None:
                    payload["params"] = params
                start_time = time.perf_counter()
                process.stdin.write(json.dumps(payload, ensure_ascii=False) + "\n")
                process.stdin.flush()
                if request_id is None:
                    return None, 0.0
                response_line = process.stdout.readline()
                elapsed_ms = (time.perf_counter() - start_time) * 1000.0
                self.assertTrue(response_line, f"EOF waiting for response to {method}")
                parsed = json.loads(response_line)
                self.assertEqual(parsed.get("jsonrpc"), "2.0")
                self.assertEqual(parsed.get("id"), request_id)
                return parsed, elapsed_ms

            def call_tool(request_id: int, tool_name: str, arguments: dict) -> tuple[dict, int, float]:
                response, elapsed_ms = send_rpc(
                    request_id, "tools/call", {"name": tool_name, "arguments": arguments}
                )
                assert response is not None
                result = response["result"]
                self.assertFalse(result.get("isError"), f"{tool_name} failed: {result}")
                raw_text = result["content"][0]["text"]
                utf8_bytes = len(raw_text.encode("utf-8"))
                self.assertLessEqual(
                    utf8_bytes,
                    1350,
                    f"{tool_name} UTF-8 output exceeded 1350-byte budget ({utf8_bytes} bytes): {raw_text}",
                )
                self.assertLess(elapsed_ms, 50.0, f"{tool_name} too slow: {elapsed_ms:.2f} ms")
                return json.loads(raw_text), len(raw_text), elapsed_ms

            try:
                init_resp, _ = send_rpc(
                    1,
                    "initialize",
                    {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "unittest", "version": "1.0"}},
                )
                assert init_resp is not None
                self.assertEqual(init_resp["result"]["serverInfo"]["name"], "crisis-engine")

                send_rpc(None, "notifications/initialized", {})
                ping_resp, _ = send_rpc(2, "ping", {})
                assert ping_resp is not None
                self.assertEqual(ping_resp["result"], {})

                list_resp, _ = send_rpc(3, "tools/list", {})
                assert list_resp is not None
                tool_names = {tool["name"] for tool in list_resp["result"]["tools"]}
                expected_tools = {
                    "geocode",
                    "locate_by_clues",
                    "analyze_photo",
                    "check_conflicts",
                    "add_blockade",
                    "impact_preview",
                    "clear_blockade",
                    "resolve_conflict",
                    "route",
                    "find_nearest",
                    "list_blockades",
                    "verify_blackbox",
                }
                self.assertEqual(tool_names, expected_tools)

                # 1. Geocode Polish declension + unknown street graceful handling
                geocode_ok, _, _ = call_tool(
                    4, "geocode", {"street": "na Marszałkowskiej", "cross_street": "Świętokrzyskiej"}
                )
                self.assertTrue(geocode_ok["found"])
                self.assertEqual(geocode_ok["street"], "Marszałkowska")
                self.assertTrue(geocode_ok["is_major_road"])

                geocode_missing, _, _ = call_tool(
                    5, "geocode", {"street": "NieistniejacaUlicaXYZ123"}
                )
                self.assertFalse(geocode_missing["found"])

                # 2. Locate by clues (FTS5 + R-Tree)
                located, _, _ = call_tool(
                    6,
                    "locate_by_clues",
                    {"text_clues": ["Żabka"], "landmark_types": ["tram_stop", "pharmacy"], "street_hint": "Święto"},
                )
                self.assertTrue(located["found"])
                self.assertGreaterEqual(len(located["candidates"]), 1)

                # 3. Conflict check before blockade -> "none" & recommends permission for major road
                pre_check, _, _ = call_tool(
                    7,
                    "check_conflicts",
                    {"street": "Marszałkowskiej", "cross_street": "Świętokrzyskiej", "hazard_type": "fire"},
                )
                self.assertEqual(pre_check["conflict_type"], "none")
                self.assertEqual(pre_check["recommended_action"], "request_permission_if_single_citizen")

                # 4. Major road permission gate -> requires approval, then succeeds when approved
                unapproved, _, _ = call_tool(
                    8,
                    "add_blockade",
                    {
                        "raw_text": "Pożar na Marszałkowskiej przy Świętokrzyskiej",
                        "street": "Marszałkowskiej",
                        "cross_street": "Świętokrzyskiej",
                        "hazard_type": "fire",
                        "source_tier": "citizen",
                        "operator_approved": False,
                    },
                )
                self.assertFalse(unapproved["saved"])
                self.assertTrue(unapproved["permission_required"])

                approved, _, _ = call_tool(
                    9,
                    "add_blockade",
                    {
                        "raw_text": "Pożar na Marszałkowskiej przy Świętokrzyskiej",
                        "street": "Marszałkowskiej",
                        "cross_street": "Świętokrzyskiej",
                        "hazard_type": "fire",
                        "source_tier": "citizen",
                        "operator_approved": True,
                    },
                )
                self.assertTrue(approved["saved"])
                blockade_id = approved["blockade"]["id"]
                self.assertEqual(approved["blockade"]["status"], "confirmed")

                # 5. Route detour with flat aliases + verify routes_history persisted in SQLite
                detour_route, _, _ = call_tool(
                    10,
                    "route",
                    {
                        "from_query": "Królewska / Marszałkowska",
                        "to_query": "Aleje Jerozolimskie / Marszałkowska",
                        "mode": "ambulance",
                    },
                )
                self.assertTrue(detour_route["found"])
                self.assertTrue(detour_route["soft_danger_buffer_active"])
                self.assertIsNotNone(detour_route["backup_route"])
                self.assertIn("Plan B", detour_route["backup_route"]["summary_pl"])
                self.assertGreaterEqual(len(detour_route["avoided_blockades"]), 1)
                self.assertIn("[OSM POI #", detour_route["instructions_md"])

                # 6. Find nearest hospital
                nearest_hospital, _, _ = call_tool(
                    11,
                    "find_nearest",
                    {"from": "Aleje Jerozolimskie / Emilii Plater", "category": "hospital", "mode": "ambulance"},
                )
                self.assertTrue(nearest_hospital["found"])
                self.assertIn("target_poi", nearest_hospital)

                # 7. Contradicting clearance report -> conflict -> resolve_conflict -> cleared
                conflict_report, _, _ = call_tool(
                    12,
                    "add_blockade",
                    {
                        "raw_text": "Marszałkowska przy Świętokrzyskiej już przejezdna",
                        "street": "Marszałkowskiej",
                        "cross_street": "Świętokrzyskiej",
                        "hazard_type": "cleared",
                        "source_tier": "responder",
                    },
                )
                self.assertEqual(conflict_report["blockade"]["status"], "conflict")

                resolved, _, _ = call_tool(
                    13,
                    "resolve_conflict",
                    {"blockade_id": blockade_id, "resolution": "clear", "notes": "Patrol potwierdził"},
                )
                self.assertEqual(resolved["status"], "cleared")

                active_list, _, _ = call_tool(14, "list_blockades", {"include_cleared": False})
                self.assertEqual(active_list["count"], 0)

                # 8. Verify Black Box hash chain & backups
                blackbox, _, _ = call_tool(15, "verify_blackbox", {})
                self.assertTrue(blackbox["valid"])
                self.assertGreaterEqual(blackbox["total_entries"], 5)
                self.assertGreaterEqual(blackbox["backups_count"], 3)

                # 9. Malformed JSON & unknown method/tool must return proper errors without crashing
                process.stdin.write("{invalid json\n")
                process.stdin.flush()
                parse_err = json.loads(process.stdout.readline())
                self.assertEqual(parse_err["error"]["code"], -32700)

                unknown_method_resp, _ = send_rpc(16, "does/not_exist", {})
                assert unknown_method_resp is not None
                self.assertEqual(unknown_method_resp["error"]["code"], -32601)

                unknown_tool_resp, _ = send_rpc(
                    17, "tools/call", {"name": "no_such_tool", "arguments": {}}
                )
                assert unknown_tool_resp is not None
                self.assertTrue(unknown_tool_resp["result"]["isError"])

                # Verify routes_history in SQLite actually stored coordinates for Go dashboard
                connection = sqlite3.connect(str(temp_dir / "crisis.db"))
                try:
                    route_row = connection.execute(
                        "SELECT coords_json FROM routes_history ORDER BY id ASC LIMIT 1"
                    ).fetchone()
                    self.assertIsNotNone(route_row)
                    coords = json.loads(route_row[0])
                    self.assertGreater(len(coords), 2)
                finally:
                    connection.close()

                process.stdin.close()
                exit_code = process.wait(timeout=5)
                self.assertEqual(exit_code, 0)
                self.assertEqual(process.stdout.read(), "")
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)
                for pipe in (process.stdin, process.stdout, process.stderr):
                    if pipe is not None and not pipe.closed:
                        pipe.close()

    def test_mcp_stdio_content_length_framing(self) -> None:
        with tempfile.TemporaryDirectory(prefix="nk_mcp_cl_") as temp_dir_str:
            process = self._spawn_mcp(Path(temp_dir_str))
            assert process.stdin is not None and process.stdout is not None
            try:
                body = json.dumps({"jsonrpc": "2.0", "id": 42, "method": "ping"})
                frame = f"Content-Length: {len(body.encode('utf-8'))}\r\n\r\n{body}"
                process.stdin.write(frame)
                process.stdin.flush()

                header_line = process.stdout.readline()
                self.assertTrue(header_line.startswith("Content-Length:"))
                content_length = int(header_line.split(":", 1)[1].strip())
                blank_line = process.stdout.readline()
                self.assertEqual(blank_line.strip(), "")
                response_body = process.stdout.read(content_length)
                parsed = json.loads(response_body)
                self.assertEqual(parsed["id"], 42)
                self.assertEqual(parsed["result"], {})

                process.stdin.close()
                self.assertEqual(process.wait(timeout=5), 0)
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)
                for pipe in (process.stdin, process.stdout, process.stderr):
                    if pipe is not None and not pipe.closed:
                        pipe.close()

    def test_cli_subcommands_list_tools_and_verify_blackbox(self) -> None:
        list_proc = subprocess.run(
            [str(ENGINE_BINARY), "list-tools"],
            capture_output=True,
            text=True,
            check=True,
        )
        tools = json.loads(list_proc.stdout)
        self.assertEqual(len(tools), 12)

        verify_proc = subprocess.run(
            [str(ENGINE_BINARY), "verify-blackbox"],
            capture_output=True,
            text=True,
            check=True,
        )
        verification = json.loads(verify_proc.stdout)
        self.assertTrue(verification["valid"])

    def test_mcp_plan_b_backup_route_and_soft_danger_buffer_lifecycle(self) -> None:
        with tempfile.TemporaryDirectory(prefix="nk_mcp_planb_") as temp_dir_str:
            process = self._spawn_mcp(Path(temp_dir_str))
            assert process.stdin is not None and process.stdout is not None
            try:
                def call_tool(request_id: int, tool_name: str, arguments: dict) -> dict:
                    payload = {
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "method": "tools/call",
                        "params": {"name": tool_name, "arguments": arguments},
                    }
                    process.stdin.write(json.dumps(payload, ensure_ascii=False) + "\n")
                    process.stdin.flush()
                    response = json.loads(process.stdout.readline())
                    result = response["result"]
                    self.assertFalse(result.get("isError"), f"{tool_name} failed: {result}")
                    raw_text = result["content"][0]["text"]
                    self.assertLess(len(raw_text), 1550)
                    return json.loads(raw_text)

                # 1. Baseline Warsaw route: no active area hazards -> soft_danger_buffer_active is False, Plan B exists
                baseline = call_tool(
                    1,
                    "route",
                    {
                        "from": "Marszałkowska / Świętokrzyska",
                        "to": "Nowy Świat / Aleje Jerozolimskie",
                        "mode": "ambulance",
                    },
                )
                self.assertTrue(baseline["found"])
                self.assertFalse(baseline["soft_danger_buffer_active"])
                self.assertIsNotNone(baseline["backup_route"])
                self.assertGreaterEqual(len(baseline["backup_route"]["via_streets"]), 1)
                self.assertTrue(baseline["backup_route"]["summary_pl"].startswith("Plan B"))

                # 2. Fallen tree (non-area hazard, 35m) keeps soft_danger_buffer_active False
                tree_blk = call_tool(
                    2,
                    "add_blockade",
                    {
                        "raw_text": "Drzewo na Tamce",
                        "street": "Tamka",
                        "hazard_type": "fallen_tree",
                        "source_tier": "responder",
                    },
                )
                self.assertTrue(tree_blk["saved"])
                route_with_tree = call_tool(
                    3,
                    "route",
                    {
                        "from": "Marszałkowska / Świętokrzyska",
                        "to": "Nowy Świat / Aleje Jerozolimskie",
                        "mode": "ambulance",
                    },
                )
                self.assertFalse(route_with_tree["soft_danger_buffer_active"])

                # 3. Downed powerline / fire (area hazard >= 50m) activates soft_danger_buffer_active on both route and find_nearest
                fire_blk = call_tool(
                    4,
                    "add_blockade",
                    {
                        "raw_text": "Pożar stacji na Nowym Świecie przy Świętokrzyskiej",
                        "street": "Nowy Świat",
                        "cross_street": "Świętokrzyska",
                        "hazard_type": "fire",
                        "source_tier": "responder",
                    },
                )
                self.assertTrue(fire_blk["saved"])
                fire_id = fire_blk["blockade"]["id"]

                route_with_fire = call_tool(
                    5,
                    "route",
                    {
                        "from": "Marszałkowska / Świętokrzyska",
                        "to": "Nowy Świat / Aleje Jerozolimskie",
                        "mode": "ambulance",
                    },
                )
                self.assertTrue(route_with_fire["soft_danger_buffer_active"])
                self.assertIsNotNone(route_with_fire["backup_route"])

                nearest_with_fire = call_tool(
                    6,
                    "find_nearest",
                    {
                        "from": "Marszałkowska / Świętokrzyska",
                        "category": "pharmacy",
                        "mode": "foot",
                    },
                )
                self.assertTrue(nearest_with_fire["found"])
                self.assertTrue(nearest_with_fire["soft_danger_buffer_active"])

                # 4. Clearing the fire deactivates soft_danger_buffer_active
                call_tool(
                    7,
                    "clear_blockade",
                    {"blockade_id": fire_id, "reason": "Pożar ugaszony"},
                )
                route_after_clear = call_tool(
                    8,
                    "route",
                    {
                        "from": "Marszałkowska / Świętokrzyska",
                        "to": "Nowy Świat / Aleje Jerozolimskie",
                        "mode": "ambulance",
                    },
                )
                self.assertFalse(route_after_clear["soft_danger_buffer_active"])

                process.stdin.close()
                self.assertEqual(process.wait(timeout=5), 0)
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)
                for pipe in (process.stdin, process.stdout, process.stderr):
                    if pipe is not None and not pipe.closed:
                        pipe.close()

    def test_warsaw_edge_cases_route_merging_and_impact_budget(self) -> None:
        with tempfile.TemporaryDirectory(prefix="nk_edge_") as temp_dir_str:
            temp_dir = Path(temp_dir_str)
            process = self._spawn_mcp(temp_dir)
            assert process.stdin is not None and process.stdout is not None and process.stderr is not None

            req_id = 1

            def call_tool(name: str, arguments: dict) -> dict:
                nonlocal req_id
                payload = {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "method": "tools/call",
                    "params": {"name": name, "arguments": arguments},
                }
                req_id += 1
                process.stdin.write(json.dumps(payload, ensure_ascii=False) + "\n")
                process.stdin.flush()
                line = process.stdout.readline()
                resp = json.loads(line)
                self.assertNotIn("error", resp, f"MCP error on {name}: {resp}")
                return json.loads(resp["result"]["content"][0]["text"])

            try:
                # 1. Foot route Emilii Plater -> Stadion Narodowy must absorb tiny unnamed
                # "Droga (tertiary)" connectors so Tamka & Most Świętokrzyski are not omitted.
                stadion_route = call_tool(
                    "route",
                    {"from": "54651470", "to": "5264586819", "mode": "foot"},
                )
                self.assertTrue(stadion_route["found"])
                instructions = stadion_route["instructions_md"]
                self.assertNotIn("Droga (tertiary)", instructions)
                self.assertIn("Most Świętokrzyski", instructions)
                self.assertIn("Tamka", instructions)
                self.assertEqual(instructions.count("Zamoście"), 1)
                self.assertEqual(instructions.count("Sokola"), 1)

                # 2. Same start == end returns 0 m, 0 steps cleanly.
                same_node = call_tool(
                    "route",
                    {"from": "54651470", "to": "54651470", "mode": "foot"},
                )
                self.assertTrue(same_node["found"])
                self.assertEqual(same_node["total_distance_m"], 0.0)
                self.assertEqual(same_node["steps_count"], 0)

                # 3. Polish declensions in route endpoints.
                declined = call_tool(
                    "route",
                    {"from": "Marszałkowskiej", "to": "Świętokrzyskiej", "mode": "foot"},
                )
                self.assertTrue(declined["found"])
                self.assertEqual(declined["from"]["label"], "Marszałkowska")

                # 4. Major-road impact_preview stays compact (<1500 bytes / <400 tokens) & read-only.
                preview = call_tool(
                    "impact_preview",
                    {"street": "Marszałkowska", "hazard_type": "fire"},
                )
                self.assertTrue(preview["found"])
                self.assertIn("summary_pl", preview)
                self.assertNotIn("summary_pl", preview["ambulance_impact"])
                self.assertLess(len(json.dumps(preview, ensure_ascii=False)), 1500)
                self.assertEqual(call_tool("list_blockades", {})["count"], 0)

                process.stdin.close()
                self.assertEqual(process.wait(timeout=5), 0)
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)
                for pipe in (process.stdin, process.stdout, process.stderr):
                    if pipe is not None and not pipe.closed:
                        pipe.close()


class _LoopbackOllamaHandler(BaseHTTPRequestHandler):
    def log_message(self, _format: str, *_args: object) -> None:
        pass

    def do_POST(self) -> None:  # noqa: N802
        if self.path != "/api/chat":
            self.send_error(404)
            return
        content_length = int(self.headers["Content-Length"])
        payload = json.loads(self.rfile.read(content_length))
        self.server.requests.append(payload)  # type: ignore[attr-defined]
        messages = payload["messages"]
        latest = messages[-1]

        def make_call(tool_name: str, **kwargs: object) -> dict:
            return {
                "role": "assistant",
                "content": "",
                "tool_calls": [{"function": {"name": tool_name, "arguments": kwargs}}],
            }

        if latest["role"] == "user":
            if "Zgłoś pożar" in latest["content"]:
                reply = make_call("check_conflicts", street="Marszałkowska")
            elif "Wyznacz objazd" in latest["content"]:
                reply = make_call(
                    "route",
                    **{
                        "from": "Królewska / Marszałkowska",
                        "to": "Aleje Jerozolimskie / Marszałkowska",
                        "mode": "ambulance",
                    },
                )
            else:
                reply = make_call("list_blockades")
        else:
            last_tool = latest["tool_name"]
            tool_data = json.loads(latest["content"])
            if last_tool == "check_conflicts":
                reply = make_call(
                    "add_blockade",
                    street="Marszałkowska",
                    cross_street="Świętokrzyska",
                    hazard_type="fire",
                )
            elif last_tool == "add_blockade":
                reply = {
                    "role": "assistant",
                    "content": f"Zapisano {tool_data['citation']} status={tool_data['blockade']['status']}.",
                }
            elif last_tool == "route":
                avoided_citation = tool_data["avoided_blockades"][0]["citation"]
                plan_b = tool_data["backup_route"]["summary_pl"]
                reply = {
                    "role": "assistant",
                    "content": f"{tool_data['instructions_md']}\nOmijamy {avoided_citation}.\n{plan_b}",
                }
            elif last_tool == "list_blockades":
                reply = make_call("verify_blackbox")
            else:
                reply = {
                    "role": "assistant",
                    "content": f"BlackBox valid={tool_data['valid']} entries={tool_data['total_entries']}.",
                }

        encoded = json.dumps({"model": payload["model"], "done": True, "message": reply}).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)


class TestJointAcpAgentWithRealRustEngine(unittest.TestCase):
    def test_misha_acp_agent_with_real_rust_crisis_engine(self) -> None:
        agent_python = REPO_ROOT / "agent" / ".venv" / "bin" / "python"
        if not agent_python.exists():
            self.skipTest("agent/.venv not installed")
        if not ENGINE_BINARY.exists() or not (DATA_DIR / "crisis.db").exists():
            self.skipTest("Rust engine or Warsaw data missing")

        with tempfile.TemporaryDirectory(prefix="nk_joint_acp_") as temp_dir_str:
            temp_dir = Path(temp_dir_str)
            temp_db = temp_dir / "crisis.db"
            shutil.copy2(DATA_DIR / "crisis.db", temp_db)

            ollama_stub = ThreadingHTTPServer(("127.0.0.1", 0), _LoopbackOllamaHandler)
            ollama_stub.requests = []  # type: ignore[attr-defined]
            server_thread = threading.Thread(
                target=ollama_stub.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True
            )
            server_thread.start()

            agent_env = os.environ.copy()
            agent_env["OLLAMA_HOST"] = f"http://127.0.0.1:{ollama_stub.server_port}"
            agent_env["OLLAMA_MODEL"] = "qwen2.5:7b"
            agent_env["CRISIS_ENGINE_PATH"] = str(ENGINE_BINARY)
            agent_env["CRISIS_DB_PATH"] = str(temp_db)
            agent_env["CRISIS_GRAPH_PATH"] = str(DATA_DIR / "warsaw_graph.json")

            acp_proc = subprocess.Popen(
                [str(agent_python), str(REPO_ROOT / "agent" / "acp_agent.py")],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                cwd=str(temp_dir),
                env=agent_env,
            )
            assert acp_proc.stdin is not None and acp_proc.stdout is not None

            def send_acp(frame: dict) -> None:
                acp_proc.stdin.write(json.dumps({"jsonrpc": "2.0", **frame}) + "\n")
                acp_proc.stdin.flush()

            def read_acp() -> dict:
                line = acp_proc.stdout.readline()
                self.assertTrue(line, "ACP stdout closed unexpectedly")
                return json.loads(line)

            def run_acp_prompt(request_id: int, session_id: str, text: str, approve: bool = False) -> str:
                send_acp(
                    {
                        "id": request_id,
                        "method": "session/prompt",
                        "params": {"sessionId": session_id, "prompt": [{"type": "text", "text": text}]},
                    }
                )
                chunks: list[str] = []
                while True:
                    frame = read_acp()
                    if frame.get("method") == "session/update":
                        update = frame["params"]["update"]
                        if update["sessionUpdate"] == "agent_message_chunk":
                            chunks.append(update["content"]["text"])
                    elif frame.get("method") == "session/request_permission":
                        self.assertTrue(approve, f"Unexpected permission prompt: {frame}")
                        allow_opt = next(
                            opt for opt in frame["params"]["options"] if opt["kind"] == "allow_once"
                        )
                        send_acp(
                            {
                                "id": frame["id"],
                                "result": {
                                    "outcome": {
                                        "outcome": "selected",
                                        "optionId": allow_opt["optionId"],
                                    }
                                },
                            }
                        )
                    else:
                        self.assertEqual(frame.get("id"), request_id)
                        self.assertEqual(frame["result"]["stopReason"], "end_turn")
                        return "".join(chunks)

            try:
                send_acp({"id": 1, "method": "initialize", "params": {"protocolVersion": 1}})
                init_frame = read_acp()
                self.assertEqual(init_frame["result"]["protocolVersion"], 1)

                send_acp({"id": 2, "method": "session/new", "params": {"cwd": str(REPO_ROOT), "mcpServers": []}})
                session_id = read_acp()["result"]["sessionId"]

                # Turn 1: check_conflicts(street) -> ACP Approve -> add_blockade(street, cross_street, hazard_type)
                ans1 = run_acp_prompt(3, session_id, "Zgłoś pożar na Marszałkowskiej.", approve=True)
                self.assertIn("[Blokada #1]", ans1)
                self.assertIn("[Raport #1]", ans1)
                self.assertIn("status=confirmed", ans1)

                # Turn 2: detour route with landmarks + Plan B (must NOT hit 1500-byte truncation!)
                ans2 = run_acp_prompt(4, session_id, "Wyznacz objazd dla karetki.")
                self.assertNotIn("Tool output exceeded", ans2)
                self.assertIn("[Blokada #1]", ans2)
                self.assertIn("[Raport #1]", ans2)
                self.assertIn("[OSM POI #", ans2)
                self.assertIn("Plan B", ans2)

                # Turn 3: list_blockades + verify_blackbox allowed through ALLOWED_TOOLS
                ans3 = run_acp_prompt(5, session_id, "Sprawdź listę blokad i czarną skrzynkę.")
                self.assertIn("BlackBox valid=True", ans3)

                acp_proc.stdin.close()
                self.assertEqual(acp_proc.wait(timeout=10), 0)
            finally:
                if acp_proc.poll() is None:
                    acp_proc.kill()
                    acp_proc.wait(timeout=5)
                for pipe in (acp_proc.stdin, acp_proc.stdout, acp_proc.stderr):
                    if pipe is not None and not pipe.closed:
                        pipe.close()
                ollama_stub.shutdown()
                ollama_stub.server_close()
                server_thread.join(timeout=5)


if __name__ == "__main__":
    unittest.main()
