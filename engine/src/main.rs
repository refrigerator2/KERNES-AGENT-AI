mod db;
mod impact;
mod locator;
mod polish;
mod router;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::env;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::db::CrisisDb;
use crate::locator::{analyze_photo, locate_by_clues, LocateRequest};
use crate::router::{EndpointInput, NearestRequest, RouteRequest, WarsawGraph};

struct EngineConfig {
    db_path: PathBuf,
    graph_path: PathBuf,
    data_dir: PathBuf,
    backup_dir: PathBuf,
}

impl EngineConfig {
    fn from_env() -> Self {
        let default_repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        let data_dir = env::var("CRISIS_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| default_repo_root.join("data"));
        let db_path = env::var("CRISIS_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| data_dir.join("crisis.db"));
        // Support both Misha's CRISIS_GRAPH_PATH and WARSAW_GRAPH_PATH
        let graph_path = env::var("CRISIS_GRAPH_PATH")
            .or_else(|_| env::var("WARSAW_GRAPH_PATH"))
            .map(PathBuf::from)
            .unwrap_or_else(|_| data_dir.join("warsaw_graph.json"));
        let backup_dir = env::var("CRISIS_BACKUP_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                db_path
                    .parent()
                    .map(|parent| parent.join("backups"))
                    .unwrap_or_else(|| data_dir.join("backups"))
            });

        Self {
            db_path,
            graph_path,
            data_dir,
            backup_dir,
        }
    }
}

struct Engine {
    database: CrisisDb,
    warsaw_graph: WarsawGraph,
    data_directory: PathBuf,
}

impl Engine {
    fn init(config: &EngineConfig) -> Result<Self> {
        let startup_timer = Instant::now();
        let database = CrisisDb::open(&config.db_path, &config.backup_dir)?;
        let warsaw_graph = WarsawGraph::load_from_file(&config.graph_path)?;
        eprintln!(
            "[crisis-engine] Loaded Warsaw graph ({} nodes, {} directed edges, {} streets) in {:.1}ms",
            warsaw_graph.graph.node_count(),
            warsaw_graph.graph.edge_count(),
            warsaw_graph.streets.len(),
            startup_timer.elapsed().as_secs_f64() * 1000.0
        );
        Ok(Self {
            database,
            warsaw_graph,
            data_directory: config.data_dir.clone(),
        })
    }
}

fn parse_endpoint_value(raw_value: &Value) -> Result<EndpointInput> {
    if let Some(query_string) = raw_value.as_str() {
        let trimmed = query_string.trim();
        if let Ok(parsed_node_id) = trimmed.parse::<i64>() {
            return Ok(EndpointInput {
                node_id: Some(parsed_node_id),
                lat: None,
                lon: None,
                query: None,
            });
        }
        return Ok(EndpointInput {
            node_id: None,
            lat: None,
            lon: None,
            query: Some(trimmed.to_string()),
        });
    }
    if let Some(osm_node_id) = raw_value.as_i64() {
        return Ok(EndpointInput {
            node_id: Some(osm_node_id),
            lat: None,
            lon: None,
            query: None,
        });
    }
    serde_json::from_value(raw_value.clone()).context("invalid endpoint object")
}

fn extract_endpoint(arguments: &Value, field_prefix: &str) -> Result<EndpointInput> {
    if let Some(endpoint_value) = arguments.get(field_prefix) {
        return parse_endpoint_value(endpoint_value);
    }
    let node_id = arguments
        .get(format!("{field_prefix}_node"))
        .or_else(|| arguments.get(format!("{field_prefix}_node_id")))
        .and_then(|value| value.as_i64());
    let query = arguments
        .get(format!("{field_prefix}_query"))
        .or_else(|| arguments.get(format!("{field_prefix}_street")))
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let latitude = arguments
        .get(format!("{field_prefix}_lat"))
        .and_then(|value| value.as_f64());
    let longitude = arguments
        .get(format!("{field_prefix}_lon"))
        .and_then(|value| value.as_f64());

    if node_id.is_some() || query.is_some() || (latitude.is_some() && longitude.is_some()) {
        return Ok(EndpointInput {
            node_id,
            lat: latitude,
            lon: longitude,
            query,
        });
    }
    anyhow::bail!(
        "missing '{field_prefix}' endpoint (pass '{field_prefix}' or '{field_prefix}_node'/'{field_prefix}_query')"
    )
}

#[derive(Debug, Deserialize)]
struct GeocodeArgs {
    street: String,
    #[serde(default)]
    cross_street: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnalyzePhotoArgs {
    image_path: String,
}

#[derive(Debug, Deserialize)]
struct CheckConflictsArgs {
    street: String,
    #[serde(default)]
    cross_street: Option<String>,
    #[serde(default)]
    hazard_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AddBlockadeArgs {
    #[serde(default)]
    raw_text: Option<String>,
    street: String,
    #[serde(default)]
    cross_street: Option<String>,
    hazard_type: String,
    #[serde(default = "default_source_tier")]
    source_tier: String,
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    radius_m: Option<f64>,
    #[serde(default)]
    blocks_foot: Option<bool>,
    #[serde(default)]
    blocks_vehicle: Option<bool>,
    #[serde(default)]
    confidence: Option<f64>,
    #[serde(default = "default_operator_approved")]
    operator_approved: bool,
}

fn default_source_tier() -> String {
    "citizen".to_string()
}

fn default_operator_approved() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct ClearBlockadeArgs {
    blockade_id: i64,
    reason: String,
    #[serde(default = "default_operator")]
    actor: String,
}

#[derive(Debug, Deserialize)]
struct ResolveConflictArgs {
    blockade_id: i64,
    resolution: String,
    #[serde(default)]
    notes: String,
    #[serde(default = "default_operator")]
    actor: String,
}

fn default_operator() -> String {
    "operator".to_string()
}

#[derive(Debug, Deserialize)]
struct ListBlockadesArgs {
    #[serde(default)]
    include_cleared: bool,
}

fn default_hazard_rules(
    hazard_type: &str,
    requested_severity: Option<&str>,
) -> (f64, bool, bool, &'static str) {
    let normalized_hazard = hazard_type.to_ascii_lowercase();
    if normalized_hazard == "cleared"
        || normalized_hazard == "passable"
        || requested_severity == Some("passable")
    {
        return (35.0, false, false, "passable");
    }
    if normalized_hazard == "fire"
        || normalized_hazard == "pozar"
        || normalized_hazard == "gas_leak"
        || normalized_hazard == "explosion"
    {
        return (100.0, true, true, "blocked_all");
    }
    if normalized_hazard == "downed_powerline"
        || normalized_hazard == "powerline"
        || normalized_hazard == "chemical"
    {
        return (65.0, true, true, "blocked_all");
    }
    if normalized_hazard == "fallen_tree" || normalized_hazard == "tree" {
        let blocks_pedestrians = requested_severity == Some("blocked_all");
        let severity_label = if blocks_pedestrians {
            "blocked_all"
        } else {
            "vehicle_blocked"
        };
        return (35.0, blocks_pedestrians, true, severity_label);
    }
    if normalized_hazard == "flood" || normalized_hazard == "powodz" {
        let blocks_pedestrians = requested_severity == Some("blocked_all");
        let severity_label = if blocks_pedestrians {
            "blocked_all"
        } else {
            "vehicle_blocked"
        };
        return (45.0, blocks_pedestrians, true, severity_label);
    }
    let blocks_pedestrians = requested_severity == Some("blocked_all");
    (
        35.0,
        blocks_pedestrians,
        true,
        if blocks_pedestrians {
            "blocked_all"
        } else {
            "vehicle_blocked"
        },
    )
}

/// Where a reported hazard lands on the graph. `add_blockade` and `impact_preview` share it, so the preview
/// shown to the operator covers exactly the edges the approved closure will block.
struct BlockadeFootprint {
    geocode: Value,
    street: String,
    edge_ids: Vec<String>,
    radius_m: f64,
    blocks_foot: bool,
    blocks_vehicle: bool,
    severity: String,
    is_major_road: bool,
}

/// `Ok(Err(geocode))` when the street cannot be placed on the graph unambiguously.
fn blockade_footprint(
    engine: &Engine,
    parsed_args: &AddBlockadeArgs,
) -> Result<std::result::Result<BlockadeFootprint, Value>> {
    let geocode_result = engine.warsaw_graph.geocode(
        &engine.database,
        &parsed_args.street,
        parsed_args.cross_street.as_deref(),
    )?;
    if geocode_result.get("found").and_then(|value| value.as_bool()) != Some(true) {
        return Ok(Err(geocode_result));
    }
    let resolved_street = geocode_result["street"]
        .as_str()
        .unwrap_or(&parsed_args.street)
        .to_string();
    let center_latitude = geocode_result["lat"].as_f64().unwrap_or(0.0);
    let center_longitude = geocode_result["lon"].as_f64().unwrap_or(0.0);
    let mut affected_edge_ids: Vec<String> =
        serde_json::from_value(geocode_result["edge_ids"].clone())?;

    let (default_radius, default_blocks_foot, default_blocks_vehicle, default_severity) =
        default_hazard_rules(&parsed_args.hazard_type, parsed_args.severity.as_deref());
    let radius_meters = parsed_args.radius_m.unwrap_or(default_radius);
    let blocks_foot = parsed_args.blocks_foot.unwrap_or(default_blocks_foot);
    let blocks_vehicle = parsed_args.blocks_vehicle.unwrap_or(default_blocks_vehicle);
    let severity_label = parsed_args
        .severity
        .as_deref()
        .unwrap_or(default_severity)
        .to_string();

    if radius_meters > 45.0 {
        let area_edge_ids = engine.warsaw_graph.compute_edges_in_radius(
            center_latitude,
            center_longitude,
            radius_meters,
            None,
        );
        if !area_edge_ids.is_empty() {
            affected_edge_ids = area_edge_ids;
        }
    } else {
        let street_edge_ids = engine.warsaw_graph.compute_edges_in_radius(
            center_latitude,
            center_longitude,
            radius_meters.max(40.0),
            Some(&resolved_street),
        );
        if !street_edge_ids.is_empty() {
            affected_edge_ids = street_edge_ids;
        }
    }

    let is_major_road = engine
        .warsaw_graph
        .is_any_edge_major(&affected_edge_ids, &resolved_street);
    Ok(Ok(BlockadeFootprint {
        geocode: geocode_result,
        street: resolved_street,
        edge_ids: affected_edge_ids,
        radius_m: radius_meters,
        blocks_foot,
        blocks_vehicle,
        severity: severity_label,
        is_major_road,
    }))
}

fn dispatch_tool(engine: &Engine, tool_name: &str, arguments: Value) -> Result<Value> {
    let serialized_params = serde_json::to_string(&arguments).unwrap_or_else(|_| "{}".to_string());
    match tool_name {
        "geocode" => {
            let parsed_args: GeocodeArgs = serde_json::from_value(arguments)?;
            engine.warsaw_graph.geocode(
                &engine.database,
                &parsed_args.street,
                parsed_args.cross_street.as_deref(),
            )
        }
        "locate_by_clues" => {
            let locate_request: LocateRequest = serde_json::from_value(arguments)?;
            locate_by_clues(&engine.database, &engine.warsaw_graph, &locate_request)
        }
        "analyze_photo" => {
            let parsed_args: AnalyzePhotoArgs = serde_json::from_value(arguments)?;
            analyze_photo(
                &engine.database,
                &engine.warsaw_graph,
                &engine.data_directory,
                Path::new(&parsed_args.image_path),
            )
        }
        "check_conflicts" => {
            let parsed_args: CheckConflictsArgs = serde_json::from_value(arguments)?;
            let geocode_result = engine.warsaw_graph.geocode(
                &engine.database,
                &parsed_args.street,
                parsed_args.cross_street.as_deref(),
            )?;
            if geocode_result.get("found").and_then(|value| value.as_bool()) != Some(true) {
                return Ok(json!({
                    "resolved": false,
                    "geocode": geocode_result
                }));
            }
            let edge_ids: Vec<String> = serde_json::from_value(geocode_result["edge_ids"].clone())?;
            let resolved_street = geocode_result["street"]
                .as_str()
                .unwrap_or(&parsed_args.street);
            let is_major_road = geocode_result["is_major_road"].as_bool().unwrap_or(false);
            let overlapping_blockades = engine
                .database
                .find_overlapping_blockades(&edge_ids, resolved_street)?;

            let requested_hazard = parsed_args
                .hazard_type
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty());

            let is_clearance_report = requested_hazard
                .map(|hazard| {
                    hazard.eq_ignore_ascii_case("cleared")
                        || hazard.eq_ignore_ascii_case("passable")
                })
                .unwrap_or(false);

            let conflict_type = if overlapping_blockades.is_empty() {
                "none"
            } else if is_clearance_report {
                "contradicts_active_blockade"
            } else if let Some(hazard) = requested_hazard {
                if overlapping_blockades
                    .iter()
                    .any(|blockade| blockade.hazard_type.eq_ignore_ascii_case(hazard))
                {
                    "corroborates_existing"
                } else {
                    "different_hazard_overlap"
                }
            } else {
                "active_blockade_present"
            };

            let recommended_action = match conflict_type {
                "none" if is_major_road => "request_permission_if_single_citizen",
                "none" => "add_blockade",
                "corroborates_existing" => "add_blockade_to_corroborate",
                _ => "request_permission_and_resolve_conflict",
            };

            let compact_overlapping: Vec<Value> = overlapping_blockades
                .into_iter()
                .take(5)
                .map(|blockade| {
                    json!({
                        "id": blockade.id,
                        "street": blockade.street_name,
                        "hazard_type": blockade.hazard_type,
                        "status": blockade.status,
                        "confirmed_count": blockade.confirmed_count,
                        "report_ids": blockade.report_ids,
                        "updated_at": blockade.updated_at
                    })
                })
                .collect();

            Ok(json!({
                "resolved": true,
                "street": resolved_street,
                "cross_street": geocode_result["cross_street"],
                "is_major_road": is_major_road,
                "conflict_type": conflict_type,
                "recommended_action": recommended_action,
                "overlapping_blockades": compact_overlapping
            }))
        }
        "add_blockade" => {
            let parsed_args: AddBlockadeArgs = serde_json::from_value(arguments)?;
            let footprint = match blockade_footprint(engine, &parsed_args)? {
                Ok(footprint) => footprint,
                Err(geocode_result) => {
                    return Ok(json!({
                        "saved": false,
                        "error": "Nie udało się jednoznacznie przypisać ulicy na grafie Warszawy.",
                        "geocode": geocode_result
                    }))
                }
            };
            let geocode_result = &footprint.geocode;
            let resolved_street = footprint.street.clone();
            let affected_edge_ids = footprint.edge_ids.clone();
            let radius_meters = footprint.radius_m;
            let blocks_foot = footprint.blocks_foot;
            let blocks_vehicle = footprint.blocks_vehicle;
            let severity_label = footprint.severity.as_str();
            let confidence_score = parsed_args.confidence.unwrap_or_else(|| {
                if parsed_args.source_tier.eq_ignore_ascii_case("responder") {
                    0.95
                } else {
                    0.65
                }
            });

            let is_major_road = footprint.is_major_road;
            let overlapping_blockades = engine
                .database
                .find_overlapping_blockades(&affected_edge_ids, &resolved_street)?;

            if is_major_road
                && parsed_args.source_tier.eq_ignore_ascii_case("citizen")
                && !parsed_args.operator_approved
                && overlapping_blockades.is_empty()
            {
                return Ok(json!({
                    "saved": false,
                    "permission_required": true,
                    "reason": format!(
                        "Zamknięcie głównej arterii ({}) na podstawie pojedynczego zgłoszenia obywatelskiego wymaga zatwierdzenia operatora przez ACP session/request_permission.",
                        resolved_street
                    ),
                    "proposed_blockade": {
                        "street": resolved_street,
                        "cross_street": geocode_result["cross_street"],
                        "hazard_type": parsed_args.hazard_type,
                        "radius_m": radius_meters,
                        "blocks_foot": blocks_foot,
                        "blocks_vehicle": blocks_vehicle,
                        "affected_edges_count": affected_edge_ids.len(),
                        "is_major_road": true
                    }
                }));
            }

            let raw_report_text = parsed_args
                .raw_text
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| match parsed_args.cross_street.as_deref() {
                    Some(cross) if !cross.trim().is_empty() => {
                        format!("{}: {} / {}", parsed_args.hazard_type, resolved_street, cross)
                    }
                    _ => format!("{}: {}", parsed_args.hazard_type, resolved_street),
                });

            let (saved_blockade, report_id, outcome_label, backup_path, _audit_hash) =
                engine.database.record_blockade_or_corroborate(
                    &raw_report_text,
                    &parsed_args.source_tier,
                    &resolved_street,
                    parsed_args.cross_street.as_deref(),
                    &parsed_args.hazard_type,
                    severity_label,
                    confidence_score,
                    &affected_edge_ids,
                    radius_meters,
                    blocks_foot,
                    blocks_vehicle,
                    parsed_args.operator_approved,
                    &serialized_params,
                )?;

            Ok(json!({
                "saved": true,
                "outcome": outcome_label,
                "report_id": report_id,
                "blockade": {
                    "id": saved_blockade.id,
                    "street": saved_blockade.street_name,
                    "hazard_type": saved_blockade.hazard_type,
                    "status": saved_blockade.status,
                    "radius_m": saved_blockade.radius_m,
                    "blocks_foot": saved_blockade.blocks_foot,
                    "blocks_vehicle": saved_blockade.blocks_vehicle,
                    "confirmed_count": saved_blockade.confirmed_count,
                    "report_ids": saved_blockade.report_ids,
                    "updated_at": saved_blockade.updated_at,
                    "edges_count": saved_blockade.edge_ids.len()
                },
                "citation": format!("[Blokada #{}], [Raport #{}]", saved_blockade.id, report_id),
                "backup_file": backup_path.file_name().and_then(|name| name.to_str())
            }))
        }
        "impact_preview" => {
            // Read-only twin of add_blockade: no report, no blockade, no backup, no audit entry.
            let parsed_args: AddBlockadeArgs = serde_json::from_value(arguments)?;
            let footprint = match blockade_footprint(engine, &parsed_args)? {
                Ok(footprint) => footprint,
                Err(geocode_result) => {
                    return Ok(json!({
                        "found": false,
                        "error": "Nie udało się jednoznacznie przypisać ulicy na grafie Warszawy.",
                        "geocode": geocode_result
                    }))
                }
            };
            let mut ambulance_impact = engine.warsaw_graph.ambulance_impact(
                &engine.database,
                &footprint.street,
                &footprint.edge_ids,
                footprint.blocks_vehicle,
            )?;
            let summary_pl = ambulance_impact
                .as_object_mut()
                .and_then(|obj| obj.remove("summary_pl"))
                .unwrap_or(Value::Null);
            Ok(json!({
                "found": true,
                "proposed": {
                    "street": footprint.street,
                    "cross_street": footprint.geocode["cross_street"],
                    "hazard_type": parsed_args.hazard_type,
                    "radius_m": footprint.radius_m,
                    "blocks_foot": footprint.blocks_foot,
                    "blocks_vehicle": footprint.blocks_vehicle,
                    "affected_edges_count": footprint.edge_ids.len(),
                    "is_major_road": footprint.is_major_road
                },
                "summary_pl": summary_pl,
                "ambulance_impact": ambulance_impact
            }))
        }
        "ambulance_coverage" => engine.warsaw_graph.ambulance_coverage(&engine.database),
        "clear_blockade" => {
            let parsed_args: ClearBlockadeArgs = serde_json::from_value(arguments)?;
            let (cleared_blockade, backup_path, audit_hash) = engine.database.clear_blockade(
                parsed_args.blockade_id,
                &parsed_args.reason,
                &parsed_args.actor,
                &serialized_params,
            )?;
            Ok(json!({
                "cleared": true,
                "blockade_id": cleared_blockade.id,
                "street": cleared_blockade.street_name,
                "status": cleared_blockade.status,
                "backup_file": backup_path.file_name().and_then(|name| name.to_str()),
                "audit_hash": audit_hash
            }))
        }
        "resolve_conflict" => {
            let parsed_args: ResolveConflictArgs = serde_json::from_value(arguments)?;
            let (resolved_blockade, backup_path, audit_hash) = engine.database.resolve_conflict(
                parsed_args.blockade_id,
                &parsed_args.resolution,
                &parsed_args.notes,
                &parsed_args.actor,
                &serialized_params,
            )?;
            Ok(json!({
                "resolved": true,
                "blockade_id": resolved_blockade.id,
                "street": resolved_blockade.street_name,
                "status": resolved_blockade.status,
                "backup_file": backup_path.file_name().and_then(|name| name.to_str()),
                "audit_hash": audit_hash
            }))
        }
        "route" => {
            let from_endpoint = extract_endpoint(&arguments, "from")?;
            let to_endpoint = extract_endpoint(&arguments, "to")?;
            let travel_mode = arguments
                .get("mode")
                .and_then(|value| value.as_str())
                .unwrap_or("ambulance")
                .to_string();
            let route_request = RouteRequest {
                from: from_endpoint,
                to: to_endpoint,
                mode: travel_mode,
            };
            engine
                .warsaw_graph
                .route(&engine.database, route_request, &serialized_params)
        }
        "find_nearest" => {
            let from_endpoint = extract_endpoint(&arguments, "from")?;
            let category = arguments
                .get("category")
                .and_then(|value| value.as_str())
                .context("missing 'category'")?
                .to_string();
            let travel_mode = arguments
                .get("mode")
                .and_then(|value| value.as_str())
                .unwrap_or("ambulance")
                .to_string();
            let nearest_request = NearestRequest {
                from: from_endpoint,
                category,
                mode: travel_mode,
            };
            engine
                .warsaw_graph
                .find_nearest(&engine.database, nearest_request, &serialized_params)
        }
        "list_blockades" => {
            let parsed_args: ListBlockadesArgs = if arguments.is_null() {
                ListBlockadesArgs {
                    include_cleared: false,
                }
            } else {
                serde_json::from_value(arguments)?
            };
            let blockades = engine.database.list_blockades(parsed_args.include_cleared)?;
            let total_matching = blockades.len();
            let mut compact_blockades: Vec<Value> = blockades
                .into_iter()
                .take(8)
                .map(|blockade| {
                    json!({
                        "id": blockade.id,
                        "street": blockade.street_name,
                        "hazard_type": blockade.hazard_type,
                        "status": blockade.status,
                        "blocks_foot": blockade.blocks_foot,
                        "blocks_vehicle": blockade.blocks_vehicle,
                        "confirmed_count": blockade.confirmed_count,
                        "report_ids": blockade.report_ids,
                        "updated_at": blockade.updated_at
                    })
                })
                .collect();
            while compact_blockades.len() > 1 {
                let candidate = json!({
                    "count": total_matching,
                    "returned_count": compact_blockades.len(),
                    "blockades": compact_blockades
                });
                if serde_json::to_string(&candidate)
                    .map(|text| text.len())
                    .unwrap_or(0)
                    <= 1320
                {
                    return Ok(candidate);
                }
                compact_blockades.pop();
            }
            Ok(json!({
                "count": total_matching,
                "returned_count": compact_blockades.len(),
                "blockades": compact_blockades
            }))
        }
        "verify_blackbox" => {
            let verification = engine.database.verify_audit_chain()?;
            let backups_count = std::fs::read_dir(&engine.database.backup_dir)
                .map(|entries| {
                    entries
                        .filter_map(|entry| entry.ok())
                        .filter(|entry| {
                            entry.path().extension().and_then(|ext| ext.to_str()) == Some("db")
                        })
                        .count()
                })
                .unwrap_or(0);
            Ok(json!({
                "valid": verification.valid,
                "total_entries": verification.total_entries,
                "last_hash": verification.last_hash,
                "error": verification.error,
                "backups_count": backups_count
            }))
        }
        unknown_tool => anyhow::bail!("Unknown tool '{unknown_tool}'"),
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "geocode",
            "description": "Fuzzy-match a Warsaw street name (handles Polish declensions) and optional cross street to exact graph node coordinates, road edge_ids, and nearby OSM landmarks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "street": { "type": "string", "description": "Warsaw street name in any Polish grammatical form." },
                    "cross_street": { "type": "string", "description": "Optional intersecting street name." }
                },
                "required": ["street"]
            }
        },
        {
            "name": "locate_by_clues",
            "description": "Triangulate a lost person's location in Warsaw using offline SQLite FTS5 + R-Tree co-occurrence of text clues and landmark types (no internet/GPS).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text_clues": { "type": "array", "items": { "type": "string" }, "description": "Visible shop names, tram stops, or partial street signs." },
                    "landmark_types": { "type": "array", "items": { "type": "string" }, "description": "Landmark categories like church, pharmacy, tram_stop, metro_station, park, convenience, hospital." },
                    "street_hint": { "type": "string", "description": "Optional partial or full street name seen nearby." },
                    "radius_m": { "type": "number", "description": "Search radius in meters (default 150)." }
                }
            }
        },
        {
            "name": "analyze_photo",
            "description": "Extract location clues from a local photo using fast offline CPU OCR first, falling back to local Ollama VLM only if OCR finds no text, then triangulate candidate Warsaw intersections.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "image_path": { "type": "string", "description": "Path to the local image file." }
                },
                "required": ["image_path"]
            }
        },
        {
            "name": "check_conflicts",
            "description": "Check if a Warsaw street has active blockades or if a proposed hazard/clearance report overlaps, corroborates, or contradicts active blockades.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "street": { "type": "string" },
                    "cross_street": { "type": "string" },
                    "hazard_type": { "type": "string", "description": "Optional hazard type, e.g. fire, fallen_tree, flood, downed_powerline, cleared" }
                },
                "required": ["street"]
            }
        },
        {
            "name": "add_blockade",
            "description": "Record a report and create or corroborate a road blockade in SQLite with automatic backup and SHA-256 Black Box audit logging.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "raw_text": { "type": "string", "description": "Optional original crisis report text." },
                    "street": { "type": "string" },
                    "cross_street": { "type": "string" },
                    "hazard_type": { "type": "string" },
                    "source_tier": { "type": "string", "enum": ["citizen", "responder", "operator"] },
                    "severity": { "type": "string", "enum": ["blocked_all", "vehicle_blocked", "passable"] },
                    "radius_m": { "type": "number" },
                    "blocks_foot": { "type": "boolean" },
                    "blocks_vehicle": { "type": "boolean" },
                    "confidence": { "type": "number" }
                },
                "required": ["street", "hazard_type"]
            }
        },
        {
            "name": "impact_preview",
            "description": "Read-only preview of add_blockade: how the proposed closure changes ambulance access from the nearest hospitals (crossings losing access, minutes of delay, crossings pushed past the 8-minute target, worst places with OSM citations). Writes nothing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "street": { "type": "string" },
                    "cross_street": { "type": "string" },
                    "hazard_type": { "type": "string" },
                    "severity": { "type": "string", "enum": ["blocked_all", "vehicle_blocked", "passable"] },
                    "radius_m": { "type": "number" },
                    "blocks_foot": { "type": "boolean" },
                    "blocks_vehicle": { "type": "boolean" }
                },
                "required": ["street", "hazard_type"]
            }
        },
        {
            "name": "clear_blockade",
            "description": "Mark an active blockade as cleared after verification, creating a backup and Black Box audit entry.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "blockade_id": { "type": "integer" },
                    "reason": { "type": "string" },
                    "actor": { "type": "string" }
                },
                "required": ["blockade_id", "reason"]
            }
        },
        {
            "name": "resolve_conflict",
            "description": "Resolve a conflicting blockade report (status='conflict') by setting it to 'confirmed' or 'cleared', with backup and Black Box logging.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "blockade_id": { "type": "integer" },
                    "resolution": { "type": "string", "enum": ["confirm", "clear"] },
                    "notes": { "type": "string" },
                    "actor": { "type": "string" }
                },
                "required": ["blockade_id", "resolution"]
            }
        },
        {
            "name": "route",
            "description": "Compute deterministic Dijkstra shortest safe route in Warsaw avoiding active blockades, with soft danger buffers, Plan B backup route, real OSM landmarks, and exact meter distances.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": "Start intersection (e.g. 'Marszałkowska / Świętokrzyska'), street, POI name, or node_id." },
                    "to": { "type": "string", "description": "Destination intersection, street, POI name, or node_id." },
                    "mode": { "type": "string", "enum": ["ambulance", "vehicle", "foot"] }
                },
                "required": ["from", "to"]
            }
        },
        {
            "name": "find_nearest",
            "description": "Find the closest reachable Warsaw facility of a given category (hospital, pharmacy, shelter, police, fire_station, metro_station) avoiding active blockades.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": "Start intersection, street, POI name, or node_id." },
                    "category": { "type": "string" },
                    "mode": { "type": "string", "enum": ["ambulance", "vehicle", "foot"] }
                },
                "required": ["from", "category"]
            }
        },
        {
            "name": "list_blockades",
            "description": "List current road blockades and conflicts from SQLite.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_cleared": { "type": "boolean" }
                }
            }
        },
        {
            "name": "verify_blackbox",
            "description": "Cryptographically verify the entire SHA-256 hash chain in audit_log and report backup status.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }
    ])
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum MessageFraming {
    NewlineJson,
    ContentLength,
}

fn read_mcp_message<R: BufRead>(reader: &mut R) -> io::Result<Option<(String, MessageFraming)>> {
    loop {
        let mut input_line = String::new();
        let bytes_read = reader.read_line(&mut input_line)?;
        if bytes_read == 0 {
            return Ok(None);
        }
        let trimmed_line = input_line.trim();
        if trimmed_line.is_empty() {
            continue;
        }
        if let Some(length_text) = trimmed_line.strip_prefix("Content-Length:") {
            let content_length: usize = length_text
                .trim()
                .parse()
                .map_err(|parse_error| io::Error::new(io::ErrorKind::InvalidData, parse_error))?;
            loop {
                let mut header_line = String::new();
                let header_bytes = reader.read_line(&mut header_line)?;
                if header_bytes == 0 || header_line.trim().is_empty() {
                    break;
                }
            }
            let mut body_buffer = vec![0u8; content_length];
            reader.read_exact(&mut body_buffer)?;
            let body_text = String::from_utf8(body_buffer)
                .map_err(|utf8_error| io::Error::new(io::ErrorKind::InvalidData, utf8_error))?;
            return Ok(Some((body_text, MessageFraming::ContentLength)));
        }
        return Ok(Some((trimmed_line.to_string(), MessageFraming::NewlineJson)));
    }
}

fn write_mcp_message<W: Write>(
    writer: &mut W,
    payload: &Value,
    framing: MessageFraming,
) -> io::Result<()> {
    let serialized_payload = serde_json::to_string(payload).map_err(io::Error::other)?;
    match framing {
        MessageFraming::NewlineJson => {
            writer.write_all(serialized_payload.as_bytes())?;
            writer.write_all(b"\n")?;
        }
        MessageFraming::ContentLength => {
            let header = format!("Content-Length: {}\r\n\r\n", serialized_payload.len());
            writer.write_all(header.as_bytes())?;
            writer.write_all(serialized_payload.as_bytes())?;
        }
    }
    writer.flush()
}

fn handle_jsonrpc_request(engine: &Engine, request_payload: &Value) -> Option<Value> {
    let request_id_opt = request_payload.get("id").cloned();
    let method_name = request_payload
        .get("method")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let method_params = request_payload
        .get("params")
        .cloned()
        .unwrap_or(Value::Null);

    if request_id_opt.is_none() || method_name.starts_with("notifications/") {
        return None;
    }
    let request_id = request_id_opt.unwrap();

    let method_outcome = match method_name {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {
                "tools": { "listChanged": false }
            },
            "serverInfo": {
                "name": "crisis-engine",
                "version": "0.1.0"
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({
            "tools": tool_definitions()
        })),
        "tools/call" => {
            let tool_name = method_params
                .get("name")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            let tool_arguments = method_params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            match dispatch_tool(engine, tool_name, tool_arguments) {
                Ok(tool_result) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string(&tool_result).unwrap_or_else(|_| "{}".to_string())
                    }],
                    "isError": false
                })),
                Err(tool_error) => Ok(json!({
                    "content": [{
                        "type": "text",
                        "text": serde_json::to_string(&json!({ "error": tool_error.to_string() })).unwrap_or_else(|_| "{}".to_string())
                    }],
                    "isError": true
                })),
            }
        }
        unknown_method => Err((-32601, format!("Method not found: {unknown_method}"))),
    };

    Some(match method_outcome {
        Ok(result_value) => json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": result_value
        }),
        Err((error_code, error_message)) => json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "error": { "code": error_code, "message": error_message }
        }),
    })
}

fn run_mcp_stdio(engine: &Engine) -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());

    while let Some((raw_message, framing)) = read_mcp_message(&mut reader)? {
        match serde_json::from_str::<Value>(&raw_message) {
            Ok(parsed_request) => {
                if let Some(response_payload) = handle_jsonrpc_request(engine, &parsed_request) {
                    write_mcp_message(&mut writer, &response_payload, framing)?;
                }
            }
            Err(parse_error) => {
                let error_response = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {parse_error}") }
                });
                write_mcp_message(&mut writer, &error_response, framing)?;
            }
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli_arguments: Vec<String> = env::args().skip(1).collect();

    if cli_arguments.first().map(|arg| arg.as_str()) == Some("list-tools") {
        println!("{}", serde_json::to_string_pretty(&tool_definitions())?);
        return Ok(());
    }

    let engine_config = EngineConfig::from_env();
    let engine = Engine::init(&engine_config)?;

    match cli_arguments.first().map(|arg| arg.as_str()) {
        Some("call") => {
            let tool_name = cli_arguments
                .get(1)
                .context("usage: crisis-engine call <tool> '<json>'")?;
            let raw_arguments = cli_arguments.get(2).map(String::as_str).unwrap_or("{}");
            let parsed_arguments: Value = serde_json::from_str(raw_arguments)
                .with_context(|| format!("invalid JSON args: {raw_arguments}"))?;
            let tool_output = dispatch_tool(&engine, tool_name, parsed_arguments)?;
            println!("{}", serde_json::to_string_pretty(&tool_output)?);
        }
        Some("verify-blackbox") => {
            let verification_output = dispatch_tool(&engine, "verify_blackbox", json!({}))?;
            println!("{}", serde_json::to_string_pretty(&verification_output)?);
        }
        Some("mcp") | None => {
            run_mcp_stdio(&engine)?;
        }
        Some(unknown_subcommand) => {
            anyhow::bail!(
                "Unknown subcommand '{unknown_subcommand}'. Supported: [mcp], list-tools, call <tool> '<json>', verify-blackbox"
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn build_test_engine(test_name: &str) -> (Engine, PathBuf) {
        let timestamp_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let test_root_dir = std::env::temp_dir().join(format!("nk_int_{test_name}_{timestamp_nanos}"));
        let data_directory = test_root_dir.join("data");
        let backup_directory = data_directory.join("backups");
        fs::create_dir_all(&backup_directory).unwrap();

        let sample_graph_json = json!({
            "nodes": [
                {"id": 1, "lat": 52.2348, "lon": 21.0085},
                {"id": 2, "lat": 52.2356, "lon": 21.0168},
                {"id": 3, "lat": 52.2297, "lon": 21.0122},
                {"id": 4, "lat": 52.2305, "lon": 21.0185},
                {"id": 5, "lat": 52.2286, "lon": 21.0029},
                {"id": 6, "lat": 52.2341, "lon": 21.0018}
            ],
            "edges": [
                {"edge_id": "e_1_0", "from": 1, "to": 2, "street": "Świętokrzyska", "highway": "secondary", "length_m": 570.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_1_0", "from": 2, "to": 1, "street": "Świętokrzyska", "highway": "secondary", "length_m": 570.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_2_0", "from": 1, "to": 3, "street": "Marszałkowska", "highway": "primary", "length_m": 620.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_2_0", "from": 3, "to": 1, "street": "Marszałkowska", "highway": "primary", "length_m": 620.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_3_0", "from": 3, "to": 4, "street": "Aleje Jerozolimskie", "highway": "primary", "length_m": 440.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_3_0", "from": 4, "to": 3, "street": "Aleje Jerozolimskie", "highway": "primary", "length_m": 440.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_4_0", "from": 4, "to": 2, "street": "Nowy Świat", "highway": "secondary", "length_m": 580.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_4_0", "from": 2, "to": 4, "street": "Nowy Świat", "highway": "secondary", "length_m": 580.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_5_0", "from": 5, "to": 3, "street": "Aleje Jerozolimskie", "highway": "primary", "length_m": 640.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_5_0", "from": 3, "to": 5, "street": "Aleje Jerozolimskie", "highway": "primary", "length_m": 640.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_6_0", "from": 5, "to": 6, "street": "Emilii Plater", "highway": "secondary", "length_m": 615.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_6_0", "from": 6, "to": 5, "street": "Emilii Plater", "highway": "secondary", "length_m": 615.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_7_0", "from": 6, "to": 1, "street": "Świętokrzyska", "highway": "secondary", "length_m": 460.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_7_0", "from": 1, "to": 6, "street": "Świętokrzyska", "highway": "secondary", "length_m": 460.0, "drivable": true, "walkable": true, "major": true}
            ]
        });

        let graph_file_path = data_directory.join("warsaw_graph.json");
        fs::write(
            &graph_file_path,
            serde_json::to_string(&sample_graph_json).unwrap(),
        )
        .unwrap();

        let engine_config = EngineConfig {
            db_path: data_directory.join("crisis.db"),
            graph_path: graph_file_path,
            data_dir: data_directory,
            backup_dir: backup_directory,
        };
        let engine = Engine::init(&engine_config).unwrap();

        engine
            .database
            .insert_poi(
                "node/101",
                "Apteka Świętokrzyska",
                "pharmacy",
                "Świętokrzyska",
                52.2349,
                21.0087,
            )
            .unwrap();
        engine
            .database
            .insert_poi(
                "node/102",
                "Żabka",
                "convenience",
                "Świętokrzyska",
                52.2350,
                21.0083,
            )
            .unwrap();
        engine
            .database
            .insert_poi(
                "node/103",
                "Metro Świętokrzyska",
                "metro_station",
                "Marszałkowska",
                52.2347,
                21.0086,
            )
            .unwrap();
        engine
            .database
            .insert_poi(
                "node/104",
                "Szpital Centrum",
                "hospital",
                "Nowy Świat",
                52.2356,
                21.0169,
            )
            .unwrap();

        (engine, test_root_dir)
    }

    #[test]
    fn test_permission_gate_dynamic_reroute_and_conflict_resolution() {
        let (engine, test_root_dir) = build_test_engine("reroute");

        let geocode_result = dispatch_tool(
            &engine,
            "geocode",
            json!({"street": "na Marszałkowskiej", "cross_street": "Świętokrzyskiej"}),
        )
        .unwrap();
        assert_eq!(geocode_result["found"], true);
        assert_eq!(geocode_result["street"], "Marszałkowska");

        let unapproved_result = dispatch_tool(
            &engine,
            "add_blockade",
            json!({
                "raw_text": "Drzewo na Świętokrzyskiej przy Marszałkowskiej",
                "street": "Świętokrzyskiej",
                "cross_street": "Marszałkowskiej",
                "hazard_type": "fallen_tree",
                "source_tier": "citizen",
                "operator_approved": false
            }),
        )
        .unwrap();
        assert_eq!(unapproved_result["saved"], false);
        assert_eq!(unapproved_result["permission_required"], true);

        let approved_result = dispatch_tool(
            &engine,
            "add_blockade",
            json!({
                "raw_text": "Drzewo na Świętokrzyskiej przy Marszałkowskiej",
                "street": "Świętokrzyskiej",
                "cross_street": "Marszałkowskiej",
                "hazard_type": "fallen_tree",
                "source_tier": "citizen",
                "operator_approved": true
            }),
        )
        .unwrap();
        assert_eq!(approved_result["saved"], true);
        let blockade_id = approved_result["blockade"]["id"].as_i64().unwrap();

        let ambulance_route = dispatch_tool(
            &engine,
            "route",
            json!({
                "from": {"node_id": 1},
                "to": {"node_id": 2},
                "mode": "ambulance"
            }),
        )
        .unwrap();
        assert_eq!(ambulance_route["found"], true);
        let avoided_blockades = ambulance_route["avoided_blockades"].as_array().unwrap();
        assert!(
            !avoided_blockades.is_empty(),
            "expected detour around blockade #{blockade_id}"
        );
        assert!(ambulance_route["total_distance_m"].as_f64().unwrap() > 1000.0);

        let pedestrian_route = dispatch_tool(
            &engine,
            "route",
            json!({
                "from": {"node_id": 1},
                "to": {"node_id": 2},
                "mode": "foot"
            }),
        )
        .unwrap();
        assert_eq!(pedestrian_route["found"], true);
        assert!(pedestrian_route["total_distance_m"].as_f64().unwrap() < 700.0);

        let conflict_result = dispatch_tool(
            &engine,
            "add_blockade",
            json!({
                "raw_text": "Droga na Świętokrzyskiej przejezdna!",
                "street": "Świętokrzyskiej",
                "cross_street": "Marszałkowskiej",
                "hazard_type": "cleared",
                "source_tier": "responder"
            }),
        )
        .unwrap();
        assert_eq!(conflict_result["blockade"]["status"], "conflict");

        let resolved_result = dispatch_tool(
            &engine,
            "resolve_conflict",
            json!({
                "blockade_id": blockade_id,
                "resolution": "clear",
                "notes": "Potwierdzone przez patrol"
            }),
        )
        .unwrap();
        assert_eq!(resolved_result["status"], "cleared");

        let blackbox_status = dispatch_tool(&engine, "verify_blackbox", json!({})).unwrap();
        assert_eq!(blackbox_status["valid"], true);
        assert!(blackbox_status["backups_count"].as_u64().unwrap() >= 3);

        let _ = fs::remove_dir_all(test_root_dir);
    }

    #[test]
    fn test_fire_blocks_both_foot_and_vehicle_and_clear_reopens_route() {
        let (engine, test_root_dir) = build_test_engine("fire_clear");

        let fire_blockade = dispatch_tool(
            &engine,
            "add_blockade",
            json!({
                "raw_text": "Pożar na Świętokrzyskiej przy Marszałkowskiej!",
                "street": "Świętokrzyskiej",
                "cross_street": "Marszałkowskiej",
                "hazard_type": "fire",
                "source_tier": "responder"
            }),
        )
        .unwrap();
        assert_eq!(fire_blockade["saved"], true);
        assert_eq!(fire_blockade["blockade"]["blocks_foot"], true);
        assert_eq!(fire_blockade["blockade"]["blocks_vehicle"], true);
        let blockade_id = fire_blockade["blockade"]["id"].as_i64().unwrap();

        // Even pedestrians must detour around a fire
        let foot_detour = dispatch_tool(
            &engine,
            "route",
            json!({ "from_node": 1, "to_node": 2, "mode": "foot" }),
        )
        .unwrap();
        assert_eq!(foot_detour["found"], true);
        assert!(!foot_detour["avoided_blockades"].as_array().unwrap().is_empty());
        assert!(foot_detour["total_distance_m"].as_f64().unwrap() > 1000.0);

        // Clearing the blockade reopens the direct 570m path immediately
        let cleared = dispatch_tool(
            &engine,
            "clear_blockade",
            json!({ "blockade_id": blockade_id, "reason": "Pożar ugaszony" }),
        )
        .unwrap();
        assert_eq!(cleared["cleared"], true);
        assert_eq!(cleared["status"], "cleared");

        let reopened_route = dispatch_tool(
            &engine,
            "route",
            json!({ "from_node": 1, "to_node": 2, "mode": "foot" }),
        )
        .unwrap();
        assert_eq!(reopened_route["found"], true);
        assert!(reopened_route["avoided_blockades"].as_array().unwrap().is_empty());
        assert!(reopened_route["total_distance_m"].as_f64().unwrap() < 700.0);

        let _ = fs::remove_dir_all(test_root_dir);
    }

    #[test]
    fn test_impact_preview_is_read_only_and_covers_the_same_edges_as_add_blockade() {
        let (engine, test_root_dir) = build_test_engine("impact_preview");
        let fire_args = json!({
            "street": "Marszałkowska",
            "hazard_type": "fire",
            "source_tier": "responder"
        });
        let audit_before = dispatch_tool(&engine, "verify_blackbox", json!({})).unwrap();

        let preview = dispatch_tool(&engine, "impact_preview", fire_args.clone()).unwrap();
        assert_eq!(preview["found"], true);
        assert_eq!(preview["ambulance_impact"]["available"], true);
        assert!(preview["summary_pl"]
            .as_str()
            .unwrap()
            .starts_with("Zamknięcie: Marszałkowska."));
        let preview_bytes = serde_json::to_string(&preview).unwrap().len();
        assert!(preview_bytes < 1600, "preview too large for the model: {preview_bytes} bytes");

        let audit_after = dispatch_tool(&engine, "verify_blackbox", json!({})).unwrap();
        assert_eq!(audit_after["total_entries"], audit_before["total_entries"]);
        assert_eq!(audit_after["backups_count"], audit_before["backups_count"]);
        assert!(engine.database.list_blockades(true).unwrap().is_empty());

        let saved = dispatch_tool(&engine, "add_blockade", fire_args).unwrap();
        assert_eq!(saved["saved"], true);
        assert_eq!(
            preview["proposed"]["affected_edges_count"],
            saved["blockade"]["edges_count"]
        );

        let unknown = dispatch_tool(
            &engine,
            "impact_preview",
            json!({"street": "Zupełnie Nieznana Aleja", "hazard_type": "fire"}),
        )
        .unwrap();
        assert_eq!(unknown["found"], false);

        let coverage = dispatch_tool(&engine, "ambulance_coverage", json!({})).unwrap();
        assert_eq!(coverage["hospitals"], 1);
        assert_eq!(coverage["active_blockades"], 1);

        let _ = fs::remove_dir_all(test_root_dir);
    }

    #[test]
    fn test_check_conflicts_corroboration_and_unknown_street() {
        let (engine, test_root_dir) = build_test_engine("conflicts");

        let unknown_street = dispatch_tool(
            &engine,
            "geocode",
            json!({ "street": "NieistniejacaUlica999" }),
        )
        .unwrap();
        assert_eq!(unknown_street["found"], false);

        let before = dispatch_tool(
            &engine,
            "check_conflicts",
            json!({
                "street": "Świętokrzyska",
                "cross_street": "Marszałkowska",
                "hazard_type": "flood"
            }),
        )
        .unwrap();
        assert_eq!(before["conflict_type"], "none");

        let first = dispatch_tool(
            &engine,
            "add_blockade",
            json!({
                "raw_text": "Zalana Świętokrzyska",
                "street": "Świętokrzyska",
                "cross_street": "Marszałkowska",
                "hazard_type": "flood",
                "source_tier": "responder"
            }),
        )
        .unwrap();
        assert_eq!(first["blockade"]["confirmed_count"], 1);

        let corroboration_check = dispatch_tool(
            &engine,
            "check_conflicts",
            json!({
                "street": "Świętokrzyska",
                "cross_street": "Marszałkowska",
                "hazard_type": "flood"
            }),
        )
        .unwrap();
        assert_eq!(corroboration_check["conflict_type"], "corroborates_existing");

        let second = dispatch_tool(
            &engine,
            "add_blockade",
            json!({
                "raw_text": "Potwierdzam zalanie Świętokrzyskiej",
                "street": "Świętokrzyska",
                "cross_street": "Marszałkowska",
                "hazard_type": "flood",
                "source_tier": "citizen"
            }),
        )
        .unwrap();
        assert_eq!(second["outcome"], "corroborated");
        assert_eq!(second["blockade"]["confirmed_count"], 2);

        let contradiction_check = dispatch_tool(
            &engine,
            "check_conflicts",
            json!({
                "street": "Świętokrzyska",
                "cross_street": "Marszałkowska",
                "hazard_type": "cleared"
            }),
        )
        .unwrap();
        assert_eq!(
            contradiction_check["conflict_type"],
            "contradicts_active_blockade"
        );

        let _ = fs::remove_dir_all(test_root_dir);
    }

    #[test]
    fn test_locate_by_clues_and_nearest_hospital() {
        let (engine, test_root_dir) = build_test_engine("locate");

        let location_result = dispatch_tool(
            &engine,
            "locate_by_clues",
            json!({
                "text_clues": ["Żabka", "Apteka"],
                "landmark_types": ["metro_station", "pharmacy"],
                "street_hint": "Święto"
            }),
        )
        .unwrap();
        assert_eq!(location_result["found"], true);
        assert!(!location_result["candidates"].as_array().unwrap().is_empty());

        let nearest_hospital = dispatch_tool(
            &engine,
            "find_nearest",
            json!({
                "from": {"node_id": 1},
                "category": "hospital",
                "mode": "ambulance"
            }),
        )
        .unwrap();
        assert_eq!(nearest_hospital["found"], true);
        assert_eq!(nearest_hospital["target_poi"]["name"], "Szpital Centrum");

        let _ = fs::remove_dir_all(test_root_dir);
    }

    #[test]
    fn test_disjoint_backup_route_plan_b() {
        let (engine, test_root_dir) = build_test_engine("plan_b");

        // Primary route 1 -> 2 is direct along Świętokrzyska (570m);
        // Plan B should use Marszałkowska -> Aleje Jerozolimskie -> Nowy Świat (1640m).
        let route_result = dispatch_tool(
            &engine,
            "route",
            json!({
                "from": {"node_id": 1},
                "to": {"node_id": 2},
                "mode": "ambulance"
            }),
        )
        .unwrap();
        assert_eq!(route_result["found"], true);
        assert_eq!(route_result["total_distance_m"], 570.0);

        let backup_route = &route_result["backup_route"];
        assert!(!backup_route.is_null(), "expected Plan B backup_route");
        assert_eq!(backup_route["total_distance_m"], 1640.0);
        let via_streets: Vec<String> =
            serde_json::from_value(backup_route["via_streets"].clone()).unwrap();
        assert!(via_streets.iter().any(|street| street == "Marszałkowska"));
        assert!(via_streets.iter().any(|street| street == "Aleje Jerozolimskie"));
        assert!(backup_route["summary_pl"]
            .as_str()
            .unwrap_or("")
            .starts_with("Plan B"));

        let _ = fs::remove_dir_all(test_root_dir);
    }

    #[test]
    fn test_soft_danger_buffer_steers_away_from_nearby_fire() {
        let timestamp_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let test_root_dir =
            std::env::temp_dir().join(format!("nk_int_softbuf_{timestamp_nanos}"));
        let data_directory = test_root_dir.join("data");
        let backup_directory = data_directory.join("backups");
        fs::create_dir_all(&backup_directory).unwrap();

        // Corridor A (1 -> 2 -> 3, "BliskaPożaru", 400m total) passes ~110m from fire at node 10-11 ("Ogniskowa").
        // Corridor B (1 -> 4 -> 3, "BezpiecznaAleja", 600m total) passes ~450m north, outside the 160m soft buffer.
        let custom_graph_json = json!({
            "nodes": [
                {"id": 1,  "lat": 52.2300, "lon": 21.0000},
                {"id": 2,  "lat": 52.2300, "lon": 21.0030},
                {"id": 3,  "lat": 52.2300, "lon": 21.0060},
                {"id": 4,  "lat": 52.2340, "lon": 21.0030},
                {"id": 10, "lat": 52.2293, "lon": 21.0028},
                {"id": 11, "lat": 52.2293, "lon": 21.0032}
            ],
            "edges": [
                {"edge_id": "e_close_1", "from": 1, "to": 2, "street": "BliskaPożaru", "highway": "primary", "length_m": 200.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_close_2", "from": 2, "to": 3, "street": "BliskaPożaru", "highway": "primary", "length_m": 200.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_safe_1",  "from": 1, "to": 4, "street": "BezpiecznaAleja", "highway": "primary", "length_m": 300.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_safe_2",  "from": 4, "to": 3, "street": "BezpiecznaAleja", "highway": "primary", "length_m": 300.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_fire_0",  "from": 10, "to": 11, "street": "Ogniskowa", "highway": "residential", "length_m": 30.0, "drivable": true, "walkable": true, "major": false}
            ]
        });

        let graph_file_path = data_directory.join("warsaw_graph.json");
        fs::write(
            &graph_file_path,
            serde_json::to_string(&custom_graph_json).unwrap(),
        )
        .unwrap();

        let engine = Engine::init(&EngineConfig {
            db_path: data_directory.join("crisis.db"),
            graph_path: graph_file_path,
            data_dir: data_directory,
            backup_dir: backup_directory,
        })
        .unwrap();

        // Before fire: chooses shorter BliskaPożaru (400m)
        let route_before = dispatch_tool(
            &engine,
            "route",
            json!({ "from_node": 1, "to_node": 3, "mode": "ambulance" }),
        )
        .unwrap();
        assert_eq!(route_before["total_distance_m"], 400.0);
        assert_eq!(route_before["soft_danger_buffer_active"], false);

        // Add fire on Ogniskowa with 80m hard radius -> 160m soft buffer covers BliskaPożaru (~111m away) without hard-blocking it!
        let fire_added = dispatch_tool(
            &engine,
            "add_blockade",
            json!({
                "raw_text": "Pożar budynku na Ogniskowej",
                "street": "Ogniskowa",
                "hazard_type": "fire",
                "radius_m": 80.0,
                "source_tier": "responder"
            }),
        )
        .unwrap();
        assert_eq!(fire_added["saved"], true);

        // After fire: soft buffer (2.5x penalty on BliskaPożaru -> 1000m effective cost) steers onto BezpiecznaAleja (600m)!
        let route_after = dispatch_tool(
            &engine,
            "route",
            json!({ "from_node": 1, "to_node": 3, "mode": "ambulance" }),
        )
        .unwrap();
        assert_eq!(route_after["soft_danger_buffer_active"], true);
        assert_eq!(route_after["total_distance_m"], 600.0);
        assert!(route_after["instructions_md"]
            .as_str()
            .unwrap_or("")
            .contains("BezpiecznaAleja"));

        let _ = fs::remove_dir_all(test_root_dir);
    }

    #[test]
    fn test_backup_route_is_null_when_only_single_corridor_exists_and_tree_has_no_soft_buffer() {
        let (engine, test_root_dir) = build_test_engine("single_corridor");

        // Block Marszałkowska (1-3) and Emilii Plater (5-6) with fire so ONLY Świętokrzyska (1-2) connects 1 -> 2.
        dispatch_tool(
            &engine,
            "add_blockade",
            json!({
                "raw_text": "Pożar na Marszałkowskiej",
                "street": "Marszałkowska",
                "cross_street": "Aleje Jerozolimskie",
                "hazard_type": "fire",
                "source_tier": "responder"
            }),
        )
        .unwrap();
        let powerline_blockade = dispatch_tool(
            &engine,
            "add_blockade",
            json!({
                "raw_text": "Zerwana linia na Emilii Plater",
                "street": "Emilii Plater",
                "cross_street": "Aleje Jerozolimskie",
                "hazard_type": "downed_powerline",
                "source_tier": "responder"
            }),
        )
        .unwrap();
        assert_eq!(powerline_blockade["saved"], true);

        // Only direct edge 1 -> 2 remains open, so overlap >= 80% -> backup_route must be null.
        let single_route = dispatch_tool(
            &engine,
            "route",
            json!({ "from_node": 1, "to_node": 2, "mode": "ambulance" }),
        )
        .unwrap();
        assert_eq!(single_route["found"], true);
        assert!(
            single_route["backup_route"].is_null(),
            "expected null backup_route when no disjoint corridor exists, got: {}",
            single_route["backup_route"]
        );

        let _ = fs::remove_dir_all(test_root_dir);

        // Verify non-area hazard (fallen_tree, 35m radius) does NOT activate soft_danger_buffer_active,
        // whereas downed_powerline (65m radius -> 130m soft buffer) DOES.
        let timestamp_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tree_root_dir =
            std::env::temp_dir().join(format!("nk_int_tree_vs_power_{timestamp_nanos}"));
        let data_directory = tree_root_dir.join("data");
        let backup_directory = data_directory.join("backups");
        fs::create_dir_all(&backup_directory).unwrap();

        let two_corridor_graph = json!({
            "nodes": [
                {"id": 1,  "lat": 52.2300, "lon": 21.0000},
                {"id": 2,  "lat": 52.2300, "lon": 21.0030},
                {"id": 3,  "lat": 52.2300, "lon": 21.0060},
                {"id": 4,  "lat": 52.2340, "lon": 21.0030},
                {"id": 10, "lat": 52.2293, "lon": 21.0028},
                {"id": 11, "lat": 52.2293, "lon": 21.0032}
            ],
            "edges": [
                {"edge_id": "e_close_1", "from": 1, "to": 2, "street": "BliskaDroga", "highway": "primary", "length_m": 200.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_close_2", "from": 2, "to": 3, "street": "BliskaDroga", "highway": "primary", "length_m": 200.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_safe_1",  "from": 1, "to": 4, "street": "DalekaAleja", "highway": "primary", "length_m": 300.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_safe_2",  "from": 4, "to": 3, "street": "DalekaAleja", "highway": "primary", "length_m": 300.0, "drivable": true, "walkable": true, "major": true},
                {"edge_id": "e_haz_0",   "from": 10, "to": 11, "street": "Boczna", "highway": "residential", "length_m": 30.0, "drivable": true, "walkable": true, "major": false}
            ]
        });
        let graph_file_path = data_directory.join("warsaw_graph.json");
        fs::write(
            &graph_file_path,
            serde_json::to_string(&two_corridor_graph).unwrap(),
        )
        .unwrap();
        let tree_engine = Engine::init(&EngineConfig {
            db_path: data_directory.join("crisis.db"),
            graph_path: graph_file_path,
            data_dir: data_directory,
            backup_dir: backup_directory,
        })
        .unwrap();

        let tree_blk = dispatch_tool(
            &tree_engine,
            "add_blockade",
            json!({
                "raw_text": "Zwalone drzewo na Bocznej",
                "street": "Boczna",
                "hazard_type": "fallen_tree",
                "source_tier": "responder"
            }),
        )
        .unwrap();
        let tree_route = dispatch_tool(
            &tree_engine,
            "route",
            json!({ "from_node": 1, "to_node": 3, "mode": "ambulance" }),
        )
        .unwrap();
        assert_eq!(tree_route["soft_danger_buffer_active"], false);
        assert_eq!(tree_route["total_distance_m"], 400.0);

        dispatch_tool(
            &tree_engine,
            "clear_blockade",
            json!({ "blockade_id": tree_blk["blockade"]["id"], "reason": "Usunięto drzewo" }),
        )
        .unwrap();

        dispatch_tool(
            &tree_engine,
            "add_blockade",
            json!({
                "raw_text": "Zerwane kable pod napięciem na Bocznej",
                "street": "Boczna",
                "hazard_type": "downed_powerline",
                "source_tier": "responder"
            }),
        )
        .unwrap();
        let powerline_route = dispatch_tool(
            &tree_engine,
            "route",
            json!({ "from_node": 1, "to_node": 3, "mode": "ambulance" }),
        )
        .unwrap();
        assert_eq!(powerline_route["soft_danger_buffer_active"], true);
        assert_eq!(powerline_route["total_distance_m"], 600.0);

        let _ = fs::remove_dir_all(tree_root_dir);
    }

    #[test]
    fn test_fast_cpu_ocr_pipeline_without_vlm() {
        let (engine, test_root_dir) = build_test_engine("ocr");
        // The app reads with data/tessdata (pol+eng); the bare system model scores this blocky
        // font below the OCR confidence cut-off.
        let repo_tessdata = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/tessdata");
        let test_tessdata = test_root_dir.join("data").join("tessdata");
        fs::create_dir_all(&test_tessdata).unwrap();
        for model_file in fs::read_dir(&repo_tessdata).into_iter().flatten().flatten() {
            fs::copy(model_file.path(), test_tessdata.join(model_file.file_name())).unwrap();
        }

        let pbm_banner = build_bitmap_banner("APTEKA");
        let pbm_file_path = test_root_dir.join("sign.pbm");
        fs::write(&pbm_file_path, pbm_banner).unwrap();
        let photo_result = dispatch_tool(
            &engine,
            "analyze_photo",
            json!({ "image_path": pbm_file_path.to_string_lossy() }),
        )
        .unwrap();
        assert_eq!(photo_result["used_vlm"], false);
        assert!(
            photo_result["ocr_raw"]
                .as_str()
                .unwrap_or("")
                .to_ascii_uppercase()
                .contains("APTEKA"),
            "expected OCR to read APTEKA, got: {}",
            photo_result
        );
        assert_eq!(photo_result["found"], true);

        let _ = fs::remove_dir_all(test_root_dir);
    }

    fn build_bitmap_banner(banner_text: &str) -> String {
        let letter_bitmap = |letter: char| -> [&'static str; 7] {
            match letter {
                'A' => [".###.", "#...#", "#...#", "#####", "#...#", "#...#", "#...#"],
                'P' => ["####.", "#...#", "#...#", "####.", "#....", "#....", "#...."],
                'T' => ["#####", "..#..", "..#..", "..#..", "..#..", "..#..", "..#.."],
                'E' => ["#####", "#....", "#....", "####.", "#....", "#....", "#####"],
                'K' => ["#...#", "#..#.", "#.#..", "##...", "#.#..", "#..#.", "#...#"],
                _ => ["....."; 7],
            }
        };
        let pixel_scale = 7usize;
        let margin_pixels = 32usize;
        let character_stride = 7 * pixel_scale;
        let image_width = margin_pixels * 2 + banner_text.len() * character_stride;
        let image_height = margin_pixels * 2 + 7 * pixel_scale;

        let mut pixel_grid = vec![vec!['0'; image_width]; image_height];
        for (char_index, letter) in banner_text.chars().enumerate() {
            let glyph_rows = letter_bitmap(letter);
            for (row_index, row_pattern) in glyph_rows.iter().enumerate() {
                for (col_index, pixel_char) in row_pattern.chars().enumerate() {
                    if pixel_char == '#' {
                        for scale_y in 0..pixel_scale {
                            for scale_x in 0..pixel_scale {
                                let target_y = margin_pixels + row_index * pixel_scale + scale_y;
                                let target_x = margin_pixels
                                    + char_index * character_stride
                                    + col_index * pixel_scale
                                    + scale_x;
                                pixel_grid[target_y][target_x] = '1';
                            }
                        }
                    }
                }
            }
        }

        let mut pbm_output = format!("P1\n{image_width} {image_height}\n");
        for pixel_row in pixel_grid {
            for pixel_value in pixel_row {
                pbm_output.push(pixel_value);
                pbm_output.push(' ');
            }
            pbm_output.push('\n');
        }
        pbm_output
    }
}
