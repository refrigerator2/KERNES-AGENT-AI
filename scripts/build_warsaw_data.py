#!/usr/bin/env python3
"""One-time offline data builder for Nawigator Kryzysowy (Central Warsaw).

Downloads OpenStreetMap roads and POIs via Overpass JSON API (pure stdlib),
writes:
  - data/warsaw_roads.geojson
  - data/warsaw_graph.json
  - data/crisis.db (SQLite WAL + schema + pois + pois_fts + pois_rtree)
  - data/tessdata/ (optional Polish + English Tesseract data)
"""

from __future__ import annotations

import argparse
import json
import math
import shutil
import sqlite3
import sys
import time
import urllib.parse
import urllib.request
from collections import defaultdict, deque
from pathlib import Path
from typing import Any

# Warsaw bounding box: (south_lat, west_lon, north_lat, east_lon)
# Covers Śródmieście, Wola, Ochota, North Mokotów, Żoliborz, Praga Północ/Południe & all central bridges.
CENTRAL_WARSAW_BBOX = (52.180, 20.920, 52.285, 21.100)

OVERPASS_ENDPOINTS = [
    "https://maps.mail.ru/osm/tools/overpass/api/interpreter",
    "https://overpass-api.de/api/interpreter",
    "https://overpass.kumi.systems/api/interpreter",
]

USER_AGENT = "NawigatorKryzysowy-BHL/1.0"
POLISH_TESSDATA_URL = (
    "https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/main/pol.traineddata"
)

POLISH_FOLD_MAP = str.maketrans(
    {
        "ą": "a",
        "ć": "c",
        "ę": "e",
        "ł": "l",
        "ń": "n",
        "ó": "o",
        "ś": "s",
        "ź": "z",
        "ż": "z",
        "Ą": "a",
        "Ć": "c",
        "Ę": "e",
        "Ł": "l",
        "Ń": "n",
        "Ó": "o",
        "Ś": "s",
        "Ź": "z",
        "Ż": "z",
    }
)

MAJOR_HIGHWAYS = {"motorway", "trunk", "primary", "secondary"}
WALK_ONLY_HIGHWAYS = {"pedestrian", "footway"}
NO_WALK_HIGHWAYS = {"motorway", "trunk"}

CATEGORY_FALLBACK_NAMES = {
    "hospital": "Szpital / Przychodnia",
    "pharmacy": "Apteka",
    "metro_station": "Stacja metra",
    "tram_stop": "Przystanek tramwajowy",
    "bus_stop": "Przystanek autobusowy",
    "church": "Kościół",
    "park": "Park",
    "convenience": "Sklep spożywczy",
    "supermarket": "Supermarket",
    "school": "Szkoła / Uczelnia",
    "shelter": "Schron / Miejsce schronienia",
    "police": "Policja",
    "fire_station": "Straż Pożarna",
    "fuel": "Stacja paliw",
    "landmark": "Punkt orientacyjny",
}


def fold_polish_ascii(text: str) -> str:
    return text.translate(POLISH_FOLD_MAP).lower().strip()


def haversine_meters(
    latitude_from: float,
    longitude_from: float,
    latitude_to: float,
    longitude_to: float,
) -> float:
    earth_radius_meters = 6371000.0
    phi_from = math.radians(latitude_from)
    phi_to = math.radians(latitude_to)
    delta_phi = math.radians(latitude_to - latitude_from)
    delta_lambda = math.radians(longitude_to - longitude_from)
    half_chord_squared = (
        math.sin(delta_phi / 2.0) ** 2
        + math.cos(phi_from) * math.cos(phi_to) * math.sin(delta_lambda / 2.0) ** 2
    )
    return 2.0 * earth_radius_meters * math.atan2(
        math.sqrt(half_chord_squared), math.sqrt(1.0 - half_chord_squared)
    )


def fetch_overpass(overpass_query: str, timeout_seconds: int = 200) -> dict[str, Any]:
    encoded_payload = urllib.parse.urlencode({"data": overpass_query}).encode("utf-8")
    last_error: Exception | None = None
    for endpoint_url in OVERPASS_ENDPOINTS:
        for attempt_number in range(1, 3):
            try:
                print(
                    f"[build_warsaw_data] Querying {endpoint_url} (attempt {attempt_number})...",
                    file=sys.stderr,
                )
                http_request = urllib.request.Request(
                    endpoint_url,
                    data=encoded_payload,
                    headers={
                        "User-Agent": USER_AGENT,
                        "Accept": "application/json",
                        "Content-Type": "application/x-www-form-urlencoded",
                    },
                )
                with urllib.request.urlopen(http_request, timeout=timeout_seconds) as response:
                    response_text = response.read().decode("utf-8", errors="replace")
                parsed_json = json.loads(response_text)
                if isinstance(parsed_json, dict) and "elements" in parsed_json:
                    print(
                        f"[build_warsaw_data] Success from {endpoint_url}: {len(parsed_json['elements'])} elements",
                        file=sys.stderr,
                    )
                    return parsed_json
                last_error = ValueError(
                    f"Unexpected response without 'elements' from {endpoint_url}"
                )
            except Exception as error:  # noqa: BLE001
                last_error = error
                print(
                    f"[build_warsaw_data] Failed {endpoint_url}: {error}",
                    file=sys.stderr,
                )
                time.sleep(1.5)
    raise RuntimeError(f"All Overpass endpoints failed: {last_error}")


def build_roads_query(bounding_box: tuple[float, float, float, float]) -> str:
    south_lat, west_lon, north_lat, east_lon = bounding_box
    return (
        f"[out:json][timeout:180];"
        f'way["highway"~"^(motorway|trunk|primary|secondary|tertiary|unclassified|residential|living_street|pedestrian)$"]'
        f"({south_lat},{west_lon},{north_lat},{east_lon});"
        f"(._;>;);out body;"
    )


def build_pois_query(bounding_box: tuple[float, float, float, float]) -> str:
    south_lat, west_lon, north_lat, east_lon = bounding_box
    bbox_clause = f"({south_lat},{west_lon},{north_lat},{east_lon})"
    return (
        f"[out:json][timeout:180];("
        f'nwr["amenity"~"^(hospital|clinic|pharmacy|police|fire_station|shelter|school|university|fuel|place_of_worship)$"]{bbox_clause};'
        f'nwr["shop"~"^(convenience|supermarket|chemist|bakery)$"]{bbox_clause};'
        f'nwr["railway"~"^(station|subway_entrance|tram_stop)$"]{bbox_clause};'
        f'nwr["highway"="bus_stop"]{bbox_clause};'
        f'nwr["leisure"="park"]{bbox_clause};'
        f'nwr["tourism"~"^(museum|attraction)$"]{bbox_clause};'
        f'nwr["historic"~"^(monument|memorial)$"]{bbox_clause};'
        f");out center;"
    )


def normalize_poi_category(osm_tags: dict[str, str]) -> str | None:
    amenity = osm_tags.get("amenity", "")
    shop = osm_tags.get("shop", "")
    railway = osm_tags.get("railway", "")
    highway = osm_tags.get("highway", "")
    public_transport = osm_tags.get("public_transport", "")
    leisure = osm_tags.get("leisure", "")
    tourism = osm_tags.get("tourism", "")
    historic = osm_tags.get("historic", "")

    if amenity in ("hospital", "clinic"):
        return "hospital"
    if amenity == "pharmacy" or shop == "chemist":
        return "pharmacy"
    if amenity == "place_of_worship":
        return "church"
    if amenity in ("school", "university"):
        return "school"
    if amenity == "shelter":
        return "shelter"
    if amenity == "police":
        return "police"
    if amenity == "fire_station":
        return "fire_station"
    if amenity == "fuel":
        return "fuel"

    if (
        railway == "subway_entrance"
        or osm_tags.get("subway") == "yes"
        or (railway == "station" and osm_tags.get("station") == "subway")
    ):
        return "metro_station"
    if railway == "tram_stop" or osm_tags.get("tram") == "yes":
        return "tram_stop"
    if (
        highway == "bus_stop"
        or osm_tags.get("bus") == "yes"
        or public_transport in ("platform", "stop_position")
    ):
        return "bus_stop"
    if railway == "station":
        return "landmark"

    if shop in ("convenience", "bakery"):
        return "convenience"
    if shop == "supermarket":
        return "supermarket"
    if leisure == "park":
        return "park"
    if tourism in ("museum", "attraction") or historic in ("monument", "memorial"):
        return "landmark"
    return None


def offline_fixture_data() -> tuple[dict[str, Any], dict[str, Any]]:
    """Minimal realistic central Warsaw fixture used only if --offline-fixture is requested
    or all Overpass endpoints are unreachable."""
    fixture_nodes = [
        {"type": "node", "id": 1001, "lat": 52.2348, "lon": 21.0085},
        {"type": "node", "id": 1002, "lat": 52.2356, "lon": 21.0168},
        {"type": "node", "id": 1003, "lat": 52.2297, "lon": 21.0122},
        {"type": "node", "id": 1004, "lat": 52.2286, "lon": 21.0029},
        {"type": "node", "id": 1005, "lat": 52.2341, "lon": 21.0018},
        {"type": "node", "id": 1006, "lat": 52.2376, "lon": 21.0238},
        {"type": "node", "id": 1007, "lat": 52.2237, "lon": 21.0176},
        {"type": "node", "id": 1008, "lat": 52.2248, "lon": 21.0110},
        {"type": "node", "id": 1009, "lat": 52.2305, "lon": 21.0185},
        {"type": "node", "id": 1010, "lat": 52.2275, "lon": 21.0180},
        {"type": "node", "id": 1011, "lat": 52.2392, "lon": 21.0153},
        {"type": "node", "id": 1012, "lat": 52.2266, "lon": 20.9960},
    ]
    fixture_ways = [
        {"type": "way", "id": 2001, "nodes": [1008, 1003, 1001], "tags": {"highway": "primary", "name": "Marszałkowska"}},
        {"type": "way", "id": 2002, "nodes": [1005, 1001, 1002], "tags": {"highway": "secondary", "name": "Świętokrzyska"}},
        {"type": "way", "id": 2003, "nodes": [1012, 1004, 1003, 1009], "tags": {"highway": "primary", "name": "Aleje Jerozolimskie"}},
        {"type": "way", "id": 2004, "nodes": [1004, 1005], "tags": {"highway": "secondary", "name": "Emilii Plater"}},
        {"type": "way", "id": 2005, "nodes": [1009, 1002, 1011], "tags": {"highway": "secondary", "name": "Nowy Świat"}},
        {"type": "way", "id": 2006, "nodes": [1002, 1006], "tags": {"highway": "tertiary", "name": "Tamka"}},
        {"type": "way", "id": 2007, "nodes": [1007, 1008], "tags": {"highway": "tertiary", "name": "Piękna"}},
        {"type": "way", "id": 2008, "nodes": [1007, 1010, 1009], "tags": {"highway": "residential", "name": "Mokotowska"}},
        {"type": "way", "id": 2009, "nodes": [1006, 1010], "tags": {"highway": "residential", "name": "Ludwika Kruczkowskiego"}},
        {"type": "way", "id": 2010, "nodes": [1001, 1011], "tags": {"highway": "residential", "name": "Królewska"}},
    ]
    fixture_pois = [
        {"type": "node", "id": 3001, "lat": 52.2351, "lon": 21.0089, "tags": {"railway": "station", "station": "subway", "name": "Metro Świętokrzyska"}},
        {"type": "node", "id": 3002, "lat": 52.2345, "lon": 21.0094, "tags": {"amenity": "pharmacy", "name": "Apteka Świętokrzyska", "addr:street": "Świętokrzyska"}},
        {"type": "node", "id": 3003, "lat": 52.2352, "lon": 21.0079, "tags": {"shop": "convenience", "name": "Żabka", "addr:street": "Świętokrzyska"}},
        {"type": "node", "id": 3004, "lat": 52.2354, "lon": 21.0159, "tags": {"amenity": "place_of_worship", "name": "Kościół Świętego Krzyża", "addr:street": "Krakowskie Przedmieście"}},
        {"type": "node", "id": 3005, "lat": 52.2356, "lon": 21.0165, "tags": {"railway": "station", "station": "subway", "name": "Metro Nowy Świat-Uniwersytet"}},
        {"type": "node", "id": 3006, "lat": 52.2358, "lon": 21.0162, "tags": {"amenity": "pharmacy", "name": "Apteka Uniwersytecka", "addr:street": "Nowy Świat"}},
        {"type": "node", "id": 3007, "lat": 52.2353, "lon": 21.0164, "tags": {"shop": "convenience", "name": "Żabka", "addr:street": "Świętokrzyska"}},
        {"type": "node", "id": 3008, "lat": 52.2266, "lon": 20.9960, "tags": {"amenity": "hospital", "name": "Szpital Kliniczny Dzieciątka Jezus", "addr:street": "Williama Heerleina Lindleya"}},
        {"type": "node", "id": 3009, "lat": 52.2300, "lon": 21.0119, "tags": {"railway": "tram_stop", "name": "Centrum 01", "addr:street": "Marszałkowska"}},
        {"type": "node", "id": 3010, "lat": 52.2347, "lon": 21.0086, "tags": {"railway": "tram_stop", "name": "Metro Świętokrzyska 03", "addr:street": "Marszałkowska"}},
        {"type": "node", "id": 3011, "lat": 52.2382, "lon": 21.0125, "tags": {"leisure": "park", "name": "Ogród Saski"}},
    ]
    return {"elements": fixture_nodes + fixture_ways}, {"elements": fixture_pois}


def process_roads(raw_roads_response: dict[str, Any]) -> tuple[dict[str, Any], dict[str, Any]]:
    node_coordinates_by_id: dict[int, tuple[float, float]] = {}
    osm_ways: list[dict[str, Any]] = []

    for element in raw_roads_response.get("elements", []):
        element_type = element.get("type")
        if element_type == "node":
            node_id = element.get("id")
            latitude = element.get("lat")
            longitude = element.get("lon")
            if node_id is not None and latitude is not None and longitude is not None:
                node_coordinates_by_id[int(node_id)] = (float(latitude), float(longitude))
        elif element_type == "way":
            osm_ways.append(element)

    raw_road_segments: list[dict[str, Any]] = []
    undirected_adjacency: dict[int, list[int]] = defaultdict(list)

    for way in osm_ways:
        way_id = int(way["id"])
        osm_tags = way.get("tags") or {}
        highway_type = str(osm_tags.get("highway", "unclassified"))
        street_name = str(
            osm_tags.get("name")
            or osm_tags.get("name:pl")
            or osm_tags.get("ref")
            or f"Droga ({highway_type})"
        )
        oneway_tag = str(osm_tags.get("oneway", "")).lower()
        is_roundabout = osm_tags.get("junction") == "roundabout"
        oneway_forward_only = oneway_tag in ("yes", "1", "true") or is_roundabout
        oneway_reverse_only = oneway_tag == "-1"
        is_major_road = highway_type in MAJOR_HIGHWAYS
        highway_is_drivable = highway_type not in WALK_ONLY_HIGHWAYS
        highway_is_walkable = highway_type not in NO_WALK_HIGHWAYS

        way_node_ids = [int(node_id) for node_id in way.get("nodes", [])]
        for segment_index in range(len(way_node_ids) - 1):
            from_node_id = way_node_ids[segment_index]
            to_node_id = way_node_ids[segment_index + 1]
            if (
                from_node_id == to_node_id
                or from_node_id not in node_coordinates_by_id
                or to_node_id not in node_coordinates_by_id
            ):
                continue
            from_lat, from_lon = node_coordinates_by_id[from_node_id]
            to_lat, to_lon = node_coordinates_by_id[to_node_id]
            segment_length_meters = round(
                max(1.0, haversine_meters(from_lat, from_lon, to_lat, to_lon)), 2
            )
            edge_id = f"e_{way_id}_{segment_index}"

            raw_road_segments.append(
                {
                    "edge_id": edge_id,
                    "from_node_id": from_node_id,
                    "to_node_id": to_node_id,
                    "from_lat": from_lat,
                    "from_lon": from_lon,
                    "to_lat": to_lat,
                    "to_lon": to_lon,
                    "street_name": street_name,
                    "highway_type": highway_type,
                    "length_m": segment_length_meters,
                    "major": is_major_road,
                    "forward_drivable": highway_is_drivable and not oneway_reverse_only,
                    "reverse_drivable": highway_is_drivable and not oneway_forward_only,
                    "walkable": highway_is_walkable,
                }
            )
            undirected_adjacency[from_node_id].append(to_node_id)
            undirected_adjacency[to_node_id].append(from_node_id)

    visited_nodes: set[int] = set()
    largest_connected_component: set[int] = set()
    for start_node_id in undirected_adjacency:
        if start_node_id in visited_nodes:
            continue
        current_component: set[int] = set()
        bfs_queue = deque([start_node_id])
        visited_nodes.add(start_node_id)
        while bfs_queue:
            current_node_id = bfs_queue.popleft()
            current_component.add(current_node_id)
            for neighbor_node_id in undirected_adjacency[current_node_id]:
                if neighbor_node_id not in visited_nodes:
                    visited_nodes.add(neighbor_node_id)
                    bfs_queue.append(neighbor_node_id)
        if len(current_component) > len(largest_connected_component):
            largest_connected_component = current_component

    graph_nodes_output: list[dict[str, Any]] = [
        {
            "id": node_id,
            "lat": round(node_coordinates_by_id[node_id][0], 7),
            "lon": round(node_coordinates_by_id[node_id][1], 7),
        }
        for node_id in sorted(largest_connected_component)
    ]

    graph_edges_output: list[dict[str, Any]] = []
    geojson_features: list[dict[str, Any]] = []

    for segment in raw_road_segments:
        from_node_id = segment["from_node_id"]
        to_node_id = segment["to_node_id"]
        if (
            from_node_id not in largest_connected_component
            or to_node_id not in largest_connected_component
        ):
            continue

        if segment["forward_drivable"] or segment["walkable"]:
            graph_edges_output.append(
                {
                    "edge_id": segment["edge_id"],
                    "from": from_node_id,
                    "to": to_node_id,
                    "street": segment["street_name"],
                    "highway": segment["highway_type"],
                    "length_m": segment["length_m"],
                    "drivable": segment["forward_drivable"],
                    "walkable": segment["walkable"],
                    "major": segment["major"],
                }
            )
        if segment["reverse_drivable"] or segment["walkable"]:
            graph_edges_output.append(
                {
                    "edge_id": segment["edge_id"],
                    "from": to_node_id,
                    "to": from_node_id,
                    "street": segment["street_name"],
                    "highway": segment["highway_type"],
                    "length_m": segment["length_m"],
                    "drivable": segment["reverse_drivable"],
                    "walkable": segment["walkable"],
                    "major": segment["major"],
                }
            )

        geojson_features.append(
            {
                "type": "Feature",
                "geometry": {
                    "type": "LineString",
                    "coordinates": [
                        [round(segment["from_lon"], 7), round(segment["from_lat"], 7)],
                        [round(segment["to_lon"], 7), round(segment["to_lat"], 7)],
                    ],
                },
                "properties": {
                    "edge_id": segment["edge_id"],
                    "street": segment["street_name"],
                    "highway": segment["highway_type"],
                    "major": segment["major"],
                },
            }
        )

    graph_json = {"nodes": graph_nodes_output, "edges": graph_edges_output}
    roads_geojson = {"type": "FeatureCollection", "features": geojson_features}
    return graph_json, roads_geojson


def process_pois(
    raw_pois_response: dict[str, Any],
) -> list[tuple[str, str, str, str, float, float]]:
    seen_osm_ids: set[str] = set()
    poi_rows: list[tuple[str, str, str, str, float, float]] = []

    for element in raw_pois_response.get("elements", []):
        osm_tags = element.get("tags") or {}
        canonical_category = normalize_poi_category(osm_tags)
        if not canonical_category:
            continue

        latitude = element.get("lat")
        longitude = element.get("lon")
        if latitude is None or longitude is None:
            center_point = element.get("center") or {}
            latitude = center_point.get("lat")
            longitude = center_point.get("lon")
        if latitude is None or longitude is None:
            continue

        osm_id = f"{element.get('type', 'node')}/{element.get('id')}"
        if osm_id in seen_osm_ids:
            continue
        seen_osm_ids.add(osm_id)

        street_name = str(osm_tags.get("addr:street") or "").strip()
        display_name = (
            osm_tags.get("name")
            or osm_tags.get("name:pl")
            or osm_tags.get("official_name")
            or osm_tags.get("brand")
            or osm_tags.get("operator")
            or ""
        ).strip()
        if not display_name:
            fallback_label = CATEGORY_FALLBACK_NAMES.get(canonical_category, canonical_category)
            display_name = f"{fallback_label} ({street_name})" if street_name else fallback_label

        poi_rows.append(
            (
                osm_id,
                display_name,
                canonical_category,
                street_name,
                float(latitude),
                float(longitude),
            )
        )

    return poi_rows


def init_sqlite_db(
    database_path: Path, poi_rows: list[tuple[str, str, str, str, float, float]]
) -> int:
    if database_path.exists():
        database_path.unlink()
    for wal_suffix in ("-wal", "-shm"):
        sidecar_path = Path(f"{database_path}{wal_suffix}")
        if sidecar_path.exists():
            sidecar_path.unlink()

    connection = sqlite3.connect(str(database_path))
    try:
        connection.execute("PRAGMA journal_mode=WAL;")
        connection.execute("PRAGMA busy_timeout=5000;")
        connection.execute("PRAGMA foreign_keys=ON;")

        connection.executescript(
            """
            CREATE TABLE IF NOT EXISTS reports (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                raw_text TEXT NOT NULL,
                source_tier TEXT NOT NULL,
                street_norm TEXT,
                cross_street_norm TEXT,
                hazard_type TEXT NOT NULL,
                severity TEXT NOT NULL,
                confidence REAL NOT NULL DEFAULT 0.5,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS blockades (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                edge_ids_json TEXT NOT NULL,
                street_name TEXT NOT NULL,
                hazard_type TEXT NOT NULL,
                radius_m REAL NOT NULL DEFAULT 30.0,
                blocks_foot INTEGER NOT NULL DEFAULT 0,
                blocks_vehicle INTEGER NOT NULL DEFAULT 1,
                status TEXT NOT NULL DEFAULT 'unverified',
                report_ids_json TEXT NOT NULL DEFAULT '[]',
                confirmed_count INTEGER NOT NULL DEFAULT 1,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS pois (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                osm_id TEXT NOT NULL,
                name TEXT NOT NULL,
                category TEXT NOT NULL,
                street TEXT NOT NULL DEFAULT '',
                lat REAL NOT NULL,
                lon REAL NOT NULL
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS pois_fts USING fts5(
                name,
                category,
                street
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS pois_rtree USING rtree(
                id,
                min_lat, max_lat,
                min_lon, max_lon
            );

            CREATE TABLE IF NOT EXISTS routes_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                from_label TEXT NOT NULL,
                to_label TEXT NOT NULL,
                mode TEXT NOT NULL,
                coords_json TEXT NOT NULL,
                instructions_md TEXT NOT NULL,
                avoided_blockade_ids_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL,
                actor TEXT NOT NULL,
                action TEXT NOT NULL,
                params_json TEXT NOT NULL,
                result_summary TEXT NOT NULL,
                prev_hash TEXT NOT NULL,
                entry_hash TEXT NOT NULL
            );
            """
        )

        with connection:
            for osm_id, display_name, category, street_name, latitude, longitude in poi_rows:
                cursor = connection.execute(
                    "INSERT INTO pois (osm_id, name, category, street, lat, lon) VALUES (?, ?, ?, ?, ?, ?)",
                    (osm_id, display_name, category, street_name, latitude, longitude),
                )
                poi_id = cursor.lastrowid
                connection.execute(
                    "INSERT INTO pois_fts (rowid, name, category, street) VALUES (?, ?, ?, ?)",
                    (
                        poi_id,
                        fold_polish_ascii(display_name),
                        category,
                        fold_polish_ascii(street_name),
                    ),
                )
                connection.execute(
                    "INSERT INTO pois_rtree (id, min_lat, max_lat, min_lon, max_lon) VALUES (?, ?, ?, ?, ?)",
                    (poi_id, latitude, latitude, longitude, longitude),
                )

        inserted_poi_count = connection.execute("SELECT COUNT(*) FROM pois").fetchone()[0]
        connection.execute("PRAGMA wal_checkpoint(TRUNCATE);")
        return int(inserted_poi_count)
    finally:
        connection.close()


def setup_tessdata(data_directory: Path) -> None:
    tessdata_directory = data_directory / "tessdata"
    tessdata_directory.mkdir(parents=True, exist_ok=True)

    system_tessdata_directory = Path("/usr/share/tessdata")
    for traineddata_filename in ("eng.traineddata", "osd.traineddata"):
        source_path = system_tessdata_directory / traineddata_filename
        destination_path = tessdata_directory / traineddata_filename
        if source_path.exists() and not destination_path.exists():
            shutil.copy2(source_path, destination_path)

    polish_destination = tessdata_directory / "pol.traineddata"
    if polish_destination.exists() and polish_destination.stat().st_size > 100_000:
        return

    try:
        print(
            "[build_warsaw_data] Downloading pol.traineddata (tessdata_fast)...",
            file=sys.stderr,
        )
        http_request = urllib.request.Request(
            POLISH_TESSDATA_URL,
            headers={"User-Agent": USER_AGENT},
        )
        with urllib.request.urlopen(http_request, timeout=25) as response:
            traineddata_bytes = response.read()
        if len(traineddata_bytes) > 100_000:
            polish_destination.write_bytes(traineddata_bytes)
            print(
                f"[build_warsaw_data] Saved {polish_destination} ({len(traineddata_bytes) // 1024} KB)",
                file=sys.stderr,
            )
    except Exception as error:  # noqa: BLE001
        print(
            f"[build_warsaw_data] Warning: could not download pol.traineddata ({error}); engine will fall back to eng.",
            file=sys.stderr,
        )


def main() -> int:
    argument_parser = argparse.ArgumentParser(
        description="Build offline Warsaw crisis map & SQLite DB"
    )
    argument_parser.add_argument(
        "--offline-fixture",
        action="store_true",
        help="Use built-in central Warsaw fixture instead of querying Overpass API",
    )
    argument_parser.add_argument(
        "--skip-tessdata",
        action="store_true",
        help="Skip optional Tesseract Polish traineddata setup",
    )
    parsed_args = argument_parser.parse_args()

    repo_root = Path(__file__).resolve().parent.parent
    data_directory = repo_root / "data"
    data_directory.mkdir(parents=True, exist_ok=True)
    (data_directory / "backups").mkdir(parents=True, exist_ok=True)

    if parsed_args.offline_fixture:
        print("[build_warsaw_data] Using built-in offline fixture...", file=sys.stderr)
        raw_roads_response, raw_pois_response = offline_fixture_data()
    else:
        try:
            raw_roads_response = fetch_overpass(build_roads_query(CENTRAL_WARSAW_BBOX))
            raw_pois_response = fetch_overpass(build_pois_query(CENTRAL_WARSAW_BBOX))
        except Exception as error:  # noqa: BLE001
            print(
                f"[build_warsaw_data] Overpass download failed ({error}); falling back to offline fixture.",
                file=sys.stderr,
            )
            raw_roads_response, raw_pois_response = offline_fixture_data()

    graph_json, roads_geojson = process_roads(raw_roads_response)
    poi_rows = process_pois(raw_pois_response)

    graph_output_path = data_directory / "warsaw_graph.json"
    geojson_output_path = data_directory / "warsaw_roads.geojson"
    database_output_path = data_directory / "crisis.db"

    graph_output_path.write_text(json.dumps(graph_json, ensure_ascii=False), encoding="utf-8")
    geojson_output_path.write_text(
        json.dumps(roads_geojson, ensure_ascii=False), encoding="utf-8"
    )
    inserted_poi_count = init_sqlite_db(database_output_path, poi_rows)

    if not parsed_args.skip_tessdata:
        setup_tessdata(data_directory)

    print(
        f"[build_warsaw_data] Done: nodes={len(graph_json['nodes'])}, "
        f"directed_edges={len(graph_json['edges'])}, "
        f"geojson_features={len(roads_geojson['features'])}, "
        f"pois={inserted_poi_count}, db={database_output_path}",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
