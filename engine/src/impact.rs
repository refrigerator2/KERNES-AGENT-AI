//! Ambulance access ("dojazd karetek"): minutes from the nearest hospital to every road node, and what one
//! proposed closure would change. Deterministic graph maths on the in-memory graph, so the numbers an
//! operator sees before approving a closure cannot be invented by the model.

use anyhow::Result;
use petgraph::graph::NodeIndex;
use petgraph::visit::EdgeRef;
use petgraph::Direction;
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use crate::db::CrisisDb;
use crate::polish::{fold_polish_ascii, haversine_m};
use crate::router::WarsawGraph;

/// Same ambulance speed the router uses for `estimated_minutes` (42 km/h).
pub const AMBULANCE_METERS_PER_MINUTE: f64 = 700.0;
/// Polish EMS act (ustawa o PRM, art. 24): median response time target in cities over 10 000 people.
pub const RESPONSE_TARGET_MINUTES: f64 = 8.0;
/// Smaller changes are rounding noise for an operator.
const NOTICEABLE_DELAY_MINUTES: f64 = 0.5;
/// A hospital POI further than this from any drivable node lies outside the loaded map.
const MAX_HOSPITAL_SNAP_METERS: f64 = 400.0;
/// Worst-hit places are reported at least this far apart, so three entries mean three different areas.
const WORST_PLACE_SPACING_METERS: f64 = 300.0;
const WORST_PLACES_LIMIT: usize = 3;
const LANDMARK_RADIUS_METERS: f64 = 150.0;
/// Coverage buckets: one per whole minute, the last one collects everything slower.
pub const COVERAGE_MINUTE_CAP: usize = 15;

/// The offline data files OSM `amenity=clinic` under "hospital" too (Medicover, dentists). An ambulance
/// leaves from a hospital, so only POIs named "szpital" count, minus the outpatient clinics attached to one.
fn is_ambulance_hospital(name: &str) -> bool {
    let folded = fold_polish_ascii(name);
    folded.contains("szpital") && !folded.contains("przychodni")
}

pub struct HospitalSource {
    pub node: NodeIndex,
    pub poi_id: i64,
    pub name: String,
}

pub struct AmbulanceTimes {
    /// Minutes per node index; `f64::INFINITY` when no hospital can reach the node.
    pub minutes: Vec<f64>,
    /// Index into the hospital sources of the one that reaches the node first.
    pub origin: Vec<Option<usize>>,
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn decimal_pl(value: f64) -> String {
    format!("{:.1}", value).replace('.', ",")
}

/// Polish noun form for a count: 1 skrzyżowanie, 2–4 skrzyżowania, 5+ skrzyżowań (12–14 too).
fn plural_pl<'a>(count: usize, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    if count == 1 {
        return one;
    }
    let last_digit = count % 10;
    let last_two = count % 100;
    if (2..=4).contains(&last_digit) && !(12..=14).contains(&last_two) {
        few
    } else {
        many
    }
}

impl WarsawGraph {
    fn has_drivable_exit(&self, node: NodeIndex) -> bool {
        self.graph
            .edges_directed(node, Direction::Outgoing)
            .any(|edge| edge.weight().drivable)
    }

    fn drivable_incident_edge_ids(&self, node: NodeIndex) -> Vec<&str> {
        self.graph
            .edges_directed(node, Direction::Outgoing)
            .chain(self.graph.edges_directed(node, Direction::Incoming))
            .filter(|edge| edge.weight().drivable)
            .map(|edge| edge.weight().edge_id.as_str())
            .collect()
    }

    /// A real crossing: at least three distinct neighbours. Most graph nodes are shape points of one road.
    fn is_intersection(&self, node: NodeIndex) -> bool {
        let neighbours: HashSet<NodeIndex> = self.graph.neighbors_undirected(node).collect();
        neighbours.len() >= 3
    }

    pub fn hospital_sources(&self, database: &CrisisDb) -> Result<Vec<HospitalSource>> {
        let drivable_nodes: Vec<NodeIndex> = self
            .graph
            .node_indices()
            .filter(|&node| self.has_drivable_exit(node))
            .collect();
        let mut sources: Vec<HospitalSource> = Vec::new();
        let mut used_nodes: HashSet<NodeIndex> = HashSet::new();
        for hospital in database
            .pois_by_category("hospital")?
            .into_iter()
            .filter(|poi| is_ambulance_hospital(&poi.name))
        {
            // Equirectangular distance is enough to rank nodes and 10x cheaper than haversine.
            let longitude_scale = hospital.lat.to_radians().cos();
            let squared_distance = |node: NodeIndex| {
                let graph_node = &self.graph[node];
                let delta_lat = graph_node.lat - hospital.lat;
                let delta_lon = (graph_node.lon - hospital.lon) * longitude_scale;
                delta_lat * delta_lat + delta_lon * delta_lon
            };
            let Some(nearest) = drivable_nodes.iter().copied().min_by(|&left, &right| {
                squared_distance(left)
                    .partial_cmp(&squared_distance(right))
                    .unwrap_or(std::cmp::Ordering::Equal)
            }) else {
                continue;
            };
            let graph_node = &self.graph[nearest];
            if haversine_m(hospital.lat, hospital.lon, graph_node.lat, graph_node.lon)
                > MAX_HOSPITAL_SNAP_METERS
            {
                continue;
            }
            if used_nodes.insert(nearest) {
                sources.push(HospitalSource {
                    node: nearest,
                    poi_id: hospital.id,
                    name: hospital.name,
                });
            }
        }
        Ok(sources)
    }

    /// Multi-source Dijkstra: one pass from all hospitals at once gives every node its nearest-hospital time.
    pub fn ambulance_times(
        &self,
        sources: &[HospitalSource],
        blocked_edge_ids: &HashSet<String>,
    ) -> AmbulanceTimes {
        let node_count = self.graph.node_count();
        // Integer millimetres of router cost keep the heap ordering exact.
        let mut cost_mm = vec![u64::MAX; node_count];
        let mut origin: Vec<Option<usize>> = vec![None; node_count];
        let mut frontier: BinaryHeap<Reverse<(u64, usize)>> = BinaryHeap::new();
        for (source_index, source) in sources.iter().enumerate() {
            let node = source.node.index();
            if cost_mm[node] != 0 {
                cost_mm[node] = 0;
                origin[node] = Some(source_index);
                frontier.push(Reverse((0, node)));
            }
        }
        let no_multipliers: HashMap<String, f64> = HashMap::new();
        while let Some(Reverse((current_cost, node))) = frontier.pop() {
            if current_cost > cost_mm[node] {
                continue;
            }
            for edge in self.graph.edges(NodeIndex::new(node)) {
                let weight = edge.weight();
                if !weight.drivable || blocked_edge_ids.contains(&weight.edge_id) {
                    continue;
                }
                let step_mm =
                    (Self::edge_cost_for_mode(weight, "ambulance", &no_multipliers) * 1000.0).round()
                        as u64;
                let next = edge.target().index();
                let next_cost = current_cost.saturating_add(step_mm);
                if next_cost < cost_mm[next] {
                    cost_mm[next] = next_cost;
                    origin[next] = origin[node];
                    frontier.push(Reverse((next_cost, next)));
                }
            }
        }
        let minutes = cost_mm
            .into_iter()
            .map(|cost| {
                if cost == u64::MAX {
                    f64::INFINITY
                } else {
                    cost as f64 / 1000.0 / AMBULANCE_METERS_PER_MINUTE
                }
            })
            .collect();
        AmbulanceTimes { minutes, origin }
    }

    fn active_ambulance_blocked_edges(&self, database: &CrisisDb) -> Result<(HashSet<String>, usize)> {
        let active_blockades = database.list_blockades(false)?;
        let blocked = self
            .build_blocked_edge_map(&active_blockades, "ambulance")
            .into_keys()
            .collect();
        Ok((blocked, active_blockades.len()))
    }

    /// "Hoża / Poznańska" from real street names; unnamed OSM ways ("Droga (service)") mean nothing to an operator.
    fn crossing_label(&self, node: NodeIndex) -> Option<String> {
        let named: Vec<&String> = self
            .node_streets
            .get(&node)?
            .iter()
            .filter(|street| !street.trim().is_empty() && !street.starts_with("Droga ("))
            .take(2)
            .collect();
        match named.as_slice() {
            [] => None,
            [only] => Some((*only).clone()),
            [first, second, ..] => Some(format!("{first} / {second}")),
        }
    }

    fn nearest_landmark_citation(&self, database: &CrisisDb, lat: f64, lon: f64) -> Result<Option<String>> {
        let lat_delta = LANDMARK_RADIUS_METERS / 111_320.0;
        let lon_delta = LANDMARK_RADIUS_METERS / (111_320.0 * lat.to_radians().cos());
        let nearest = database
            .pois_in_bbox(lat - lat_delta, lat + lat_delta, lon - lon_delta, lon + lon_delta, None)?
            .into_iter()
            .filter(|poi| !poi.name.trim().is_empty())
            .map(|poi| (haversine_m(lat, lon, poi.lat, poi.lon), poi))
            .filter(|(distance, _)| *distance <= LANDMARK_RADIUS_METERS)
            .min_by(|left, right| left.0.partial_cmp(&right.0).unwrap_or(std::cmp::Ordering::Equal));
        Ok(nearest.map(|(_, poi)| format!("[OSM POI #{}: {}]", poi.id, poi.name)))
    }

    /// Read-only: what closing `proposed_edge_ids` would do to ambulance access, on top of active blockades.
    pub fn ambulance_impact(
        &self,
        database: &CrisisDb,
        street: &str,
        proposed_edge_ids: &[String],
        blocks_vehicle: bool,
    ) -> Result<Value> {
        let (current_blocked, active_count) = self.active_ambulance_blocked_edges(database)?;
        let newly_closed: HashSet<String> = if blocks_vehicle {
            proposed_edge_ids
                .iter()
                .filter(|edge_id| !current_blocked.contains(*edge_id))
                .cloned()
                .collect()
        } else {
            HashSet::new()
        };

        let unchanged = |summary: String| {
            json!({
                "available": true,
                "street": street,
                "blocks_vehicle": blocks_vehicle,
                "newly_closed_edges": 0,
                "active_blockades": active_count,
                "lost_access": 0,
                "delayed": 0,
                "max_delay_min": 0.0,
                "newly_over_target": 0,
                "worst_places": [],
                "summary_pl": summary
            })
        };
        if !blocks_vehicle {
            return Ok(unchanged(format!(
                "Zamknięcie: {street}. Zgłoszenie nie zamyka ruchu kołowego, dojazd karetek bez zmian."
            )));
        }
        if newly_closed.is_empty() {
            return Ok(unchanged(format!(
                "Zamknięcie: {street}. Te odcinki są już zamknięte, dojazd karetek bez zmian."
            )));
        }

        let sources = self.hospital_sources(database)?;
        if sources.is_empty() {
            return Ok(json!({
                "available": false,
                "street": street,
                "summary_pl": "Brak szpitali w bazie offline, nie da się policzyć dojazdu karetek."
            }));
        }

        let after_blocked: HashSet<String> = current_blocked.union(&newly_closed).cloned().collect();
        let before = self.ambulance_times(&sources, &current_blocked);
        let after = self.ambulance_times(&sources, &after_blocked);

        let mut compared = 0usize;
        let mut inside_closure = 0usize;
        let mut lost_access = 0usize;
        let mut delayed = 0usize;
        let mut newly_over_target = 0usize;
        let mut max_delay = 0.0f64;
        let mut candidates: Vec<(f64, NodeIndex)> = Vec::new();

        for node in self.graph.node_indices() {
            let before_minutes = before.minutes[node.index()];
            if !before_minutes.is_finite() || !self.is_intersection(node) {
                continue;
            }
            let incident = self.drivable_incident_edge_ids(node);
            if incident.is_empty() {
                continue;
            }
            if incident.iter().all(|edge_id| after_blocked.contains(*edge_id))
                && incident.iter().any(|edge_id| newly_closed.contains(*edge_id))
            {
                // The crossing is part of the closure itself; nobody drives to it anyway.
                inside_closure += 1;
                continue;
            }
            compared += 1;
            let after_minutes = after.minutes[node.index()];
            let delay = after_minutes - before_minutes;
            if !after_minutes.is_finite() {
                lost_access += 1;
            } else if delay >= NOTICEABLE_DELAY_MINUTES {
                delayed += 1;
                max_delay = max_delay.max(delay);
            } else {
                continue;
            }
            if before_minutes <= RESPONSE_TARGET_MINUTES && after_minutes > RESPONSE_TARGET_MINUTES {
                newly_over_target += 1;
            }
            // Rounded so float noise cannot reorder equal delays.
            candidates.push((if delay.is_finite() { round1(delay) } else { delay }, node));
        }

        // Lost access (infinite delay) first, then the biggest delays; ties go to the faster-before crossing.
        candidates.sort_by(|left, right| {
            right
                .0
                .partial_cmp(&left.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    before.minutes[left.1.index()]
                        .partial_cmp(&before.minutes[right.1.index()])
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        let mut chosen: Vec<NodeIndex> = Vec::new();
        for (_, node) in &candidates {
            let graph_node = &self.graph[*node];
            let far_enough = chosen.iter().all(|other| {
                let other_node = &self.graph[*other];
                haversine_m(graph_node.lat, graph_node.lon, other_node.lat, other_node.lon)
                    >= WORST_PLACE_SPACING_METERS
            });
            if far_enough {
                chosen.push(*node);
                if chosen.len() == WORST_PLACES_LIMIT {
                    break;
                }
            }
        }

        let mut worst_places: Vec<Value> = Vec::with_capacity(chosen.len());
        for node in &chosen {
            let graph_node = &self.graph[*node];
            let after_minutes = after.minutes[node.index()];
            let hospital_after = after.origin[node.index()].map(|index| {
                format!("[OSM POI #{}: {}]", sources[index].poi_id, sources[index].name)
            });
            worst_places.push(json!({
                "node_id": graph_node.id,
                "place": self.crossing_label(*node).unwrap_or_else(|| "skrzyżowanie bez nazwy".to_string()),
                "landmark": self.nearest_landmark_citation(database, graph_node.lat, graph_node.lon)?,
                "before_min": round1(before.minutes[node.index()]),
                "after_min": if after_minutes.is_finite() { json!(round1(after_minutes)) } else { Value::Null },
                "hospital_after": hospital_after
            }));
        }

        let crossings = |count: usize| {
            format!("{count} {}", plural_pl(count, "skrzyżowanie", "skrzyżowania", "skrzyżowań"))
        };
        let mut sentences = vec![format!("Zamknięcie: {street}.")];
        let place_text = |place: &Value| {
            let name = place["place"].as_str().unwrap_or("");
            match place["landmark"].as_str() {
                Some(citation) => format!("{name} {citation}"),
                None => name.to_string(),
            }
        };
        if lost_access == 0 && delayed == 0 {
            sentences.push("Dojazd karetek bez zauważalnej zmiany (mniej niż 30 s).".to_string());
        } else {
            if lost_access > 0 {
                sentences.push(format!(
                    "{} {} dojazd karetki.",
                    crossings(lost_access),
                    plural_pl(lost_access, "traci", "tracą", "traci")
                ));
            }
            if delayed > 0 {
                // After "dla" Polish takes the genitive: 1 skrzyżowania, 2+ skrzyżowań.
                sentences.push(format!(
                    "Dłuższy dojazd dla {delayed} {} (maks. +{} min).",
                    plural_pl(delayed, "skrzyżowania", "skrzyżowań", "skrzyżowań"),
                    decimal_pl(max_delay)
                ));
            }
            if newly_over_target > 0 {
                sentences.push(format!(
                    "{} {} poza normę {} min.",
                    crossings(newly_over_target),
                    plural_pl(newly_over_target, "wypada", "wypadają", "wypada"),
                    RESPONSE_TARGET_MINUTES as u32
                ));
            }
            if let Some(first) = worst_places.first() {
                let after_text = first["after_min"]
                    .as_f64()
                    .map(|minutes| format!("{} min", decimal_pl(minutes)))
                    .unwrap_or_else(|| "brak dojazdu".to_string());
                sentences.push(format!(
                    "Najbardziej: {}, {} min → {}.",
                    place_text(first),
                    decimal_pl(first["before_min"].as_f64().unwrap_or(0.0)),
                    after_text
                ));
            }
        }

        Ok(json!({
            "available": true,
            "street": street,
            "blocks_vehicle": true,
            "newly_closed_edges": newly_closed.len(),
            "active_blockades": active_count,
            "hospitals": sources.len(),
            "intersections_compared": compared,
            "inside_closure": inside_closure,
            "lost_access": lost_access,
            "delayed": delayed,
            "max_delay_min": round1(max_delay),
            "newly_over_target": newly_over_target,
            "target_min": RESPONSE_TARGET_MINUTES,
            "worst_places": worst_places,
            "summary_pl": sentences.join(" ")
        }))
    }

    /// Map layer data: every open drivable edge bucketed by whole minutes of ambulance access, plus the edges
    /// that active blockades made slower or cut off. Large output, meant for the dashboard, not for the LLM.
    pub fn ambulance_coverage(&self, database: &CrisisDb) -> Result<Value> {
        let (current_blocked, active_count) = self.active_ambulance_blocked_edges(database)?;
        let sources = self.hospital_sources(database)?;
        let current = self.ambulance_times(&sources, &current_blocked);
        let baseline = self.ambulance_times(&sources, &HashSet::new());

        let mut edges_by_minute: Vec<Vec<&str>> = vec![Vec::new(); COVERAGE_MINUTE_CAP + 1];
        let mut cut_off: Vec<&str> = Vec::new();
        // Never reachable even without blockades: one-way pockets and service roads cut off in the OSM export.
        let mut disconnected = 0usize;
        let mut delayed: Vec<&str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for edge in self.graph.edge_references() {
            let weight = edge.weight();
            if !weight.drivable
                || current_blocked.contains(&weight.edge_id)
                || !seen.insert(weight.edge_id.as_str())
            {
                continue;
            }
            let (from, to) = (edge.source().index(), edge.target().index());
            let now = current.minutes[from].min(current.minutes[to]);
            let without_blockades = baseline.minutes[from].min(baseline.minutes[to]);
            if !now.is_finite() {
                if without_blockades.is_finite() {
                    cut_off.push(&weight.edge_id);
                } else {
                    disconnected += 1;
                }
                continue;
            }
            edges_by_minute[(now.floor() as usize).min(COVERAGE_MINUTE_CAP)].push(&weight.edge_id);
            if without_blockades.is_finite() && now - without_blockades >= NOTICEABLE_DELAY_MINUTES {
                delayed.push(&weight.edge_id);
            }
        }

        Ok(json!({
            "hospitals": sources.len(),
            "active_blockades": active_count,
            "target_min": RESPONSE_TARGET_MINUTES,
            "minute_cap": COVERAGE_MINUTE_CAP,
            "edges_by_minute": edges_by_minute,
            "cut_off_edge_ids": cut_off,
            "disconnected_edges": disconnected,
            "delayed_edge_ids": delayed
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Hospital at node 1. Główna (major) 1-2-3-4 at 1400 m a hop = 2 min each; Boczna (side street, x1.15)
    /// 1-5-4 at 2800 m a hop = 4.6 min each; Ślepa spur 4-6-7 at 700 m = 1.15 min each. Short stubs make
    /// nodes 1-7 real crossings (three neighbours). Baseline minutes: n2=2, n3=4, n4=6, n5=4.6, n6=7.15, n7=8.3.
    fn fixture(test_name: &str) -> (WarsawGraph, CrisisDb, PathBuf) {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("nk_impact_{test_name}_{nanos}"));
        fs::create_dir_all(root.join("backups")).unwrap();

        let node = |id: i64, offset: f64| json!({"id": id, "lat": 52.20 + offset, "lon": 21.00 + offset});
        let nodes: Vec<Value> = (1..=15).map(|id| node(id, id as f64 * 0.004)).collect();
        let mut edges: Vec<Value> = Vec::new();
        let mut two_way = |edge_id: &str, from: i64, to: i64, street: &str, length: f64, major: bool| {
            for (a, b) in [(from, to), (to, from)] {
                edges.push(json!({
                    "edge_id": edge_id, "from": a, "to": b, "street": street, "highway": "residential",
                    "length_m": length, "drivable": true, "walkable": true, "major": major
                }));
            }
        };
        two_way("e_main_1", 1, 2, "Główna", 1400.0, true);
        two_way("e_main_2", 2, 3, "Główna", 1400.0, true);
        two_way("e_main_3", 3, 4, "Główna", 1400.0, true);
        two_way("e_alt_1", 1, 5, "Boczna", 2800.0, false);
        two_way("e_alt_2", 5, 4, "Boczna", 2800.0, false);
        two_way("e_spur_1", 4, 6, "Ślepa", 700.0, false);
        two_way("e_spur_2", 6, 7, "Ślepa", 700.0, false);
        two_way("e_stub_1", 1, 15, "Krótka", 100.0, false);
        two_way("e_stub_2", 2, 9, "Krótka", 100.0, false);
        two_way("e_stub_3", 3, 10, "Krótka", 100.0, false);
        two_way("e_stub_5", 5, 12, "Krótka", 100.0, false);
        two_way("e_stub_6", 6, 11, "Mała", 100.0, false);
        two_way("e_stub_7a", 7, 13, "Mała", 100.0, false);
        two_way("e_stub_7b", 7, 14, "Mała", 100.0, false);

        let graph_path = root.join("graph.json");
        fs::write(&graph_path, json!({"nodes": nodes, "edges": edges}).to_string()).unwrap();
        let graph = WarsawGraph::load_from_file(&graph_path).unwrap();
        let database = CrisisDb::open(&root.join("crisis.db"), &root.join("backups")).unwrap();
        database
            .insert_poi("node/900", "Szpital Testowy", "hospital", "Główna", 52.204, 21.004)
            .unwrap();
        (graph, database, root)
    }

    fn minutes_at(graph: &WarsawGraph, times: &AmbulanceTimes, osm_id: i64) -> f64 {
        times.minutes[graph.osm_to_idx[&osm_id].index()]
    }

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn block(database: &CrisisDb, street: &str, edge_ids: &[&str]) {
        database
            .record_blockade_or_corroborate(
                "test", "responder", street, None, "fire", "blocked_all", 0.95, &ids(edge_ids), 100.0,
                true, true, true, "{}",
            )
            .unwrap();
    }

    #[test]
    fn multi_source_dijkstra_matches_hand_computed_minutes() {
        let (graph, database, root) = fixture("baseline");
        let sources = graph.hospital_sources(&database).unwrap();
        assert_eq!(sources.len(), 1);
        let times = graph.ambulance_times(&sources, &HashSet::new());
        for (osm_id, expected) in [(1, 0.0), (2, 2.0), (3, 4.0), (4, 6.0), (5, 4.6), (6, 7.15), (7, 8.3)] {
            let actual = minutes_at(&graph, &times, osm_id);
            assert!((actual - expected).abs() < 0.01, "node {osm_id}: {actual} != {expected}");
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn second_hospital_wins_where_it_is_closer() {
        let (graph, database, root) = fixture("two_sources");
        database
            .insert_poi("node/901", "Szpital Drugi", "hospital", "Mała", 52.228, 21.028)
            .unwrap();
        let sources = graph.hospital_sources(&database).unwrap();
        assert_eq!(sources.len(), 2);
        let times = graph.ambulance_times(&sources, &HashSet::new());
        assert!(minutes_at(&graph, &times, 7).abs() < 0.01);
        assert!((minutes_at(&graph, &times, 6) - 1.15).abs() < 0.01);
        let node_six = graph.osm_to_idx[&6].index();
        assert_eq!(sources[times.origin[node_six].unwrap()].name, "Szpital Drugi");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn clinics_filed_under_hospital_are_not_ambulance_sources() {
        let (graph, database, root) = fixture("clinics");
        database
            .insert_poi("node/903", "Medicover", "hospital", "Mała", 52.228, 21.028)
            .unwrap();
        database
            .insert_poi("node/904", "Przychodnia przyszpitalna Szpitala Praskiego", "hospital", "Mała", 52.228, 21.028)
            .unwrap();
        let sources = graph.hospital_sources(&database).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "Szpital Testowy");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hospital_far_outside_the_map_is_ignored() {
        let (graph, database, root) = fixture("far_hospital");
        database
            .insert_poi("node/902", "Szpital w Krakowie", "hospital", "Daleka", 50.06, 19.94)
            .unwrap();
        assert_eq!(graph.hospital_sources(&database).unwrap().len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn closing_main_segment_delays_downstream_crossings() {
        let (graph, database, root) = fixture("delay");
        let impact = graph
            .ambulance_impact(&database, "Główna", &ids(&["e_main_3"]), true)
            .unwrap();
        assert_eq!(impact["lost_access"], 0);
        // 4: 6 -> 9.2, 6: 7.15 -> 10.35, 7: 8.3 -> 11.5
        assert_eq!(impact["delayed"], 3);
        assert_eq!(impact["max_delay_min"], 3.2);
        assert_eq!(impact["newly_over_target"], 2);
        assert_eq!(impact["inside_closure"], 0);
        let worst = impact["worst_places"].as_array().unwrap();
        assert!(!worst.is_empty() && worst.len() <= 3);
        assert_eq!(worst[0]["before_min"], 6.0);
        assert_eq!(worst[0]["after_min"], 9.2);
        assert_eq!(worst[0]["place"], "Boczna / Główna");
        assert_eq!(worst[0]["hospital_after"], "[OSM POI #1: Szpital Testowy]");
        let summary = impact["summary_pl"].as_str().unwrap();
        assert!(summary.contains("Dłuższy dojazd dla 3 skrzyżowań (maks. +3,2 min)"), "{summary}");
        assert!(summary.contains("2 skrzyżowania wypadają poza normę 8 min"), "{summary}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn closing_the_spur_cuts_off_the_crossings_behind_it() {
        let (graph, database, root) = fixture("lost");
        let impact = graph
            .ambulance_impact(&database, "Ślepa", &ids(&["e_spur_1"]), true)
            .unwrap();
        assert_eq!(impact["lost_access"], 2);
        assert_eq!(impact["delayed"], 0);
        // Only node 6 was inside the 8-minute target before (7.15); node 7 already needed 8.3.
        assert_eq!(impact["newly_over_target"], 1);
        assert_eq!(impact["worst_places"][0]["after_min"], Value::Null);
        assert!(impact["summary_pl"]
            .as_str()
            .unwrap()
            .contains("2 skrzyżowania tracą dojazd karetki"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn crossing_fully_inside_the_closure_is_not_counted_as_lost() {
        let (graph, database, root) = fixture("inside");
        let impact = graph
            .ambulance_impact(&database, "Mała", &ids(&["e_spur_2", "e_stub_7a", "e_stub_7b"]), true)
            .unwrap();
        assert_eq!(impact["inside_closure"], 1);
        assert_eq!(impact["lost_access"], 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn active_blockades_are_the_baseline() {
        let (graph, database, root) = fixture("baseline_blockade");
        block(&database, "Główna", &["e_main_3"]);
        let impact = graph
            .ambulance_impact(&database, "Boczna", &ids(&["e_alt_2"]), true)
            .unwrap();
        // With Główna already closed, Boczna is the only way to 4, 6 and 7.
        assert_eq!(impact["lost_access"], 3);
        assert_eq!(impact["active_blockades"], 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn closure_that_keeps_cars_moving_or_repeats_a_blockade_changes_nothing() {
        let (graph, database, root) = fixture("noop");
        let foot_only = graph
            .ambulance_impact(&database, "Główna", &ids(&["e_main_3"]), false)
            .unwrap();
        assert_eq!(foot_only["delayed"], 0);
        assert!(foot_only["summary_pl"].as_str().unwrap().contains("nie zamyka ruchu kołowego"));

        block(&database, "Główna", &["e_main_3"]);
        let repeated = graph
            .ambulance_impact(&database, "Główna", &ids(&["e_main_3"]), true)
            .unwrap();
        assert_eq!(repeated["newly_closed_edges"], 0);
        assert!(repeated["summary_pl"].as_str().unwrap().contains("już zamknięte"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn no_hospitals_reports_unavailable_instead_of_zero_impact() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let (graph, _, root) = fixture("no_hospitals");
        let empty_root = std::env::temp_dir().join(format!("nk_impact_empty_{nanos}"));
        fs::create_dir_all(empty_root.join("backups")).unwrap();
        let empty_db = CrisisDb::open(&empty_root.join("crisis.db"), &empty_root.join("backups")).unwrap();
        let impact = graph
            .ambulance_impact(&empty_db, "Główna", &ids(&["e_main_3"]), true)
            .unwrap();
        assert_eq!(impact["available"], false);
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(empty_root);
    }

    #[test]
    fn coverage_buckets_edges_and_marks_what_blockades_slowed() {
        let (graph, database, root) = fixture("coverage");
        let clear = graph.ambulance_coverage(&database).unwrap();
        assert!(clear["edges_by_minute"][0]
            .as_array()
            .unwrap()
            .contains(&json!("e_main_1")));
        assert_eq!(clear["delayed_edge_ids"].as_array().unwrap().len(), 0);

        block(&database, "Główna", &["e_main_3"]);
        let blocked = graph.ambulance_coverage(&database).unwrap();
        let all_bucketed: Vec<&Value> = blocked["edges_by_minute"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|bucket| bucket.as_array().unwrap())
            .collect();
        assert!(!all_bucketed.contains(&&json!("e_main_3")), "blocked edge must not be coloured");
        let delayed = blocked["delayed_edge_ids"].as_array().unwrap();
        assert!(delayed.contains(&json!("e_spur_1")));
        assert!(!delayed.contains(&json!("e_main_1")));
        // e_spur_1 starts at node 4: 9.2 min with Główna closed.
        assert!(blocked["edges_by_minute"][9].as_array().unwrap().contains(&json!("e_spur_1")));
        assert_eq!(blocked["cut_off_edge_ids"].as_array().unwrap().len(), 0);

        block(&database, "Ślepa", &["e_spur_1"]);
        let spur_closed = graph.ambulance_coverage(&database).unwrap();
        let cut_off = spur_closed["cut_off_edge_ids"].as_array().unwrap();
        assert!(cut_off.contains(&json!("e_spur_2")));
        assert!(cut_off.contains(&json!("e_stub_7a")));
        assert_eq!(spur_closed["disconnected_edges"], 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn polish_plural_forms() {
        let forms = |count| plural_pl(count, "skrzyżowanie", "skrzyżowania", "skrzyżowań");
        assert_eq!(forms(1), "skrzyżowanie");
        assert_eq!(forms(3), "skrzyżowania");
        assert_eq!(forms(5), "skrzyżowań");
        assert_eq!(forms(12), "skrzyżowań");
        assert_eq!(forms(22), "skrzyżowania");
    }
}
