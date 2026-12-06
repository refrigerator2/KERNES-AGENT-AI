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

/// Cities and districts printed on road signs as destinations; matching them as places sent a
/// photo of a "Gdańsk" sign to Gdańska street.
const DIRECTION_SIGN_PLACES: &[&str] = &[
    "warszawa", "centrum", "bialystok", "gdansk", "krakow", "katowice", "poznan", "lublin", "lodz",
    "wroclaw", "terespol", "radom", "torun", "olsztyn", "szczecin", "berlin", "praga",
    "praga polnoc", "praga poludnie", "zoliborz", "mokotow", "wola", "srodmiescie", "bemowo",
    "ursynow", "wilanow", "bielany", "targowek", "ochota", "ursus", "wawer", "bialoleka",
    "rembertow", "wesola", "wlochy",
];

fn clean_text_clues(raw_clues: &[String], street_hint: Option<&str>) -> Vec<String> {
    let mut cleaned_clues = Vec::new();
    let mut push_clean = |raw_value: String| {
        let folded_value = fold_polish_ascii(&raw_value);
        if folded_value.len() >= 3
            && !STOPWORDS.contains(&folded_value.as_str())
            && !DIRECTION_SIGN_PLACES.contains(&folded_value.as_str())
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

/// Big landmarks have no OSM category, so a described stadium becomes the named stadium POIs;
/// next to the river or a bridge it can only be Stadion Narodowy.
fn iconic_landmark_clues(cleaned_clues: &[String], landmark_types: &[String]) -> Vec<String> {
    let cues: Vec<String> = cleaned_clues
        .iter()
        .cloned()
        .chain(landmark_types.iter().map(|landmark_type| fold_polish_ascii(landmark_type)))
        .collect();
    let has_cue = |keys: &[&str]| cues.iter().any(|cue| keys.iter().any(|key| cue.contains(key)));
    if !has_cue(&["stadion", "stadium"]) {
        return Vec::new();
    }
    if cleaned_clues
        .iter()
        .any(|clue| clue.contains("stadion narodowy") || clue.contains("legia"))
    {
        return Vec::new();
    }
    let by_the_river = has_cue(&[
        "wisl", "rzek", "river", "woda", "wode", "water", "most", "bridge", "plaz", "beach", "piasek",
    ]);
    if by_the_river {
        vec!["stadion narodowy".to_string()]
    } else {
        vec!["stadion narodowy".to_string(), "legia".to_string()]
    }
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

    let mut cleaned_clues = clean_text_clues(
        &locate_request.text_clues,
        locate_request.street_hint.as_deref(),
    );
    let iconic_clues = iconic_landmark_clues(&cleaned_clues, &locate_request.landmark_types);
    for landmark_clue in &iconic_clues {
        if !cleaned_clues.contains(landmark_clue) {
            cleaned_clues.push(landmark_clue.clone());
        }
    }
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
        // A named landmark pins one place, like a street name does.
        let iconic_match_bonus = if iconic_clues.iter().any(|clue| matched_text_clues.contains(clue)) {
            3.5
        } else {
            0.0
        };
        let total_score = (matched_text_clues.len() as f64) * 3.0
            + (matched_categories.len() as f64) * 2.5
            + street_match_bonus
            + iconic_match_bonus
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
    let mut seen_intersections: HashSet<String> = HashSet::new();
    for candidate in scored_anchors {
        let label = warsaw_graph
            .nearest_node(candidate.latitude, candidate.longitude)
            .map(|idx| warsaw_graph.describe_node_location(idx))
            .unwrap_or_else(|| candidate.matched_street.clone().unwrap_or_default());
        let is_duplicate_location = (!label.is_empty() && seen_intersections.contains(&label))
            || top_candidates.iter().any(|selected| {
                haversine_m(
                    selected.latitude,
                    selected.longitude,
                    candidate.latitude,
                    candidate.longitude,
                ) < 160.0
            });
        if !is_duplicate_location {
            if !label.is_empty() {
                seen_intersections.insert(label);
            }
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
        + if iconic_clues.is_empty() { 0.0 } else { 3.5 }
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

            let mut seen_landmark_names: HashSet<String> = HashSet::new();
            let distinguishing_landmarks: Vec<String> = candidate
                .extra_landmarks
                .iter()
                .filter(|poi| seen_landmark_names.insert(fold_polish_ascii(&poi.name)))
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
        tesseract_command
            .arg("--psm")
            .arg("11")
            .arg("-c")
            .arg("tessedit_create_tsv=1");

        match tesseract_command.output() {
            Ok(command_output) => {
                if !command_output.status.success() {
                    let stderr_text = String::from_utf8_lossy(&command_output.stderr);
                    anyhow::bail!("tesseract exited with error: {}", stderr_text.trim());
                }
                return Ok(confident_ocr_text(&String::from_utf8_lossy(
                    &command_output.stdout,
                )));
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

const MIN_OCR_WORD_CONFIDENCE: f64 = 70.0;

/// Rebuilds OCR lines from tesseract TSV, keeping only confident words: a photo without
/// signs otherwise yields noise like "BA tu" that fuzzy-matches an unrelated street.
fn confident_ocr_text(tsv: &str) -> String {
    let mut lines: Vec<(String, Vec<&str>)> = Vec::new();
    for row in tsv.lines().skip(1) {
        let columns: Vec<&str> = row.split('\t').collect();
        if columns.len() < 12 {
            continue;
        }
        let word = columns[11].trim();
        let confident = columns[10]
            .parse::<f64>()
            .is_ok_and(|confidence| confidence >= MIN_OCR_WORD_CONFIDENCE);
        if word.is_empty() || !confident {
            continue;
        }
        let line_key = columns[2..5].join(".");
        match lines.last_mut() {
            Some((last_key, words)) if *last_key == line_key => words.push(word),
            _ => lines.push((line_key, vec![word])),
        }
    }
    lines
        .into_iter()
        .map(|(_, words)| words.join(" "))
        .filter(|line| line.chars().filter(|character| character.is_alphabetic()).count() >= 4)
        .collect::<Vec<_>>()
        .join("\n")
}

/// A photo guess must rest on a read "ul. ..." sign or a confident landmark match,
/// not on a street name fuzzy-matched from stray OCR text or a single accidental word in prose.
const MIN_PHOTO_LANDMARK_CONFIDENCE: f64 = 0.45;

fn photo_supported_candidates(candidates: &Value, read_street_sign: bool) -> Vec<Value> {
    candidates
        .as_array()
        .into_iter()
        .flatten()
        .filter(|candidate| {
            read_street_sign
                || (candidate["matched_clues"]
                    .as_array()
                    .is_some_and(|clues| !clues.is_empty())
                    && candidate["confidence"]
                        .as_f64()
                        .unwrap_or(1.0)
                        >= MIN_PHOTO_LANDMARK_CONFIDENCE)
        })
        .cloned()
        .collect()
}

fn parse_ocr_clues(ocr_raw_text: &str) -> (Vec<String>, Vec<String>, Option<String>) {
    let detected_categories: Vec<String> = extract_categories_from_text(ocr_raw_text)
        .into_iter()
        .map(str::to_string)
        .collect();

    let mut extracted_text_clues: Vec<String> = Vec::new();
    let mut short_line_tokens: Vec<String> = Vec::new();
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

        // Only split short sign-like lines into individual words; shredding long prose/plaque
        // paragraphs turns common words (e.g. "dzieci", "bohater") into false-positive POI hits.
        let words: Vec<&str> = folded_line.split_whitespace().collect();
        if words.len() <= 4 {
            for token in words {
                if token.len() >= 4
                    && !STOPWORDS.contains(&token)
                    && !short_line_tokens.iter().any(|existing| existing == token)
                {
                    short_line_tokens.push(token.to_string());
                }
            }
        }
    }

    for token in short_line_tokens {
        if !extracted_text_clues
            .iter()
            .any(|existing| fold_polish_ascii(existing) == token)
        {
            extracted_text_clues.push(token);
        }
    }

    extracted_text_clues.truncate(10);
    (extracted_text_clues, detected_categories, detected_street_hint)
}

/// (name the VLM chooses from, POI search clue, object that must be seen in the photo).
/// A small VLM picks one of these for almost any photo, but answers "is there a stadium?"
/// reliably, so a pick only counts when its object is seen.
const ICONIC_LANDMARKS: &[(&str, &str, &str)] = &[
    ("Stadion Narodowy", "Stadion Narodowy", "stadium"),
    ("Stadion Legii", "Legia Stadion", "stadium"),
    ("Pałac Kultury i Nauki", "Pałac Kultury", "tower"),
    ("Zamek Królewski", "Zamek Królewski", "castle"),
    // No bridges: the VLM cannot tell them apart, and a wrong bridge is kilometres off.
];

#[derive(Debug, Default, Deserialize)]
struct VlmTexts {
    #[serde(default)]
    texts: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct VlmSeen {
    #[serde(default)]
    stadium: bool,
    #[serde(default)]
    bridge: bool,
    #[serde(default)]
    river: bool,
    #[serde(default)]
    tower_with_spire: bool,
    #[serde(default)]
    castle: bool,
}

#[derive(Debug, Default, Deserialize)]
struct VlmLandmark {
    #[serde(default)]
    landmark: Option<String>,
}

/// One JSON-mode question about the image to the local VLM.
fn ask_vlm_json(encoded_image_base64: &str, prompt: &str) -> Result<String> {
    let ollama_host = std::env::var("OLLAMA_HOST")
        .unwrap_or_else(|_| "http://127.0.0.1:11434".to_string())
        .trim_end_matches('/')
        .to_string();
    let vlm_model_name =
        std::env::var("OLLAMA_VLM_MODEL").unwrap_or_else(|_| "qwen2.5vl:3b".to_string());

    let request_payload = json!({
        "model": vlm_model_name,
        "prompt": prompt,
        "images": [encoded_image_base64],
        "stream": false,
        "format": "json",
        "options": {"temperature": 0}
    });

    let http_agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(3))
        .timeout(Duration::from_secs(90)) // cold VLM load on a 4 GB GPU; the agent waits 120 s
        .build();

    let response_json: Value = http_agent
        .post(&format!("{ollama_host}/api/generate"))
        .send_json(request_payload)
        .context("Ollama VLM request failed")?
        .into_json()
        .context("parse Ollama response JSON")?;

    Ok(response_json
        .get("response")
        .and_then(|value| value.as_str())
        .unwrap_or("{}")
        .to_string())
}

fn call_ollama_vlm_fallback(image_path: &Path) -> Result<(Vec<String>, Vec<String>, Option<String>)> {
    let image_bytes =
        fs::read(image_path).with_context(|| format!("read image {:?}", image_path))?;
    let encoded_image_base64 = base64::engine::general_purpose::STANDARD.encode(&image_bytes);
    let ask = |prompt: &str| ask_vlm_json(&encoded_image_base64, prompt);

    // Asked for a street name, the VLM invents one; asked to copy signs, it reads them well.
    let read: VlmTexts = serde_json::from_str(&ask(
        "Transcribe every readable word on street name signs, address plates, road direction signs \
        and shop signs in this photo, exactly as written. Do not guess. \
        Return strictly JSON {\"texts\": [strings]}.",
    )?)
    .unwrap_or_default();
    let seen: VlmSeen = serde_json::from_str(&ask(
        "Answer about what is visible in this photo. Return strictly JSON {\"stadium\": true/false, \
        \"bridge\": true/false, \"river\": true/false, \"tower_with_spire\": true/false, \"castle\": true/false}.",
    )?)
    .unwrap_or_default();
    let landmark_types: Vec<String> = [
        ("stadium", seen.stadium),
        ("bridge", seen.bridge),
        ("river", seen.river),
        ("tower", seen.tower_with_spire),
        ("castle", seen.castle),
    ]
    .into_iter()
    .filter(|(_, visible)| *visible)
    .map(|(object, _)| object.to_string())
    .collect();

    let mut text_clues = read.texts;
    if seen.stadium || seen.tower_with_spire || seen.castle {
        let names: Vec<String> = ICONIC_LANDMARKS.iter().map(|(name, _, _)| format!("\"{name}\"")).collect();
        let pick: VlmLandmark = serde_json::from_str(&ask(&format!(
            "Which famous Warsaw landmark is clearly visible in this photo? \
            Answer strictly JSON {{\"landmark\": one of [{}] or null}}.",
            names.join(", ")
        ))?)
        .unwrap_or_default();
        let picked_folded = pick.landmark.as_deref().map(fold_polish_ascii);
        let confirmed = ICONIC_LANDMARKS.iter().find(|(name, _, object)| {
            picked_folded.as_deref() == Some(fold_polish_ascii(name).as_str())
                && landmark_types.iter().any(|seen| seen == object)
        });
        if let Some((_, search_clue, _)) = confirmed {
            text_clues.insert(0, search_clue.to_string());
        }
    }
    Ok((text_clues, landmark_types, None))
}

/// Photo candidates for these clues, or none when nothing trustworthy was found.
fn locate_photo_clues(
    database: &CrisisDb,
    warsaw_graph: &WarsawGraph,
    text_clues: &[String],
    landmark_types: &[String],
    street_hint: &Option<String>,
) -> Result<Vec<Value>> {
    if text_clues.is_empty() && landmark_types.is_empty() {
        return Ok(Vec::new());
    }
    let location_result = locate_by_clues(
        database,
        warsaw_graph,
        &LocateRequest {
            text_clues: text_clues.to_vec(),
            landmark_types: landmark_types.to_vec(),
            street_hint: street_hint.clone(),
            radius_m: 150.0,
        },
    )?;
    Ok(photo_supported_candidates(
        location_result.get("candidates").unwrap_or(&Value::Null),
        street_hint.is_some(),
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
    let mut location_candidates =
        locate_photo_clues(database, warsaw_graph, &text_clues, &landmark_types, &street_hint)?;

    let mut used_vlm_fallback = false;
    let mut vlm_diagnostic_note: Option<String> = None;
    // OCR first; the VLM also runs when OCR text (often noise from adverts) located nothing.
    if location_candidates.is_empty() {
        match call_ollama_vlm_fallback(image_path) {
            Ok((vlm_text_clues, vlm_landmark_types, vlm_street_hint)) => {
                used_vlm_fallback = true;
                text_clues = vlm_text_clues;
                landmark_types = vlm_landmark_types;
                // A sign the VLM copied that is clearly a street name counts as a read street sign.
                street_hint = vlm_street_hint.or_else(|| {
                    text_clues
                        .iter()
                        .find(|text| {
                            text.chars().count() >= 6
                                && !DIRECTION_SIGN_PLACES.contains(&fold_polish_ascii(text).as_str())
                                && !ICONIC_LANDMARKS.iter().any(|(_, clue, _)| clue == text)
                                && warsaw_graph
                                    .match_street_candidates(text, 1)
                                    .first()
                                    .is_some_and(|(_, similarity)| *similarity >= 0.85)
                        })
                        .cloned()
                });
                location_candidates = locate_photo_clues(
                    database, warsaw_graph, &text_clues, &landmark_types, &street_hint,
                )?;
            }
            Err(vlm_error) => {
                vlm_diagnostic_note = Some(format!(
                    "OCR nie wskazał miejsca, a lokalny model VLM jest niedostępny: {vlm_error}"
                ));
            }
        }
    }

    let mut photo_result = json!({
        "found": !location_candidates.is_empty(),
        "ocr_raw": ocr_raw_text,
        "used_vlm": used_vlm_fallback,
        "vlm_note": vlm_diagnostic_note,
        "extracted_clues": {
            "text_clues": text_clues,
            "landmark_types": landmark_types,
            "street_hint": street_hint
        },
        "location_candidates": location_candidates
    });
    if photo_result["found"] == false {
        photo_result["message"] = json!("Nie rozpoznano miejsca ze zdjęcia. Poproś użytkownika o opis 2 widocznych obiektów (np. przystanek, sklep, nazwa ulicy).");
    }
    Ok(photo_result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tsv_row(block: u32, conf: f64, text: &str) -> String {
        format!("5\t1\t{block}\t1\t1\t1\t0\t0\t10\t10\t{conf}\t{text}")
    }

    #[test]
    fn confident_ocr_text_drops_photo_noise_and_keeps_signs() {
        let header = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext";
        // Real tesseract output: a sign reads at ~96, a photo without text at ~40.
        let tsv = [
            header.to_string(),
            tsv_row(1, 96.7, "ul."),
            tsv_row(1, 96.2, "Marszałkowska"),
            tsv_row(6, 41.7, "BA"),
            tsv_row(6, 44.7, "tu"),
            tsv_row(8, 44.7, "SALĄ"),
            tsv_row(9, 91.0, "ANN"), // confident but too short to name a place
            tsv_row(9, -1.0, ""),
        ]
        .join("\n");
        assert_eq!(confident_ocr_text(&tsv), "ul. Marszałkowska");
    }

    #[test]
    fn stadium_by_the_river_means_stadion_narodowy() {
        let clues = |items: &[&str]| items.iter().map(|item| fold_polish_ascii(item)).collect::<Vec<_>>();
        let types = |items: &[&str]| items.iter().map(|item| item.to_string()).collect::<Vec<_>>();
        // Photo: the VLM names only generic object types.
        assert_eq!(iconic_landmark_clues(&[], &types(&["stadium", "bridge"])), ["stadion narodowy"]);
        // Typed description of the same view.
        assert_eq!(
            iconic_landmark_clues(&clues(&["duży stadion", "most", "piasek przy wodzie"]), &[]),
            ["stadion narodowy"]
        );
        // A stadium alone is ambiguous: offer both.
        assert_eq!(iconic_landmark_clues(&clues(&["stadion"]), &[]), ["stadion narodowy", "legia"]);
        assert!(iconic_landmark_clues(&clues(&["apteka"]), &types(&["bridge"])).is_empty());
    }

    #[test]
    fn direction_sign_destinations_are_not_locations() {
        // A road sign "Białystok / Gdańsk / Żoliborz" says where the road goes, not where you are.
        let clues = ["Białystok", "Gdańsk", "Żoliborz", "Praga Południe", "Wioślarska"].map(String::from);
        assert_eq!(clean_text_clues(&clues, None), ["wioslarska"]);
    }

    #[test]
    fn photo_candidates_need_a_matched_landmark() {
        let candidates = json!([
            {"intersection": "Batumi", "matched_clues": []},
            {"intersection": "Stadion", "matched_clues": ["[OSM POI #2372: Stadion Narodowy (metro_station)]"]},
        ]);
        let kept = photo_supported_candidates(&candidates, false);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["intersection"], "Stadion");
    }

    #[test]
    fn a_read_street_sign_is_enough_even_without_shops_nearby() {
        // "ul. Wioślarska 8": a real street with no POIs on it.
        let candidates = json!([{"intersection": "Wioślarska", "matched_clues": []}]);
        assert_eq!(photo_supported_candidates(&candidates, true).len(), 1);
    }

    #[test]
    fn prose_plaque_ocr_does_not_shred_biography_words_or_skip_vlm_on_weak_match() {
        let plaque_ocr = "pluszowy miś - bohater książek dla dzieci\nangielskiego pisarza A. A. Milne'a:\n„Kubuś Puchatek\" „Chatka Puchatka”.";
        let (clues, categories, street_hint) = parse_ocr_clues(plaque_ocr);
        assert!(street_hint.is_none());
        assert!(categories.is_empty());
        assert!(!clues.iter().any(|c| c == "dzieci" || c == "bohater" || c == "pisarza"));
        assert!(clues.iter().any(|c| c == "puchatka"));

        let weak = json!([
            {"intersection": "Tytusa Chałubińskiego", "confidence": 0.32, "matched_clues": ["[OSM POI #38: Szpital]"]}
        ]);
        assert!(photo_supported_candidates(&weak, false).is_empty());
    }

    #[test]
    fn explicit_stadion_narodowy_clue_does_not_inject_legia() {
        let clues = ["stadion narodowy".to_string()];
        let types = ["stadium".to_string()];
        assert!(iconic_landmark_clues(&clues, &types).is_empty());
    }
}
