use anyhow::{Context, Result};
use petgraph::algo::astar;
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::EdgeFiltered;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use strsim::jaro_winkler;

use crate::db::{BlockadeRecord, CrisisDb, PoiRecord};
use crate::polish::{
    bearing_deg, canonical_landmark_category, fold_polish_ascii, haversine_m,
    normalize_street_query, relative_side_pl, strip_street_prefix, turn_action_pl, turn_delta_deg,
};

#[derive(Debug, Clone, Deserialize)]
struct RawGraphFile {
    nodes: Vec<GraphNode>,
    edges: Vec<RawEdge>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GraphNode {
    pub id: i64,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Debug, Clone, Deserialize)]
struct RawEdge {
    edge_id: String,
    from: i64,
    to: i64,
    street: String,
    length_m: f64,
    drivable: bool,
    walkable: bool,
    major: bool,
}

#[derive(Debug, Clone)]
pub struct GraphEdge {
    pub edge_id: String,
    pub street: String,
    pub length_m: f64,
    pub drivable: bool,
    pub walkable: bool,
    pub major: bool,
}

#[derive(Debug, Clone)]
pub struct EdgeMeta {
    pub edge_id: String,
    pub mid_lat: f64,
    pub mid_lon: f64,
    pub street: String,
    pub major: bool,
}

#[derive(Debug, Clone)]
pub struct StreetEntry {
    pub display_name: String,
    pub folded_name: String,
    pub node_indices: Vec<NodeIndex>,
    pub edge_ids: Vec<String>,
    pub is_major: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EndpointInput {
    pub node_id: Option<i64>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub query: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RouteRequest {
    pub from: EndpointInput,
    pub to: EndpointInput,
    #[serde(default = "default_mode")]
    pub mode: String,
}

fn default_mode() -> String {
    "ambulance".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct NearestRequest {
    pub from: EndpointInput,
    pub category: String,
    #[serde(default = "default_mode")]
    pub mode: String,
}

#[derive(Debug, Clone)]
pub struct StepLandmark {
    pub poi_id: i64,
    pub name: String,
    pub side: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedPoint {
    pub node_idx: NodeIndex,
    pub node_id: i64,
    pub lat: f64,
    pub lon: f64,
    pub label: String,
    pub citation: Option<String>,
}

pub struct WarsawGraph {
    pub graph: DiGraph<GraphNode, GraphEdge>,
    pub osm_to_idx: HashMap<i64, NodeIndex>,
    pub edge_meta: HashMap<String, EdgeMeta>,
    pub streets: HashMap<String, StreetEntry>,
    pub node_streets: HashMap<NodeIndex, Vec<String>>,
}

impl WarsawGraph {
    pub fn load_from_file(graph_file_path: &Path) -> Result<Self> {
        let raw_json_content = fs::read_to_string(graph_file_path)
            .with_context(|| format!("read warsaw graph {:?}", graph_file_path))?;
        let parsed_graph_file: RawGraphFile = serde_json::from_str(&raw_json_content)
            .with_context(|| format!("parse {:?}", graph_file_path))?;
        Self::from_raw(parsed_graph_file)
    }

    fn from_raw(parsed_graph_file: RawGraphFile) -> Result<Self> {
        let mut graph = DiGraph::with_capacity(
            parsed_graph_file.nodes.len(),
            parsed_graph_file.edges.len(),
        );
        let mut osm_id_to_node_index = HashMap::with_capacity(parsed_graph_file.nodes.len());

        for graph_node in parsed_graph_file.nodes {
            let osm_node_id = graph_node.id;
            let node_index = graph.add_node(graph_node);
            osm_id_to_node_index.insert(osm_node_id, node_index);
        }

        let mut edge_metadata_by_id: HashMap<String, EdgeMeta> = HashMap::new();
        let mut street_nodes_map: HashMap<String, HashSet<NodeIndex>> = HashMap::new();
        let mut street_edges_map: HashMap<String, HashSet<String>> = HashMap::new();
        let mut street_display_names: HashMap<String, String> = HashMap::new();
        let mut street_major_flags: HashMap<String, bool> = HashMap::new();
        let mut node_to_streets_set: HashMap<NodeIndex, HashSet<String>> = HashMap::new();

        for raw_edge in parsed_graph_file.edges {
            let (Some(&from_node_index), Some(&to_node_index)) = (
                osm_id_to_node_index.get(&raw_edge.from),
                osm_id_to_node_index.get(&raw_edge.to),
            ) else {
                continue;
            };
            let start_node = &graph[from_node_index];
            let end_node = &graph[to_node_index];
            let midpoint_latitude = (start_node.lat + end_node.lat) * 0.5;
            let midpoint_longitude = (start_node.lon + end_node.lon) * 0.5;

            edge_metadata_by_id
                .entry(raw_edge.edge_id.clone())
                .or_insert_with(|| EdgeMeta {
                    edge_id: raw_edge.edge_id.clone(),
                    mid_lat: midpoint_latitude,
                    mid_lon: midpoint_longitude,
                    street: raw_edge.street.clone(),
                    major: raw_edge.major,
                });

            let folded_street_name = fold_polish_ascii(&raw_edge.street);
            if !folded_street_name.is_empty() && !folded_street_name.starts_with("droga (") {
                street_display_names
                    .entry(folded_street_name.clone())
                    .or_insert_with(|| raw_edge.street.clone());
                let is_major_entry = street_major_flags
                    .entry(folded_street_name.clone())
                    .or_insert(false);
                *is_major_entry = *is_major_entry || raw_edge.major;

                let street_node_set = street_nodes_map
                    .entry(folded_street_name.clone())
                    .or_default();
                street_node_set.insert(from_node_index);
                street_node_set.insert(to_node_index);

                street_edges_map
                    .entry(folded_street_name)
                    .or_default()
                    .insert(raw_edge.edge_id.clone());

                node_to_streets_set
                    .entry(from_node_index)
                    .or_default()
                    .insert(raw_edge.street.clone());
                node_to_streets_set
                    .entry(to_node_index)
                    .or_default()
                    .insert(raw_edge.street.clone());
            }

            graph.add_edge(
                from_node_index,
                to_node_index,
                GraphEdge {
                    edge_id: raw_edge.edge_id,
                    street: raw_edge.street,
                    length_m: raw_edge.length_m,
                    drivable: raw_edge.drivable,
                    walkable: raw_edge.walkable,
                    major: raw_edge.major,
                },
            );
        }

        let mut streets = HashMap::with_capacity(street_display_names.len());
        for (folded_name, display_name) in street_display_names {
            let mut node_indices: Vec<NodeIndex> = street_nodes_map
                .remove(&folded_name)
                .unwrap_or_default()
                .into_iter()
                .collect();
            node_indices.sort_by_key(|node_index| node_index.index());

            let mut edge_ids: Vec<String> = street_edges_map
                .remove(&folded_name)
                .unwrap_or_default()
                .into_iter()
                .collect();
            edge_ids.sort();

            let is_major = street_major_flags
                .get(&folded_name)
                .copied()
                .unwrap_or(false);
            streets.insert(
                folded_name.clone(),
                StreetEntry {
                    display_name,
                    folded_name,
                    node_indices,
                    edge_ids,
                    is_major,
                },
            );
        }

        let node_streets = node_to_streets_set
            .into_iter()
            .map(|(node_index, street_set)| {
                let mut sorted_streets: Vec<String> = street_set.into_iter().collect();
                sorted_streets.sort();
                (node_index, sorted_streets)
            })
            .collect();

        Ok(Self {
            graph,
            osm_to_idx: osm_id_to_node_index,
            edge_meta: edge_metadata_by_id,
            streets,
            node_streets,
        })
    }

    pub fn nearest_node(&self, target_latitude: f64, target_longitude: f64) -> Option<NodeIndex> {
        let mut closest_node: Option<(NodeIndex, f64)> = None;
        for node_index in self.graph.node_indices() {
            let graph_node = &self.graph[node_index];
            let distance_meters =
                haversine_m(target_latitude, target_longitude, graph_node.lat, graph_node.lon);
            if closest_node
                .as_ref()
                .map(|(_, best_distance)| distance_meters < *best_distance)
                .unwrap_or(true)
            {
                closest_node = Some((node_index, distance_meters));
            }
        }
        closest_node.map(|(node_index, _)| node_index)
    }

    pub fn describe_node_location(&self, node_index: NodeIndex) -> String {
        if let Some(touching_streets) = self.node_streets.get(&node_index) {
            if touching_streets.len() >= 2 {
                return format!("{} / {}", touching_streets[0], touching_streets[1]);
            }
            if let Some(first_street) = touching_streets.first() {
                return first_street.clone();
            }
        }
        let graph_node = &self.graph[node_index];
        format!("{:.5}, {:.5}", graph_node.lat, graph_node.lon)
    }

    pub fn match_street_candidates(
        &self,
        raw_query: &str,
        max_results: usize,
    ) -> Vec<(&StreetEntry, f64)> {
        let query_variants = normalize_street_query(raw_query);
        if query_variants.is_empty() {
            return Vec::new();
        }
        let original_is_multiword = query_variants[0].contains(' ');

        let mut scored_streets: Vec<(&StreetEntry, f64)> = Vec::new();
        for street_entry in self.streets.values() {
            let target_street = &street_entry.folded_name;
            let target_stripped = strip_street_prefix(target_street);
            let target_words: Vec<&str> = target_stripped.split_whitespace().collect();
            let mut best_similarity = 0.0f64;

            for query_variant in &query_variants {
                // A single-word fallback derived from a multi-word query (e.g. "narodowy" from
                // "Stadion Narodowy") must never outscore an exact POI landmark match.
                let variant_cap = if original_is_multiword && !query_variant.contains(' ') {
                    0.82
                } else {
                    1.0
                };
                if target_street == query_variant || target_stripped == query_variant {
                    best_similarity = best_similarity.max(1.0_f64.min(variant_cap));
                    if best_similarity >= 1.0 {
                        break;
                    }
                } else if target_stripped.starts_with(query_variant) && query_variant.len() >= 4 {
                    best_similarity = best_similarity.max(0.95_f64.min(variant_cap));
                } else if target_stripped.contains(query_variant) && query_variant.len() >= 4 {
                    best_similarity = best_similarity.max(0.92_f64.min(variant_cap));
                } else if target_words.iter().any(|word| *word == query_variant)
                    && query_variant.len() >= 4
                {
                    best_similarity = best_similarity.max(0.93_f64.min(variant_cap));
                } else {
                    let full_similarity = jaro_winkler(target_stripped, query_variant);
                    let best_word_similarity = if !query_variant.contains(' ') {
                        target_words
                            .iter()
                            .map(|word| jaro_winkler(word, query_variant))
                            .fold(0.0f64, f64::max)
                    } else {
                        0.0
                    };
                    let score = full_similarity.max(best_word_similarity * 0.96);
                    best_similarity = best_similarity.max(score.min(variant_cap));
                }
            }

            if best_similarity >= 0.72 {
                scored_streets.push((street_entry, best_similarity));
            }
        }

        scored_streets.sort_by(|left, right| {
            right
                .1
                .partial_cmp(&left.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| right.0.node_indices.len().cmp(&left.0.node_indices.len()))
        });
        scored_streets.truncate(max_results);
        scored_streets
    }

    fn sample_cross_streets(&self, street_entry: &StreetEntry, max_count: usize) -> Vec<String> {
        let mut seen_cross_streets = HashSet::new();
        let mut cross_streets = Vec::new();
        for node_index in &street_entry.node_indices {
            if let Some(touching_streets) = self.node_streets.get(node_index) {
                for street_name in touching_streets {
                    if fold_polish_ascii(street_name) != street_entry.folded_name
                        && seen_cross_streets.insert(street_name.clone())
                    {
                        cross_streets.push(street_name.clone());
                        if cross_streets.len() >= max_count {
                            return cross_streets;
                        }
                    }
                }
            }
        }
        cross_streets
    }

    fn street_edges_near(
        &self,
        street_entry: &StreetEntry,
        center_latitude: f64,
        center_longitude: f64,
        radius_meters: f64,
    ) -> Vec<String> {
        let mut nearby_edges: Vec<(String, f64)> = street_entry
            .edge_ids
            .iter()
            .filter_map(|edge_id| {
                self.edge_meta.get(edge_id).map(|metadata| {
                    let distance_meters = haversine_m(
                        center_latitude,
                        center_longitude,
                        metadata.mid_lat,
                        metadata.mid_lon,
                    );
                    (edge_id.clone(), distance_meters)
                })
            })
            .filter(|(_, distance_meters)| *distance_meters <= radius_meters)
            .collect();
        nearby_edges.sort_by(|left, right| {
            left.1
                .partial_cmp(&right.1)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if !nearby_edges.is_empty() {
            return nearby_edges
                .into_iter()
                .map(|(edge_id, _)| edge_id)
                .collect();
        }

        let mut fallback_edges: Vec<(String, f64)> = street_entry
            .edge_ids
            .iter()
            .filter_map(|edge_id| {
                self.edge_meta.get(edge_id).map(|metadata| {
                    (
                        edge_id.clone(),
                        haversine_m(
                            center_latitude,
                            center_longitude,
                            metadata.mid_lat,
                            metadata.mid_lon,
                        ),
                    )
                })
            })
            .collect();
        fallback_edges.sort_by(|left, right| {
            left.1
                .partial_cmp(&right.1)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        fallback_edges
            .into_iter()
            .take(2)
            .map(|(edge_id, _)| edge_id)
            .collect()
    }

    pub fn geocode(
        &self,
        database: &CrisisDb,
        street_query: &str,
        cross_street_query: Option<&str>,
    ) -> Result<Value> {
        let street_candidates = self.match_street_candidates(street_query, 5);
        let no_cross = cross_street_query
            .map(|value| value.trim().is_empty())
            .unwrap_or(true);
        let strong_street = street_candidates
            .first()
            .map(|(_, sim)| *sim >= 0.90)
            .unwrap_or(false);

        // Named landmarks (e.g. "Stadion Narodowy", "Pałac Kultury") are POIs, not streets:
        // check FTS5 before accepting a weak fuzzy street match like "Rondo Sprawiedliwych...".
        if no_cross && !strong_street {
            if let Ok(matching_pois) = database.search_pois_fts(street_query, None, 5) {
                if let Some(best_poi) = matching_pois.into_iter().next() {
                    if let Some(node_index) = self.nearest_node(best_poi.lat, best_poi.lon) {
                        let resolved_node = &self.graph[node_index];
                        let street_label = if !best_poi.street.trim().is_empty() {
                            best_poi.street.clone()
                        } else {
                            self.describe_node_location(node_index)
                        };
                        let citation = format!("[OSM POI #{}: {} ({})]", best_poi.id, best_poi.name, best_poi.category);
                        return Ok(json!({
                            "found": true,
                            "ambiguous": false,
                            "street": street_label,
                            "poi_name": best_poi.name,
                            "citation": citation,
                            "cross_street": Value::Null,
                            "node_id": resolved_node.id,
                            "lat": resolved_node.lat,
                            "lon": resolved_node.lon,
                            "is_major_road": false,
                            "confidence": 0.95,
                            "match_type": "poi_landmark",
                            "edge_ids": [],
                            "nearby_landmarks": [{
                                "citation": citation,
                                "category": best_poi.category,
                                "distance_m": 0.0
                            }]
                        }));
                    }
                }
            }
        }

        if street_candidates.is_empty() || street_candidates[0].1 < 0.80 {
            return Ok(json!({
                "found": false,
                "error": format!("Nie znaleziono ulicy ani obiektu pasującego do '{}'. Podaj nazwę ulicy lub pobliski punkt orientacyjny.", street_query),
                "candidates": []
            }));
        }

        let (best_street, best_similarity) = street_candidates[0];

        if cross_street_query
            .map(|value| value.trim().is_empty())
            .unwrap_or(true)
            && best_similarity < 0.94
            && street_candidates.len() >= 2
            && (best_similarity - street_candidates[1].1) < 0.05
        {
            let candidate_items: Vec<Value> = street_candidates
                .iter()
                .take(3)
                .map(|(candidate_street, similarity)| {
                    json!({
                        "street": candidate_street.display_name,
                        "score": (similarity * 100.0).round() / 100.0,
                        "is_major_road": candidate_street.is_major,
                        "cross_streets": self.sample_cross_streets(candidate_street, 3)
                    })
                })
                .collect();
            return Ok(json!({
                "found": false,
                "ambiguous": true,
                "message": "Kilka ulic pasuje do zapytania — dopytaj operatora, o którą dokładnie chodzi.",
                "candidates": candidate_items
            }));
        }

        let (resolved_node_index, matched_cross_street, match_type) =
            if let Some(cross_query) = cross_street_query.filter(|value| !value.trim().is_empty()) {
                let cross_street_candidates = self.match_street_candidates(cross_query, 3);
                if cross_street_candidates.is_empty() {
                    let midpoint_node = best_street.node_indices[best_street.node_indices.len() / 2];
                    (midpoint_node, None, "street_midpoint_cross_not_found")
                } else {
                    let mut intersection_match: Option<(NodeIndex, &StreetEntry, f64)> = None;
                    for (primary_candidate, _) in street_candidates.iter().take(2) {
                        let primary_node_set: HashSet<NodeIndex> =
                            primary_candidate.node_indices.iter().copied().collect();
                        for (cross_candidate, _) in cross_street_candidates.iter().take(2) {
                            if primary_candidate.folded_name == cross_candidate.folded_name {
                                continue;
                            }
                            if let Some(&shared_node_index) = cross_candidate
                                .node_indices
                                .iter()
                                .find(|node_index| primary_node_set.contains(node_index))
                            {
                                intersection_match = Some((shared_node_index, cross_candidate, 0.0));
                                break;
                            }
                            let mut closest_pair: Option<(NodeIndex, f64)> = None;
                            for &primary_node_idx in &primary_candidate.node_indices {
                                let primary_point = &self.graph[primary_node_idx];
                                for &cross_node_idx in &cross_candidate.node_indices {
                                    let cross_point = &self.graph[cross_node_idx];
                                    let separation_meters = haversine_m(
                                        primary_point.lat,
                                        primary_point.lon,
                                        cross_point.lat,
                                        cross_point.lon,
                                    );
                                    if separation_meters <= 65.0
                                        && closest_pair
                                            .as_ref()
                                            .map(|(_, best_sep)| separation_meters < *best_sep)
                                            .unwrap_or(true)
                                    {
                                        closest_pair = Some((primary_node_idx, separation_meters));
                                    }
                                }
                            }
                            if let Some((primary_node_idx, separation_meters)) = closest_pair {
                                intersection_match =
                                    Some((primary_node_idx, cross_candidate, separation_meters));
                                break;
                            }
                        }
                        if intersection_match.is_some() {
                            break;
                        }
                    }
                    if let Some((node_idx, cross_street_entry, separation_meters)) =
                        intersection_match
                    {
                        let kind = if separation_meters == 0.0 {
                            "exact_intersection"
                        } else {
                            "nearby_intersection"
                        };
                        (node_idx, Some(cross_street_entry.display_name.clone()), kind)
                    } else {
                        let midpoint_node =
                            best_street.node_indices[best_street.node_indices.len() / 2];
                        (
                            midpoint_node,
                            Some(cross_street_candidates[0].0.display_name.clone()),
                            "street_midpoint_no_intersection",
                        )
                    }
                }
            } else {
                let midpoint_node = best_street.node_indices[best_street.node_indices.len() / 2];
                (midpoint_node, None, "street_midpoint")
            };

        let resolved_node = &self.graph[resolved_node_index];
        let nearby_edge_ids =
            self.street_edges_near(best_street, resolved_node.lat, resolved_node.lon, 75.0);
        let nearby_pois = database.pois_in_bbox(
            resolved_node.lat - 0.0011,
            resolved_node.lat + 0.0011,
            resolved_node.lon - 0.0018,
            resolved_node.lon + 0.0018,
            None,
        )?;
        let mut sorted_pois: Vec<(PoiRecord, f64)> = nearby_pois
            .into_iter()
            .map(|poi| {
                let distance_meters =
                    haversine_m(resolved_node.lat, resolved_node.lon, poi.lat, poi.lon);
                (poi, distance_meters)
            })
            .collect();
        sorted_pois.sort_by(|left, right| {
            left.1
                .partial_cmp(&right.1)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let nearby_landmarks: Vec<Value> = sorted_pois
            .into_iter()
            .take(2)
            .map(|(poi, distance_meters)| {
                json!({
                    "citation": format!("[OSM POI #{}: {}]", poi.id, poi.name),
                    "category": poi.category,
                    "distance_m": distance_meters.round()
                })
            })
            .collect();

        let capped_edge_ids: Vec<&String> = nearby_edge_ids.iter().take(6).collect();

        Ok(json!({
            "found": true,
            "ambiguous": false,
            "match_type": match_type,
            "confidence": (best_similarity * 100.0).round() / 100.0,
            "street": best_street.display_name,
            "cross_street": matched_cross_street,
            "node_id": resolved_node.id,
            "lat": (resolved_node.lat * 1_000_000.0).round() / 1_000_000.0,
            "lon": (resolved_node.lon * 1_000_000.0).round() / 1_000_000.0,
            "is_major_road": best_street.is_major,
            "edge_ids": capped_edge_ids,
            "nearby_landmarks": nearby_landmarks
        }))
    }

    pub fn compute_edges_in_radius(
        &self,
        center_latitude: f64,
        center_longitude: f64,
        radius_meters: f64,
        street_filter: Option<&str>,
    ) -> Vec<String> {
        let folded_street_filter = street_filter.map(fold_polish_ascii);
        let mut affected_edge_ids: Vec<String> = self
            .edge_meta
            .values()
            .filter(|edge_metadata| {
                if let Some(ref target_street) = folded_street_filter {
                    if !target_street.is_empty()
                        && fold_polish_ascii(&edge_metadata.street) != *target_street
                    {
                        return false;
                    }
                }
                haversine_m(
                    center_latitude,
                    center_longitude,
                    edge_metadata.mid_lat,
                    edge_metadata.mid_lon,
                ) <= radius_meters
            })
            .map(|edge_metadata| edge_metadata.edge_id.clone())
            .collect();
        affected_edge_ids.sort();
        affected_edge_ids
    }

    pub fn is_any_edge_major(&self, edge_ids: &[String], street_name: &str) -> bool {
        if edge_ids.iter().any(|edge_id| {
            self.edge_meta
                .get(edge_id)
                .map(|metadata| metadata.major)
                .unwrap_or(false)
        }) {
            return true;
        }
        let folded_street = fold_polish_ascii(street_name);
        self.streets
            .get(&folded_street)
            .map(|street_entry| street_entry.is_major)
            .unwrap_or(false)
    }

    pub fn resolve_endpoint(
        &self,
        database: &CrisisDb,
        endpoint_input: &EndpointInput,
    ) -> Result<ResolvedPoint> {
        if let Some(osm_node_id) = endpoint_input.node_id {
            if let Some(&node_index) = self.osm_to_idx.get(&osm_node_id) {
                let graph_node = &self.graph[node_index];
                return Ok(ResolvedPoint {
                    node_idx: node_index,
                    node_id: graph_node.id,
                    lat: graph_node.lat,
                    lon: graph_node.lon,
                    label: self.describe_node_location(node_index),
                    citation: None,
                });
            }
            anyhow::bail!("node_id {osm_node_id} not found in Warsaw graph");
        }

        if let (Some(latitude), Some(longitude)) = (endpoint_input.lat, endpoint_input.lon) {
            let nearest_index = self
                .nearest_node(latitude, longitude)
                .context("graph has no nodes")?;
            let graph_node = &self.graph[nearest_index];
            return Ok(ResolvedPoint {
                node_idx: nearest_index,
                node_id: graph_node.id,
                lat: graph_node.lat,
                lon: graph_node.lon,
                label: self.describe_node_location(nearest_index),
                citation: None,
            });
        }

        let query_text = endpoint_input
            .query
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .context("Endpoint requires node_id, (lat, lon), or query")?;

        for separator in ["/", " przy ", " rog ", " róg ", " & ", " i "] {
            if let Some((street_part, cross_part)) = query_text.split_once(separator) {
                let geocode_result =
                    self.geocode(database, street_part.trim(), Some(cross_part.trim()))?;
                if geocode_result.get("found").and_then(|value| value.as_bool()) == Some(true) {
                    let osm_node_id = geocode_result["node_id"]
                        .as_i64()
                        .context("geocode missing node_id")?;
                    let node_index = self.osm_to_idx[&osm_node_id];
                    let graph_node = &self.graph[node_index];
                    return Ok(ResolvedPoint {
                        node_idx: node_index,
                        node_id: graph_node.id,
                        lat: graph_node.lat,
                        lon: graph_node.lon,
                        label: query_text.to_string(),
                        citation: None,
                    });
                }
            }
        }

        let street_candidates = self.match_street_candidates(query_text, 2);
        let has_strong_street_match = street_candidates
            .first()
            .map(|(_, similarity)| *similarity >= 0.90)
            .unwrap_or(false);
        if !has_strong_street_match {
            let matching_pois = database.search_pois_fts(query_text, None, 5)?;
            if let Some(best_poi) = matching_pois.into_iter().next() {
                if let Some(node_index) = self.nearest_node(best_poi.lat, best_poi.lon) {
                    let graph_node = &self.graph[node_index];
                    return Ok(ResolvedPoint {
                        node_idx: node_index,
                        node_id: graph_node.id,
                        lat: graph_node.lat,
                        lon: graph_node.lon,
                        label: best_poi.name.clone(),
                        citation: Some(format!("[OSM POI #{}: {}]", best_poi.id, best_poi.name)),
                    });
                }
            }
        }

        let geocode_result = self.geocode(database, query_text, None)?;
        if geocode_result.get("found").and_then(|value| value.as_bool()) == Some(true) {
            let osm_node_id = geocode_result["node_id"]
                .as_i64()
                .context("geocode missing node_id")?;
            let node_index = self.osm_to_idx[&osm_node_id];
            let graph_node = &self.graph[node_index];
            return Ok(ResolvedPoint {
                node_idx: node_index,
                node_id: graph_node.id,
                lat: graph_node.lat,
                lon: graph_node.lon,
                label: geocode_result["street"]
                    .as_str()
                    .unwrap_or(query_text)
                    .to_string(),
                citation: None,
            });
        }

        let fallback_pois = database.search_pois_fts(query_text, None, 3)?;
        if let Some(best_poi) = fallback_pois.into_iter().next() {
            if let Some(node_index) = self.nearest_node(best_poi.lat, best_poi.lon) {
                let graph_node = &self.graph[node_index];
                return Ok(ResolvedPoint {
                    node_idx: node_index,
                    node_id: graph_node.id,
                    lat: graph_node.lat,
                    lon: graph_node.lon,
                    label: best_poi.name.clone(),
                    citation: Some(format!("[OSM POI #{}: {}]", best_poi.id, best_poi.name)),
                });
            }
        }

        anyhow::bail!("Could not resolve location '{}'", query_text)
    }

    pub(crate) fn build_blocked_edge_map(
        &self,
        active_blockades: &[BlockadeRecord],
        travel_mode: &str,
    ) -> HashMap<String, i64> {
        let is_pedestrian_mode = travel_mode.eq_ignore_ascii_case("foot");
        let mut blocked_edge_to_blockade_id = HashMap::new();
        for blockade in active_blockades {
            if blockade.status == "cleared" {
                continue;
            }
            let blocks_current_mode = if is_pedestrian_mode {
                blockade.blocks_foot
            } else {
                blockade.blocks_vehicle
            };
            if !blocks_current_mode {
                continue;
            }
            for edge_id in &blockade.edge_ids {
                blocked_edge_to_blockade_id
                    .entry(edge_id.clone())
                    .or_insert(blockade.id);
            }
        }
        blocked_edge_to_blockade_id
    }

    fn is_area_hazard_with_soft_buffer(hazard_type: &str, radius_meters: f64) -> bool {
        let normalized = hazard_type.to_ascii_lowercase();
        radius_meters >= 50.0
            || matches!(
                normalized.as_str(),
                "fire"
                    | "pozar"
                    | "gas_leak"
                    | "explosion"
                    | "downed_powerline"
                    | "powerline"
                    | "chemical"
            )
    }

    fn build_soft_danger_multipliers(
        &self,
        active_blockades: &[BlockadeRecord],
        blocked_edge_to_blockade_id: &HashMap<String, i64>,
    ) -> HashMap<String, f64> {
        const SOFT_BUFFER_RISK_MULTIPLIER: f64 = 2.5;
        let mut edge_risk_multipliers: HashMap<String, f64> = HashMap::new();

        for blockade in active_blockades {
            if blockade.status == "cleared"
                || !Self::is_area_hazard_with_soft_buffer(&blockade.hazard_type, blockade.radius_m)
            {
                continue;
            }

            let mut sum_latitude = 0.0;
            let mut sum_longitude = 0.0;
            let mut matched_edges_count = 0usize;
            for edge_id in &blockade.edge_ids {
                if let Some(edge_metadata) = self.edge_meta.get(edge_id) {
                    sum_latitude += edge_metadata.mid_lat;
                    sum_longitude += edge_metadata.mid_lon;
                    matched_edges_count += 1;
                }
            }
            if matched_edges_count == 0 {
                continue;
            }

            let center_latitude = sum_latitude / (matched_edges_count as f64);
            let center_longitude = sum_longitude / (matched_edges_count as f64);
            let outer_buffer_meters = (blockade.radius_m * 2.0).max(120.0);
            let latitude_delta = outer_buffer_meters / 111_320.0;
            let longitude_delta = outer_buffer_meters / 68_150.0;

            for edge_metadata in self.edge_meta.values() {
                if blocked_edge_to_blockade_id.contains_key(&edge_metadata.edge_id) {
                    continue;
                }
                if (edge_metadata.mid_lat - center_latitude).abs() > latitude_delta
                    || (edge_metadata.mid_lon - center_longitude).abs() > longitude_delta
                {
                    continue;
                }
                let distance_meters = haversine_m(
                    center_latitude,
                    center_longitude,
                    edge_metadata.mid_lat,
                    edge_metadata.mid_lon,
                );
                if distance_meters <= outer_buffer_meters {
                    let current_multiplier = edge_risk_multipliers
                        .entry(edge_metadata.edge_id.clone())
                        .or_insert(1.0);
                    if *current_multiplier < SOFT_BUFFER_RISK_MULTIPLIER {
                        *current_multiplier = SOFT_BUFFER_RISK_MULTIPLIER;
                    }
                }
            }
        }

        edge_risk_multipliers
    }

    fn edge_passable_for_mode(edge: &GraphEdge, travel_mode: &str) -> bool {
        if travel_mode.eq_ignore_ascii_case("foot") {
            edge.walkable
        } else {
            edge.drivable
        }
    }

    pub(crate) fn edge_cost_for_mode(
        edge: &GraphEdge,
        travel_mode: &str,
        edge_cost_multipliers: &HashMap<String, f64>,
    ) -> f64 {
        let base_cost = if travel_mode.eq_ignore_ascii_case("ambulance") && !edge.major {
            edge.length_m * 1.15
        } else {
            edge.length_m
        };
        let risk_or_penalty_multiplier = edge_cost_multipliers
            .get(&edge.edge_id)
            .copied()
            .unwrap_or(1.0);
        base_cost * risk_or_penalty_multiplier
    }

    fn run_shortest_path(
        &self,
        start_node_index: NodeIndex,
        goal_node_index: NodeIndex,
        travel_mode: &str,
        blocked_edge_to_blockade_id: &HashMap<String, i64>,
        edge_cost_multipliers: &HashMap<String, f64>,
    ) -> Option<(f64, Vec<NodeIndex>)> {
        let filtered_graph = EdgeFiltered::from_fn(&self.graph, |edge_ref| {
            let edge_weight = edge_ref.weight();
            Self::edge_passable_for_mode(edge_weight, travel_mode)
                && !blocked_edge_to_blockade_id.contains_key(&edge_weight.edge_id)
        });
        astar(
            &filtered_graph,
            start_node_index,
            |node_index| node_index == goal_node_index,
            |edge_ref| {
                Self::edge_cost_for_mode(edge_ref.weight(), travel_mode, edge_cost_multipliers)
            },
            |_| 0.0,
        )
    }

    fn reconstruct_segments(
        &self,
        route_node_indices: &[NodeIndex],
        travel_mode: &str,
        blocked_edge_to_blockade_id: &HashMap<String, i64>,
        edge_cost_multipliers: &HashMap<String, f64>,
    ) -> Vec<(NodeIndex, NodeIndex, GraphEdge)> {
        let mut traversed_segments: Vec<(NodeIndex, NodeIndex, GraphEdge)> = Vec::new();
        for node_pair in route_node_indices.windows(2) {
            let from_node_index = node_pair[0];
            let to_node_index = node_pair[1];
            let best_connecting_edge = self
                .graph
                .edges_connecting(from_node_index, to_node_index)
                .filter(|edge_ref| {
                    let edge_weight = edge_ref.weight();
                    Self::edge_passable_for_mode(edge_weight, travel_mode)
                        && !blocked_edge_to_blockade_id.contains_key(&edge_weight.edge_id)
                })
                .min_by(|left_edge, right_edge| {
                    Self::edge_cost_for_mode(
                        left_edge.weight(),
                        travel_mode,
                        edge_cost_multipliers,
                    )
                    .partial_cmp(&Self::edge_cost_for_mode(
                        right_edge.weight(),
                        travel_mode,
                        edge_cost_multipliers,
                    ))
                    .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|edge_ref| edge_ref.weight().clone());
            if let Some(edge) = best_connecting_edge {
                traversed_segments.push((from_node_index, to_node_index, edge));
            }
        }
        traversed_segments
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_disjoint_backup_route(
        &self,
        start_node_index: NodeIndex,
        goal_node_index: NodeIndex,
        travel_mode: &str,
        speed_meters_per_minute: f64,
        blocked_edge_to_blockade_id: &HashMap<String, i64>,
        soft_danger_multipliers: &HashMap<String, f64>,
        primary_segments: &[(NodeIndex, NodeIndex, GraphEdge)],
    ) -> Option<Value> {
        if primary_segments.is_empty() {
            return None;
        }
        const PRIMARY_EDGE_PENALTY: f64 = 3.0;
        let mut penalized_multipliers = soft_danger_multipliers.clone();
        let mut primary_edge_ids: HashSet<String> = HashSet::with_capacity(primary_segments.len());

        for (_, _, primary_edge) in primary_segments {
            primary_edge_ids.insert(primary_edge.edge_id.clone());
            let multiplier_entry = penalized_multipliers
                .entry(primary_edge.edge_id.clone())
                .or_insert(1.0);
            *multiplier_entry *= PRIMARY_EDGE_PENALTY;
        }

        let (_, backup_node_indices) = self.run_shortest_path(
            start_node_index,
            goal_node_index,
            travel_mode,
            blocked_edge_to_blockade_id,
            &penalized_multipliers,
        )?;

        let backup_segments = self.reconstruct_segments(
            &backup_node_indices,
            travel_mode,
            blocked_edge_to_blockade_id,
            &penalized_multipliers,
        );
        if backup_segments.is_empty() {
            return None;
        }

        let mut backup_distance_meters = 0.0f64;
        let mut shared_distance_meters = 0.0f64;
        let mut corridor_streets: Vec<String> = Vec::new();

        for (_, _, segment_edge) in &backup_segments {
            backup_distance_meters += segment_edge.length_m;
            if primary_edge_ids.contains(&segment_edge.edge_id) {
                shared_distance_meters += segment_edge.length_m;
            }
            if !segment_edge.street.starts_with("Droga (") {
                let same_as_last = corridor_streets
                    .last()
                    .map(|last_street| {
                        fold_polish_ascii(last_street) == fold_polish_ascii(&segment_edge.street)
                    })
                    .unwrap_or(false);
                if !same_as_last {
                    corridor_streets.push(segment_edge.street.clone());
                }
            }
        }

        let overlap_ratio = shared_distance_meters / backup_distance_meters.max(1.0);
        if overlap_ratio >= 0.80 {
            return None;
        }

        let rounded_backup_meters = backup_distance_meters.round();
        let backup_minutes =
            ((backup_distance_meters / speed_meters_per_minute) * 10.0).round() / 10.0;
        let key_streets: Vec<String> = corridor_streets.into_iter().take(4).collect();
        let streets_joined = key_streets.join(" -> ");

        Some(json!({
            "total_distance_m": rounded_backup_meters,
            "estimated_minutes": backup_minutes,
            "via_streets": key_streets,
            "summary_pl": format!(
                "Plan B ({:.0} m, ~{:.1} min): {}",
                rounded_backup_meters, backup_minutes, streets_joined
            )
        }))
    }

    fn pick_landmark_near(
        &self,
        database: &CrisisDb,
        previous_latitude: f64,
        previous_longitude: f64,
        turn_latitude: f64,
        turn_longitude: f64,
    ) -> Option<StepLandmark> {
        let nearby_pois = database
            .pois_in_bbox(
                turn_latitude - 0.00045,
                turn_latitude + 0.00045,
                turn_longitude - 0.00070,
                turn_longitude + 0.00070,
                None,
            )
            .ok()?;

        let landmark_priority = |category: &str| -> i32 {
            match category {
                "metro_station" => 10,
                "tram_stop" => 9,
                "hospital" => 8,
                "pharmacy" => 7,
                "church" => 6,
                "convenience" | "supermarket" => 5,
                "park" => 4,
                "bus_stop" => 3,
                "school" | "police" | "fire_station" => 3,
                _ => 1,
            }
        };

        let mut best_landmark: Option<(StepLandmark, i32, f64)> = None;
        for poi in nearby_pois {
            let distance_meters = haversine_m(turn_latitude, turn_longitude, poi.lat, poi.lon);
            if distance_meters > 55.0 {
                continue;
            }
            let priority_score = landmark_priority(&poi.category);
            let relative_side = relative_side_pl(
                previous_latitude,
                previous_longitude,
                turn_latitude,
                turn_longitude,
                poi.lat,
                poi.lon,
            );
            let candidate_landmark = StepLandmark {
                poi_id: poi.id,
                name: poi.name,
                side: relative_side.to_string(),
            };
            let is_better = match &best_landmark {
                None => true,
                Some((_, best_priority, best_distance)) => {
                    priority_score > *best_priority
                        || (priority_score == *best_priority && distance_meters < *best_distance)
                }
            };
            if is_better {
                best_landmark = Some((candidate_landmark, priority_score, distance_meters));
            }
        }
        best_landmark.map(|(landmark, _, _)| landmark)
    }

    fn compute_route_internal(
        &self,
        database: &CrisisDb,
        start_point: &ResolvedPoint,
        goal_point: &ResolvedPoint,
        travel_mode: &str,
        params_json: &str,
        max_utf8_bytes: usize,
    ) -> Result<Value> {
        let active_blockades = database.list_blockades(false)?;
        let blocked_edge_to_blockade_id =
            self.build_blocked_edge_map(&active_blockades, travel_mode);
        let soft_danger_multipliers =
            self.build_soft_danger_multipliers(&active_blockades, &blocked_edge_to_blockade_id);

        let no_blockades = HashMap::new();
        let no_multipliers = HashMap::new();
        let baseline_path = self.run_shortest_path(
            start_point.node_idx,
            goal_point.node_idx,
            travel_mode,
            &no_blockades,
            &no_multipliers,
        );
        let mut avoided_blockade_id_set: HashSet<i64> = HashSet::new();
        if let Some((_, baseline_nodes)) = &baseline_path {
            for node_pair in baseline_nodes.windows(2) {
                for edge_ref in self.graph.edges_connecting(node_pair[0], node_pair[1]) {
                    if let Some(&blockade_id) =
                        blocked_edge_to_blockade_id.get(&edge_ref.weight().edge_id)
                    {
                        avoided_blockade_id_set.insert(blockade_id);
                    }
                }
            }
        }

        let Some((_, route_node_indices)) = self.run_shortest_path(
            start_point.node_idx,
            goal_point.node_idx,
            travel_mode,
            &blocked_edge_to_blockade_id,
            &soft_danger_multipliers,
        ) else {
            return Ok(json!({
                "found": false,
                "error": format!(
                    "Brak przejezdnej trasy ({travel_mode}) z '{}' do '{}' z powodu aktywnych blokad.",
                    start_point.label, goal_point.label
                ),
                "active_blockades_count": active_blockades.len()
            }));
        };

        let traversed_segments = self.reconstruct_segments(
            &route_node_indices,
            travel_mode,
            &blocked_edge_to_blockade_id,
            &soft_danger_multipliers,
        );
        let soft_buffer_zones_active = !soft_danger_multipliers.is_empty();

        let polyline_coordinates: Vec<[f64; 2]> = route_node_indices
            .iter()
            .map(|&node_index| {
                let graph_node = &self.graph[node_index];
                [
                    (graph_node.lat * 1_000_000.0).round() / 1_000_000.0,
                    (graph_node.lon * 1_000_000.0).round() / 1_000_000.0,
                ]
            })
            .collect();

        struct StreetLeg {
            street_name: String,
            distance_meters: f64,
            first_from_index: NodeIndex,
            first_to_index: NodeIndex,
            last_from_index: NodeIndex,
            last_to_index: NodeIndex,
        }
        let mut raw_legs: Vec<StreetLeg> = Vec::new();
        for (from_node_index, to_node_index, edge) in &traversed_segments {
            let continues_same_street = raw_legs
                .last()
                .map(|last_leg| {
                    fold_polish_ascii(&last_leg.street_name) == fold_polish_ascii(&edge.street)
                })
                .unwrap_or(false);
            if continues_same_street {
                if let Some(last_leg) = raw_legs.last_mut() {
                    last_leg.distance_meters += edge.length_m;
                    last_leg.last_from_index = *from_node_index;
                    last_leg.last_to_index = *to_node_index;
                }
            } else {
                raw_legs.push(StreetLeg {
                    street_name: edge.street.clone(),
                    distance_meters: edge.length_m,
                    first_from_index: *from_node_index,
                    first_to_index: *to_node_index,
                    last_from_index: *from_node_index,
                    last_to_index: *to_node_index,
                });
            }
        }

        // Absorb tiny unnamed OSM junction connectors ("Droga (...)", <= 40 m) into adjacent
        // named streets so they don't clutter turn instructions or split one street in two.
        let mut street_legs: Vec<StreetLeg> = Vec::with_capacity(raw_legs.len());
        let mut pending_prefix_meters = 0.0f64;
        for mut leg in raw_legs {
            let is_tiny_unnamed =
                leg.street_name.starts_with("Droga (") && leg.distance_meters <= 40.0;
            if is_tiny_unnamed {
                if let Some(last_leg) = street_legs.last_mut() {
                    last_leg.distance_meters += leg.distance_meters;
                } else {
                    pending_prefix_meters += leg.distance_meters;
                }
                continue;
            }
            if pending_prefix_meters > 0.0 {
                leg.distance_meters += pending_prefix_meters;
                pending_prefix_meters = 0.0;
            }
            let same_as_previous = street_legs
                .last()
                .map(|last_leg| {
                    fold_polish_ascii(&last_leg.street_name) == fold_polish_ascii(&leg.street_name)
                })
                .unwrap_or(false);
            if same_as_previous {
                if let Some(last_leg) = street_legs.last_mut() {
                    last_leg.distance_meters += leg.distance_meters;
                    last_leg.last_from_index = leg.last_from_index;
                    last_leg.last_to_index = leg.last_to_index;
                }
            } else {
                street_legs.push(leg);
            }
        }
        if street_legs.is_empty() && pending_prefix_meters > 0.0 {
            if let Some((first_from, first_to, first_edge)) = traversed_segments.first() {
                let (last_from, last_to, _) = traversed_segments.last().unwrap();
                street_legs.push(StreetLeg {
                    street_name: first_edge.street.clone(),
                    distance_meters: pending_prefix_meters,
                    first_from_index: *first_from,
                    first_to_index: *first_to,
                    last_from_index: *last_from,
                    last_to_index: *last_to,
                });
            }
        }

        let mut total_distance_meters = 0.0f64;
        let mut instruction_lines: Vec<String> = Vec::with_capacity(street_legs.len());

        for (step_index, current_leg) in street_legs.iter().enumerate() {
            total_distance_meters += current_leg.distance_meters;
            let rounded_distance = ((current_leg.distance_meters / 5.0).round() * 5.0).max(5.0);

            let maneuver_action = if step_index == 0 {
                if travel_mode.eq_ignore_ascii_case("foot") {
                    "Idź prosto".to_string()
                } else {
                    "Jedź prosto".to_string()
                }
            } else {
                let previous_leg = &street_legs[step_index - 1];
                let previous_start_node = &self.graph[previous_leg.last_from_index];
                let previous_end_node = &self.graph[previous_leg.last_to_index];
                let current_start_node = &self.graph[current_leg.first_from_index];
                let current_end_node = &self.graph[current_leg.first_to_index];
                let incoming_bearing = bearing_deg(
                    previous_start_node.lat,
                    previous_start_node.lon,
                    previous_end_node.lat,
                    previous_end_node.lon,
                );
                let outgoing_bearing = bearing_deg(
                    current_start_node.lat,
                    current_start_node.lon,
                    current_end_node.lat,
                    current_end_node.lon,
                );
                let turn_angle = turn_delta_deg(incoming_bearing, outgoing_bearing);
                turn_action_pl(turn_angle).to_string()
            };

            let turn_landmark = if step_index > 0 {
                let previous_leg = &street_legs[step_index - 1];
                let previous_start_node = &self.graph[previous_leg.last_from_index];
                let turn_node = &self.graph[previous_leg.last_to_index];
                self.pick_landmark_near(
                    database,
                    previous_start_node.lat,
                    previous_start_node.lon,
                    turn_node.lat,
                    turn_node.lon,
                )
            } else {
                None
            };

            let landmark_suffix = if let Some(ref landmark) = turn_landmark {
                format!(
                    " ({}: [OSM POI #{}: {}])",
                    landmark.side, landmark.poi_id, landmark.name
                )
            } else {
                String::new()
            };

            instruction_lines.push(format!(
                "{}. {} **{:.0} m** w **{}**{}",
                step_index + 1,
                maneuver_action,
                rounded_distance,
                current_leg.street_name,
                landmark_suffix
            ));
        }

        let speed_meters_per_minute = match travel_mode.to_ascii_lowercase().as_str() {
            "foot" => 80.0,
            "vehicle" => 467.0,
            _ => 700.0,
        };
        let estimated_minutes =
            ((total_distance_meters / speed_meters_per_minute) * 10.0).round() / 10.0;

        let mut avoided_blockade_ids: Vec<i64> = avoided_blockade_id_set.into_iter().collect();
        avoided_blockade_ids.sort();
        let avoided_blockade_details: Vec<Value> = active_blockades
            .iter()
            .filter(|blockade| avoided_blockade_ids.contains(&blockade.id))
            .take(4)
            .map(|blockade| {
                let report_tags: Vec<String> = blockade
                    .report_ids
                    .iter()
                    .take(3)
                    .map(|report_id| format!("[Raport #{report_id}]"))
                    .collect();
                let citation_label = if report_tags.is_empty() {
                    format!("[Blokada #{}]", blockade.id)
                } else {
                    format!("[Blokada #{}], {}", blockade.id, report_tags.join(", "))
                };
                json!({
                    "blockade_id": blockade.id,
                    "street": blockade.street_name,
                    "hazard_type": blockade.hazard_type,
                    "status": blockade.status,
                    "updated_at": blockade.updated_at,
                    "citation": citation_label
                })
            })
            .collect();

        let full_instructions_markdown = instruction_lines.join("\n");
        let polyline_coords_json = serde_json::to_string(&polyline_coordinates)?;
        let audit_summary = format!(
            "Route {} -> {} ({}): {:.0}m, avoided={:?}",
            start_point.label,
            goal_point.label,
            travel_mode,
            total_distance_meters,
            avoided_blockade_ids
        );
        let (route_id, _audit_hash) = database.save_route_history(
            &start_point.label,
            &goal_point.label,
            travel_mode,
            &polyline_coords_json,
            &full_instructions_markdown,
            &avoided_blockade_ids,
            params_json,
            &audit_summary,
        )?;

        let backup_route = self.compute_disjoint_backup_route(
            start_point.node_idx,
            goal_point.node_idx,
            travel_mode,
            speed_meters_per_minute,
            &blocked_edge_to_blockade_id,
            &soft_danger_multipliers,
            &traversed_segments,
        );

        let build_endpoint_json = |point: &ResolvedPoint| -> Value {
            if let Some(ref citation) = point.citation {
                json!({
                    "label": point.label,
                    "node_id": point.node_id,
                    "citation": citation
                })
            } else {
                json!({
                    "label": point.label,
                    "node_id": point.node_id
                })
            }
        };

        let from_json = build_endpoint_json(start_point);
        let to_json = build_endpoint_json(goal_point);

        let format_shortened_instructions = |head_limit: usize, tail_limit: usize| -> String {
            if instruction_lines.len() <= head_limit + tail_limit {
                return full_instructions_markdown.clone();
            }
            let omitted_count = instruction_lines.len() - (head_limit + tail_limit);
            let mut shortened_lines = Vec::with_capacity(head_limit + tail_limit + 1);
            shortened_lines.extend(instruction_lines[..head_limit].iter().cloned());
            shortened_lines.push(format!(
                "... (+{omitted_count} etapów, pełna trasa #{route_id})"
            ));
            if tail_limit > 0 {
                shortened_lines.extend(
                    instruction_lines[instruction_lines.len() - tail_limit..]
                        .iter()
                        .cloned(),
                );
            }
            shortened_lines.join("\n")
        };

        for (head_limit, tail_limit, include_backup) in [
            (5usize, 2usize, true),
            (4, 2, true),
            (3, 1, true),
            (2, 1, true),
            (2, 1, false),
        ] {
            let candidate_instructions = format_shortened_instructions(head_limit, tail_limit);
            let candidate_payload = json!({
                "found": true,
                "route_id": route_id,
                "mode": travel_mode,
                "from": from_json,
                "to": to_json,
                "total_distance_m": total_distance_meters.round(),
                "estimated_minutes": estimated_minutes,
                "soft_danger_buffer_active": soft_buffer_zones_active,
                "avoided_blockades": avoided_blockade_details,
                "steps_count": street_legs.len(),
                "instructions_md": candidate_instructions,
                "backup_route": if include_backup { backup_route.clone() } else { None }
            });
            let utf8_byte_len = serde_json::to_string(&candidate_payload)
                .map(|serialized| serialized.len())
                .unwrap_or(0);
            if utf8_byte_len <= max_utf8_bytes {
                return Ok(candidate_payload);
            }
        }

        Ok(json!({
            "found": true,
            "route_id": route_id,
            "mode": travel_mode,
            "from": from_json,
            "to": to_json,
            "total_distance_m": total_distance_meters.round(),
            "estimated_minutes": estimated_minutes,
            "soft_danger_buffer_active": soft_buffer_zones_active,
            "avoided_blockades": avoided_blockade_details,
            "steps_count": street_legs.len(),
            "instructions_md": instruction_lines.first().cloned().unwrap_or_default(),
            "backup_route": Value::Null
        }))
    }

    pub fn route(
        &self,
        database: &CrisisDb,
        route_request: RouteRequest,
        params_json: &str,
    ) -> Result<Value> {
        let start_point = self.resolve_endpoint(database, &route_request.from)?;
        let goal_point = self.resolve_endpoint(database, &route_request.to)?;
        self.compute_route_internal(
            database,
            &start_point,
            &goal_point,
            &route_request.mode,
            params_json,
            1320,
        )
    }

    pub fn find_nearest(
        &self,
        database: &CrisisDb,
        nearest_request: NearestRequest,
        params_json: &str,
    ) -> Result<Value> {
        let start_point = self.resolve_endpoint(database, &nearest_request.from)?;
        let canonical_category = canonical_landmark_category(&nearest_request.category)
            .unwrap_or_else(|| nearest_request.category.trim());

        let mut candidate_pois = database.pois_by_category(canonical_category)?;
        if candidate_pois.is_empty() {
            candidate_pois = database.search_pois_fts(&nearest_request.category, None, 15)?;
        }
        if candidate_pois.is_empty() {
            return Ok(json!({
                "found": false,
                "error": format!("Brak obiektów kategorii '{}' w bazie offline Warszawy.", nearest_request.category)
            }));
        }

        candidate_pois.sort_by(|left_poi, right_poi| {
            let left_distance_meters =
                haversine_m(start_point.lat, start_point.lon, left_poi.lat, left_poi.lon);
            let right_distance_meters =
                haversine_m(start_point.lat, start_point.lon, right_poi.lat, right_poi.lon);
            left_distance_meters
                .partial_cmp(&right_distance_meters)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let active_blockades = database.list_blockades(false)?;
        let blocked_edge_to_blockade_id =
            self.build_blocked_edge_map(&active_blockades, &nearest_request.mode);
        let soft_danger_multipliers =
            self.build_soft_danger_multipliers(&active_blockades, &blocked_edge_to_blockade_id);

        let mut best_reachable_target: Option<(PoiRecord, ResolvedPoint, f64)> = None;
        for candidate_poi in candidate_pois.into_iter().take(12) {
            let Some(target_node_index) = self.nearest_node(candidate_poi.lat, candidate_poi.lon)
            else {
                continue;
            };
            let Some((route_cost, _)) = self.run_shortest_path(
                start_point.node_idx,
                target_node_index,
                &nearest_request.mode,
                &blocked_edge_to_blockade_id,
                &soft_danger_multipliers,
            ) else {
                continue;
            };
            if best_reachable_target
                .as_ref()
                .map(|(_, _, best_cost)| route_cost < *best_cost)
                .unwrap_or(true)
            {
                let target_graph_node = &self.graph[target_node_index];
                let resolved_target = ResolvedPoint {
                    node_idx: target_node_index,
                    node_id: target_graph_node.id,
                    lat: target_graph_node.lat,
                    lon: target_graph_node.lon,
                    label: candidate_poi.name.clone(),
                    citation: Some(format!(
                        "[OSM POI #{}: {}]",
                        candidate_poi.id, candidate_poi.name
                    )),
                };
                best_reachable_target = Some((candidate_poi, resolved_target, route_cost));
            }
        }

        let Some((winning_poi, winning_target_point, _)) = best_reachable_target else {
            return Ok(json!({
                "found": false,
                "error": format!("Żaden obiekt kategorii '{}' nie jest osiągalny przy obecnych blokadach.", canonical_category)
            }));
        };

        let mut route_response = self.compute_route_internal(
            database,
            &start_point,
            &winning_target_point,
            &nearest_request.mode,
            params_json,
            1120,
        )?;
        if let Some(response_object) = route_response.as_object_mut() {
            response_object.insert("nearest_category".to_string(), json!(canonical_category));
            response_object.insert(
                "target_poi".to_string(),
                json!({
                    "poi_id": winning_poi.id,
                    "name": winning_poi.name,
                    "street": winning_poi.street,
                    "citation": format!("[OSM POI #{}: {}]", winning_poi.id, winning_poi.name)
                }),
            );
        }
        Ok(route_response)
    }
}
