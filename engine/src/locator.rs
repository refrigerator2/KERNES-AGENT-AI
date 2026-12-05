use anyhow::{Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::db::{CrisisDb, PoiRecord};
use crate::polish::{
    canonical_landmark_category, extract_categories_from_text, fold_polish_ascii, haversine_m,
};
use crate::router::WarsawGraph;

#[derive(Debug, Clone, Deserialize)]
pub struct LocateRequest {
    #[serde(default)]
    pub text_clues: Vec<String>,
    #[serde(default)]
    pub landmark_types: Vec<String>,
    #[serde(default)]
    pub street_hint: Option<String>,
    #[serde(default = "default_radius_m")]
    pub radius_m: f64,
}

fn default_radius_m() -> f64 {
    150.0
}

#[derive(Debug, Clone)]
struct AnchorScore {
    latitude: f64,
    longitude: f64,
    score: f64,
    matched_pois: Vec<PoiRecord>,
    matched_street: Option<String>,
    extra_landmarks: Vec<PoiRecord>,
}

const STOPWORDS: &[&str] = &[
    "ul", "ulica", "ulicy", "al", "aleja", "aleje", "pl", "plac", "przy", "obok", "blisko",
    "widze", "stoje", "jest", "jakis", "jakims", "obok", "znak", "sklep", "przystanek",
];

fn clean_text_clues(raw_clues: &[String], street_hint: Option<&str>) -> Vec<String> {
    let mut cleaned_clues = Vec::new();
    let mut push_clean = |raw_value: String| {
        let folded_value = fold_polish_ascii(&raw_value);
        if folded_value.len() >= 3
            && !STOPWORDS.contains(&folded_value.as_str())
            && !cleaned_clues.contains(&folded_value)
        {
            cleaned_clues.push(folded_value);
        }
    };
    if let Some(hint) = street_hint {
        push_clean(hint.to_string());
    }
    for clue in raw_clues {
        push_clean(clue.clone());
    }
    cleaned_clues
}

pub fn locate_by_clues(
    database: &CrisisDb,
    warsaw_graph: &WarsawGraph,
    locate_request: &LocateRequest,
) -> Result<Value> {
    let search_radius_meters = locate_request.radius_m.clamp(50.0, 500.0);
    let mut target_categories: Vec<String> = Vec::new();
    for raw_landmark_type in &locate_request.landmark_types {
        let canonical_category = canonical_landmark_category(raw_landmark_type)
            .map(str::to_string)
            .unwrap_or_else(|| fold_polish_ascii(raw_landmark_type));
        if !canonical_category.is_empty() && !target_categories.contains(&canonical_category) {
            target_categories.push(canonical_category);
        }
    }

    let cleaned_clues = clean_text_clues(
        &locate_request.text_clues,
        locate_request.street_hint.as_deref(),
    );
    for clue in &cleaned_clues {
        if let Some(category) = canonical_landmark_category(clue) {
            let category_string = category.to_string();
            if !target_categories.contains(&category_string) {
                target_categories.push(category_string);
            }
        }
    }

    if cleaned_clues.is_empty() && target_categories.is_empty() {
        return Ok(json!({
            "found": false,
            "candidates": [],
            "message": "Brak wystarczających wskazówek tekstowych lub punktów orientacyjnych. Podaj choć 2 obiekty w pobliżu (np. nazwę sklepu, przystanek, kościół, fragment nazwy ulicy)."
        }));
    }

    let mut spatial_anchors: Vec<(f64, f64, Option<String>)> = Vec::new();
    let mut seen_poi_ids: HashSet<i64> = HashSet::new();

    for clue in &cleaned_clues {
        if let Ok(fts_hits) = database.search_pois_fts(clue, None, 25) {
            for poi in fts_hits {
                if seen_poi_ids.insert(poi.id) {
                    spatial_anchors.push((poi.lat, poi.lon, None));
                }
            }
        }
    }

    let mut matched_street_names: Vec<String> = Vec::new();
    let mut street_queries: Vec<String> = Vec::new();
    if let Some(ref street_hint) = locate_request.street_hint {
        street_queries.push(street_hint.clone());
    }
    for clue in &cleaned_clues {
        street_queries.push(clue.clone());
    }

    for street_query in &street_queries {
        for (street_entry, similarity_score) in warsaw_graph.match_street_candidates(street_query, 3)
        {
            if similarity_score >= 0.78 {
                if !matched_street_names.contains(&street_entry.folded_name) {
                    matched_street_names.push(street_entry.folded_name.clone());
                }
                let sample_stride = (street_entry.node_indices.len() / 20).max(1);
                for (index, &node_index) in street_entry.node_indices.iter().enumerate() {
                    if index % sample_stride == 0 {
                        let graph_node = &warsaw_graph.graph[node_index];
                        spatial_anchors.push((
                            graph_node.lat,
                            graph_node.lon,
                            Some(street_entry.display_name.clone()),
                        ));
                    }
                }
            }
        }
    }

    if spatial_anchors.is_empty() && !target_categories.is_empty() {
        let mut rarest_category_pois: Option<Vec<PoiRecord>> = None;
        for category in &target_categories {
            let category_pois = database.pois_by_category(category)?;
            if !category_pois.is_empty()
                && rarest_category_pois
                    .as_ref()
                    .map(|current_rarest| category_pois.len() < current_rarest.len())
                    .unwrap_or(true)
            {
                rarest_category_pois = Some(category_pois);
            }
        }
        if let Some(rarest_pois) = rarest_category_pois {
            for poi in rarest_pois.into_iter().take(250) {
                spatial_anchors.push((poi.lat, poi.lon, None));
            }
        }
    }

    let latitude_delta = search_radius_meters / 111_320.0;
    let longitude_delta = search_radius_meters / 68_150.0;

    let mut scored_anchors: Vec<AnchorScore> = Vec::new();
    for (anchor_latitude, anchor_longitude, matched_street_name) in spatial_anchors {
        let nearby_pois = database.pois_in_bbox(
            anchor_latitude - latitude_delta,
            anchor_latitude + latitude_delta,
            anchor_longitude - longitude_delta,
            anchor_longitude + longitude_delta,
            None,
        )?;
        if nearby_pois.is_empty() && matched_street_name.is_none() {
            continue;
        }

        let mut matched_pois: Vec<PoiRecord> = Vec::new();
        let mut matched_categories: HashSet<String> = HashSet::new();
        let mut matched_text_clues: HashSet<String> = HashSet::new();
        let mut extra_landmarks: Vec<PoiRecord> = Vec::new();

        for poi in nearby_pois {
            if haversine_m(anchor_latitude, anchor_longitude, poi.lat, poi.lon) > search_radius_meters
            {
                continue;
            }
            let folded_poi_name = fold_polish_ascii(&poi.name);
            let folded_poi_street = fold_polish_ascii(&poi.street);

            let matches_category = target_categories.contains(&poi.category);
            let mut matches_text = false;
            for clue in &cleaned_clues {
                if folded_poi_name.contains(clue) || folded_poi_street.contains(clue) {
                    matched_text_clues.insert(clue.clone());
                    matches_text = true;
                }
            }

            if matches_category {
                matched_categories.insert(poi.category.clone());
            }

            if matches_category || matches_text {
                matched_pois.push(poi);
            } else if extra_landmarks.len() < 4 {
                extra_landmarks.push(poi);
            }
        }

        let street_match_bonus = if matched_street_name.is_some() {
            3.5
        } else {
            0.0
        };
        let total_score = (matched_text_clues.len() as f64) * 3.0
            + (matched_categories.len() as f64) * 2.5
            + street_match_bonus
            + ((matched_pois.len().min(6) as f64) * 0.25);

        if total_score <= 0.0 {
            continue;
        }

        scored_anchors.push(AnchorScore {
            latitude: anchor_latitude,
            longitude: anchor_longitude,
            score: total_score,
            matched_pois,
            matched_street: matched_street_name,
            extra_landmarks,
        });
    }

    scored_anchors.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| right.matched_pois.len().cmp(&left.matched_pois.len()))
    });

    let mut top_candidates: Vec<AnchorScore> = Vec::new();
    for candidate in scored_anchors {
        let is_duplicate_location = top_candidates.iter().any(|selected| {
            haversine_m(
                selected.latitude,
                selected.longitude,
                candidate.latitude,
                candidate.longitude,
            ) < 160.0
        });
        if !is_duplicate_location {
            top_candidates.push(candidate);
            if top_candidates.len() >= 3 {
                break;
            }
        }
    }

    if top_candidates.is_empty() {
        return Ok(json!({
            "found": false,
            "candidates": [],
            "message": "Nie znaleziono pasującego skupiska obiektów w promieniu wyszukiwania. Poproś o dodatkowy znak szczególny (np. nazwę przystanku, ulicę)."
        }));
    }

    let max_possible_score = (cleaned_clues.len() as f64) * 3.0
        + (target_categories.len() as f64) * 2.5
        + if locate_request.street_hint.is_some() {
            3.5
        } else {
            0.0
        };

    let mut candidates_json: Vec<Value> = top_candidates
        .into_iter()
        .map(|candidate| {
            let snapped_node = warsaw_graph.nearest_node(candidate.latitude, candidate.longitude);
            let (node_id, intersection_label, snapped_latitude, snapped_longitude) =
                if let Some(node_index) = snapped_node {
                    let graph_node = &warsaw_graph.graph[node_index];
                    (
                        graph_node.id,
                        warsaw_graph.describe_node_location(node_index),
                        graph_node.lat,
                        graph_node.lon,
                    )
                } else {
                    (
                        0,
                        candidate.matched_street.clone().unwrap_or_default(),
                        candidate.latitude,
                        candidate.longitude,
                    )
                };

            let matched_citations: Vec<String> = candidate
                .matched_pois
                .iter()
                .take(3)
                .map(|poi| format!("[OSM POI #{}: {} ({})]", poi.id, poi.name, poi.category))
                .collect();

            let distinguishing_landmarks: Vec<String> = candidate
                .extra_landmarks
                .iter()
                .take(2)
                .map(|poi| format!("[OSM POI #{}: {} ({})]", poi.id, poi.name, poi.category))
                .collect();

            let confidence_score = if max_possible_score > 0.0 {
                ((candidate.score / max_possible_score).min(1.0) * 100.0).round() / 100.0
            } else {
                0.5
            };

            json!({
                "node_id": node_id,
                "intersection": intersection_label,
                "lat": (snapped_latitude * 1_000_000.0).round() / 1_000_000.0,
                "lon": (snapped_longitude * 1_000_000.0).round() / 1_000_000.0,
                "confidence": confidence_score,
                "matched_clues": matched_citations,
                "distinguishing_landmarks": distinguishing_landmarks
            })
        })
        .collect();

    while candidates_json.len() > 1 {
        let candidate_response = json!({
            "found": true,
            "radius_m": search_radius_meters,
            "candidates": candidates_json
        });
        let utf8_byte_len = serde_json::to_string(&candidate_response)
            .map(|text| text.len())
            .unwrap_or(0);
        if utf8_byte_len <= 1150 {
            return Ok(candidate_response);
        }
        candidates_json.pop();
    }

    Ok(json!({
        "found": true,
        "radius_m": search_radius_meters,
        "candidates": candidates_json
    }))
}

fn run_fast_ocr(data_directory: &Path, image_path: &Path) -> Result<String> {
    let tessdata_directory = data_directory.join("tessdata");
    let has_polish_tessdata = tessdata_directory.join("pol.traineddata").exists();

    let tesseract_candidates = ["tesseract", "/usr/bin/tesseract", "/usr/local/bin/tesseract"];
    let mut last_spawn_error: Option<std::io::Error> = None;

    for binary_path in tesseract_candidates {
        let mut tesseract_command = Command::new(binary_path);
        tesseract_command.arg(image_path).arg("stdout");
        if has_polish_tessdata {
            tesseract_command
                .arg("--tessdata-dir")
                .arg(&tessdata_directory)
                .arg("-l")
                .arg("pol+eng");
        } else {
            tesseract_command.arg("-l").arg("eng");
        }
        tesseract_command.arg("--psm").arg("11");

        match tesseract_command.output() {
            Ok(command_output) => {
                if !command_output.status.success() {
                    let stderr_text = String::from_utf8_lossy(&command_output.stderr);
                    anyhow::bail!("tesseract exited with error: {}", stderr_text.trim());
                }
                return Ok(String::from_utf8_lossy(&command_output.stdout)
                    .trim()
                    .to_string());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                last_spawn_error = Some(error);
                continue;
            }
            Err(error) => {
                return Err(error).context("failed to execute tesseract binary");
            }
        }
    }

    Err(last_spawn_error.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "tesseract binary not found")
    }))
    .context("failed to execute tesseract binary")
}

fn parse_ocr_clues(ocr_raw_text: &str) -> (Vec<String>, Vec<String>, Option<String>) {
    let detected_categories: Vec<String> = extract_categories_from_text(ocr_raw_text)
        .into_iter()
        .map(str::to_string)
        .collect();

    let mut extracted_text_clues: Vec<String> = Vec::new();
    let mut detected_street_hint: Option<String> = None;

    for raw_line in ocr_raw_text.lines() {
        let trimmed_line = raw_line.trim();
        if trimmed_line.len() < 3 {
            continue;
        }
        let folded_line = fold_polish_ascii(trimmed_line);
        if folded_line.len() < 3 {
            continue;
        }
        if detected_street_hint.is_none()
            && (folded_line.starts_with("ul ")
                || folded_line.starts_with("ulica ")
                || folded_line.starts_with("al ")
                || folded_line.starts_with("aleja ")
                || folded_line.starts_with("aleje ")
                || folded_line.starts_with("pl "))
        {
            detected_street_hint = Some(trimmed_line.to_string());
        }

        if !extracted_text_clues.contains(&trimmed_line.to_string()) {
            extracted_text_clues.push(trimmed_line.to_string());
        }
        for token in folded_line.split_whitespace() {
            if token.len() >= 4
                && !STOPWORDS.contains(&token)
                && !extracted_text_clues
                    .iter()
                    .any(|existing| fold_polish_ascii(existing) == token)
            {
                extracted_text_clues.push(token.to_string());
            }
        }
    }

    extracted_text_clues.truncate(10);
    (extracted_text_clues, detected_categories, detected_street_hint)
}

#[derive(Debug, Deserialize)]
struct VlmResponsePayload {
    #[serde(default)]
    text_clues: Vec<String>,
    #[serde(default)]
    landmark_types: Vec<String>,
    #[serde(default)]
    street_hint: Option<String>,
}

fn call_ollama_vlm_fallback(image_path: &Path) -> Result<(Vec<String>, Vec<String>, Option<String>)> {
    let image_bytes =
        fs::read(image_path).with_context(|| format!("read image {:?}", image_path))?;
    let encoded_image_base64 = base64::engine::general_purpose::STANDARD.encode(&image_bytes);

    let ollama_host = std::env::var("OLLAMA_HOST")
        .unwrap_or_else(|_| "http://127.0.0.1:11434".to_string())
        .trim_end_matches('/')
        .to_string();
    let vlm_model_name =
        std::env::var("OLLAMA_VLM_MODEL").unwrap_or_else(|_| "qwen2.5vl:3b".to_string());

    let vlm_prompt = "Analyze this street/crisis photo in Warsaw. Return strictly valid JSON with keys: \
        \"text_clues\" (array of visible street signs, shop names, stop names), \
        \"landmark_types\" (array from: church, pharmacy, tram_stop, metro_station, bus_stop, hospital, park, convenience, supermarket, school), \
        \"street_hint\" (string or null).";

    let request_payload = json!({
        "model": vlm_model_name,
        "prompt": vlm_prompt,
        "images": [encoded_image_base64],
        "stream": false,
        "format": "json"
    });

    let http_agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(3))
        .timeout(Duration::from_secs(20))
        .build();

    let response_json: Value = http_agent
        .post(&format!("{ollama_host}/api/generate"))
        .send_json(request_payload)
        .context("Ollama VLM request failed")?
        .into_json()
        .context("parse Ollama response JSON")?;

    let inner_response_text = response_json
        .get("response")
        .and_then(|value| value.as_str())
        .unwrap_or("{}");
    let parsed_vlm_payload: VlmResponsePayload =
        serde_json::from_str(inner_response_text).context("parse VLM inner JSON")?;

    Ok((
        parsed_vlm_payload.text_clues,
        parsed_vlm_payload.landmark_types,
        parsed_vlm_payload.street_hint,
    ))
}

pub fn analyze_photo(
    database: &CrisisDb,
    warsaw_graph: &WarsawGraph,
    data_directory: &Path,
    image_path: &Path,
) -> Result<Value> {
    if !image_path.exists() {
        anyhow::bail!("Image file not found: {:?}", image_path);
    }

    let ocr_raw_text = run_fast_ocr(data_directory, image_path).unwrap_or_default();
    let (mut text_clues, mut landmark_types, mut street_hint) = parse_ocr_clues(&ocr_raw_text);

    let mut used_vlm_fallback = false;
    let mut vlm_diagnostic_note: Option<String> = None;

    if text_clues.is_empty() && landmark_types.is_empty() {
        match call_ollama_vlm_fallback(image_path) {
            Ok((vlm_text_clues, vlm_landmark_types, vlm_street_hint)) => {
                used_vlm_fallback = true;
                text_clues = vlm_text_clues;
                landmark_types = vlm_landmark_types;
                street_hint = vlm_street_hint;
            }
            Err(vlm_error) => {
                vlm_diagnostic_note = Some(format!(
                    "OCR nie odczytał tekstu, a lokalny model VLM jest niedostępny: {vlm_error}"
                ));
            }
        }
    }

    if text_clues.is_empty() && landmark_types.is_empty() {
        return Ok(json!({
            "found": false,
            "ocr_raw": ocr_raw_text,
            "used_vlm": used_vlm_fallback,
            "vlm_note": vlm_diagnostic_note,
            "extracted_clues": {
                "text_clues": text_clues,
                "landmark_types": landmark_types,
                "street_hint": street_hint
            },
            "location_candidates": [],
            "message": "Nie udało się automatycznie rozpoznać znaków na zdjęciu. Poproś użytkownika o opis 2 widocznych obiektów (np. przystanek, sklep, nazwa ulicy)."
        }));
    }

    let location_result = locate_by_clues(
        database,
        warsaw_graph,
        &LocateRequest {
            text_clues: text_clues.clone(),
            landmark_types: landmark_types.clone(),
            street_hint: street_hint.clone(),
            radius_m: 150.0,
        },
    )?;

    Ok(json!({
        "found": location_result.get("found").and_then(|value| value.as_bool()).unwrap_or(false),
        "ocr_raw": ocr_raw_text,
        "used_vlm": used_vlm_fallback,
        "vlm_note": vlm_diagnostic_note,
        "extracted_clues": {
            "text_clues": text_clues,
            "landmark_types": landmark_types,
            "street_hint": street_hint
        },
        "location_candidates": location_result.get("candidates").cloned().unwrap_or(json!([]))
    }))
}
