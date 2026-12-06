use std::f64::consts::PI;

/// Lowercase string and fold Polish diacritics (including `ł`/`Ł`, which SQLite FTS5 misses).
pub fn fold_polish_ascii(input: &str) -> String {
    let mut folded = String::with_capacity(input.len());
    for character in input.chars() {
        let mapped_char = match character {
            'ą' | 'Ą' => 'a',
            'ć' | 'Ć' => 'c',
            'ę' | 'Ę' => 'e',
            'ł' | 'Ł' => 'l',
            'ń' | 'Ń' => 'n',
            'ó' | 'Ó' => 'o',
            'ś' | 'Ś' => 's',
            'ź' | 'Ź' | 'ż' | 'Ż' => 'z',
            other => other.to_ascii_lowercase(),
        };
        if mapped_char.is_alphanumeric()
            || mapped_char == ' '
            || mapped_char == '-'
            || mapped_char == '/'
        {
            folded.push(mapped_char);
        } else if !folded.ends_with(' ') {
            folded.push(' ');
        }
    }
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

const STREET_PREFIXES: &[&str] = &[
    "ulica ",
    "ulicy ",
    "ulice ",
    "ul ",
    "aleja ",
    "aleje ",
    "alejach ",
    "alei ",
    "al ",
    "plac ",
    "placu ",
    "pl ",
    "osiedle ",
    "osiedlu ",
    "os ",
    "rondo ",
    "ronda ",
    "rondzie ",
    "most ",
    "mostu ",
    "moscie ",
    "skwer ",
    "skweru ",
    "skwerze ",
    "gen ",
    "generala ",
    "sw ",
    "swietego ",
    "im ",
];

/// Strip leading Polish street-type prefixes ("ul ", "aleja ", "rondo ", etc.) from a folded name.
pub fn strip_street_prefix(folded_input: &str) -> &str {
    let mut stripped_query = folded_input;
    loop {
        let mut prefix_removed = false;
        for prefix in STREET_PREFIXES {
            if let Some(remaining) = stripped_query.strip_prefix(prefix) {
                stripped_query = remaining.trim();
                prefix_removed = true;
                break;
            }
        }
        if !prefix_removed {
            break;
        }
    }
    stripped_query
}

/// Strip common Polish street type prefixes and generate nominative stem candidates
/// for locative/genitive forms like "Marszałkowskiej", "Świętokrzyskiej", "Tamce", "Nowym Świecie".
pub fn normalize_street_query(input: &str) -> Vec<String> {
    let folded_query = fold_polish_ascii(input);
    let stripped_query = strip_street_prefix(folded_query.as_str());

    let mut normalized_candidates = Vec::new();
    let push_unique = |list: &mut Vec<String>, candidate: String| {
        let trimmed = candidate.trim().to_string();
        if !trimmed.is_empty() && !list.contains(&trimmed) {
            list.push(trimmed);
        }
    };

    push_unique(&mut normalized_candidates, stripped_query.to_string());

    let words: Vec<&str> = stripped_query.split_whitespace().collect();
    if !words.is_empty() {
        let expanded_word_lists: Vec<Vec<String>> = words
            .iter()
            .map(|word| stem_word_candidates(word))
            .collect();

        if words.len() == 1 {
            for candidate in &expanded_word_lists[0] {
                push_unique(&mut normalized_candidates, candidate.clone());
            }
        } else {
            let primary_joined = expanded_word_lists
                .iter()
                .map(|word_variants| word_variants[0].as_str())
                .collect::<Vec<_>>()
                .join(" ");
            push_unique(&mut normalized_candidates, primary_joined);

            for word_index in 0..words.len() {
                for variant in &expanded_word_lists[word_index] {
                    let mut combined_words: Vec<&str> = words.clone();
                    combined_words[word_index] = variant.as_str();
                    push_unique(&mut normalized_candidates, combined_words.join(" "));
                }
            }

            if let Some(last_word) = words.last() {
                if last_word.len() >= 5 {
                    for variant in stem_word_candidates(last_word) {
                        push_unique(&mut normalized_candidates, variant);
                    }
                }
            }
        }
    }

    normalized_candidates
}

fn stem_word_candidates(word: &str) -> Vec<String> {
    let mut stem_variants = vec![word.to_string()];
    let mut push_variant = |candidate: String| {
        if candidate.len() >= 3 && !stem_variants.contains(&candidate) {
            stem_variants.push(candidate);
        }
    };

    if let Some(stem) = word.strip_suffix("skiej") {
        push_variant(format!("{stem}ska"));
        push_variant(format!("{stem}ski"));
    } else if let Some(stem) = word.strip_suffix("skich") {
        push_variant(format!("{stem}skie"));
        push_variant(format!("{stem}ska"));
        push_variant(format!("{stem}ski"));
    } else if let Some(stem) = word.strip_suffix("ckiej") {
        push_variant(format!("{stem}cka"));
        push_variant(format!("{stem}cki"));
    } else if let Some(stem) = word.strip_suffix("ich") {
        push_variant(format!("{stem}ie"));
        push_variant(format!("{stem}i"));
    } else if let Some(stem) = word.strip_suffix("ych") {
        push_variant(format!("{stem}e"));
        push_variant(format!("{stem}y"));
    } else if let Some(stem) = word.strip_suffix("iej") {
        push_variant(format!("{stem}ia"));
        push_variant(format!("{stem}a"));
    } else if let Some(stem) = word.strip_suffix("ej") {
        push_variant(format!("{stem}a"));
        push_variant(format!("{stem}e"));
    } else if let Some(stem) = word.strip_suffix("ego") {
        push_variant(format!("{stem}i"));
        push_variant(format!("{stem}y"));
        push_variant(stem.to_string());
    } else if let Some(stem) = word.strip_suffix("ach") {
        push_variant(format!("{stem}a"));
        push_variant(format!("{stem}e"));
        push_variant(stem.to_string());
    } else if let Some(stem) = word.strip_suffix("em") {
        push_variant(stem.to_string());
        push_variant(format!("{stem}a"));
    } else if let Some(stem) = word.strip_suffix("ce") {
        push_variant(format!("{stem}ka"));
    } else if let Some(stem) = word.strip_suffix("ie") {
        if stem.ends_with("swiec") {
            push_variant(format!("{}at", stem.trim_end_matches("iec")));
        }
        push_variant(stem.to_string());
        push_variant(format!("{stem}a"));
    } else if let Some(stem) = word.strip_suffix('u') {
        push_variant(stem.to_string());
    } else if let Some(stem) = word.strip_suffix('a') {
        push_variant(stem.to_string());
    } else if let Some(stem) = word.strip_suffix("ym") {
        push_variant(format!("{stem}y"));
        push_variant(format!("{stem}i"));
    } else if let Some(stem) = word.strip_suffix("im") {
        push_variant(format!("{stem}i"));
        push_variant(format!("{stem}y"));
    }

    if word == "swiecie" {
        push_variant("swiat".to_string());
    }
    if word == "alejach" || word == "alei" {
        push_variant("aleje".to_string());
        push_variant("aleja".to_string());
    }

    stem_variants
}

/// Map Polish or English landmark words to canonical `pois.category` values.
pub fn canonical_landmark_category(input: &str) -> Option<&'static str> {
    let folded_input = fold_polish_ascii(input);
    let tokens: Vec<&str> = folded_input.split_whitespace().collect();
    if folded_input.is_empty() {
        return None;
    }

    let matches_any_keyword = |keywords: &[&str]| {
        keywords.iter().any(|keyword| {
            if keyword.contains(' ') {
                folded_input.contains(keyword)
            } else if keyword.len() <= 3 {
                tokens.iter().any(|token| *token == *keyword)
            } else {
                tokens.iter().any(|token| token.starts_with(keyword))
            }
        })
    };

    if matches_any_keyword(&["szpital", "klinik", "hospital", "sor", "przychodn", "med"]) {
        return Some("hospital");
    }
    if matches_any_keyword(&["aptek", "pharmacy", "chemist"]) {
        return Some("pharmacy");
    }
    if matches_any_keyword(&["metro", "metra", "subway", "stacja metra"]) {
        return Some("metro_station");
    }
    if matches_any_keyword(&["tramwaj", "tram stop", "tram"]) {
        return Some("tram_stop");
    }
    if matches_any_keyword(&["autobus", "bus stop", "bus", "przystanek"]) {
        if tokens.iter().any(|token| token.starts_with("tram")) {
            return Some("tram_stop");
        }
        return Some("bus_stop");
    }
    if matches_any_keyword(&["kosciol", "katedr", "bazylik", "paraf", "church", "kaplic"]) {
        return Some("church");
    }
    if matches_any_keyword(&["park", "ogrod", "skwer"]) {
        return Some("park");
    }
    if matches_any_keyword(&["zabka", "sklep", "piekarni", "convenience", "carrefour express"]) {
        return Some("convenience");
    }
    if matches_any_keyword(&["biedronk", "lidl", "supermarket", "auchan", "market"]) {
        return Some("supermarket");
    }
    if matches_any_keyword(&["szkol", "liceum", "uniwersytet", "politechnik", "school", "university"]) {
        return Some("school");
    }
    if matches_any_keyword(&["schron", "shelter", "ewakuac"]) {
        return Some("shelter");
    }
    if matches_any_keyword(&["policj", "komisariat", "police"]) {
        return Some("police");
    }
    if matches_any_keyword(&["straz", "fire station", "remiz"]) {
        return Some("fire_station");
    }
    if matches_any_keyword(&["paliw", "stacja benz", "orlen", "bp", "shell", "fuel"]) {
        return Some("fuel");
    }
    if matches_any_keyword(&["pomnik", "muzeum", "zabytek", "landmark", "palac", "dworzec"]) {
        return Some("landmark");
    }
    None
}

/// Detect canonical landmark categories inside free-form Polish/English text (e.g. OCR lines).
pub fn extract_categories_from_text(text: &str) -> Vec<&'static str> {
    let folded_text = fold_polish_ascii(text);
    let tokens: Vec<&str> = folded_text.split_whitespace().collect();
    let mut detected_categories = Vec::new();
    let category_rules: &[(&[&str], &'static str)] = &[
        (&["apteka", "apteki", "pharmacy"], "pharmacy"),
        (&["szpital", "klinika", "sor", "hospital"], "hospital"),
        (&["metro", "stacja m1", "stacja m2"], "metro_station"),
        (&["tramwaj", "przystanek"], "tram_stop"),
        (&["autobus"], "bus_stop"),
        (&["kosciol", "parafia", "church"], "church"),
        (&["zabka", "sklep", "piekarnia"], "convenience"),
        (&["biedronka", "lidl", "supermarket"], "supermarket"),
        (&["park", "ogrod"], "park"),
        (&["szkola", "liceum", "uniwersytet", "politechnika"], "school"),
        (&["policja", "komisariat"], "police"),
        (&["straz", "pozarna"], "fire_station"),
        (&["orlen", "paliw", "stacja paliw"], "fuel"),
    ];
    for (keywords, category_name) in category_rules {
        let matched = keywords.iter().any(|keyword| {
            if keyword.contains(' ') {
                folded_text.contains(keyword)
            } else if keyword.len() <= 3 {
                tokens.iter().any(|token| *token == *keyword)
            } else {
                tokens.iter().any(|token| token.starts_with(keyword))
            }
        });
        if matched && !detected_categories.contains(category_name) {
            detected_categories.push(*category_name);
        }
    }
    detected_categories
}

/// Haversine distance in meters between two WGS84 coordinates.
pub fn haversine_m(
    latitude_from: f64,
    longitude_from: f64,
    latitude_to: f64,
    longitude_to: f64,
) -> f64 {
    const EARTH_RADIUS_METERS: f64 = 6_371_000.0;
    let phi_from = latitude_from.to_radians();
    let phi_to = latitude_to.to_radians();
    let delta_phi = (latitude_to - latitude_from).to_radians();
    let delta_lambda = (longitude_to - longitude_from).to_radians();
    let half_chord_squared = (delta_phi / 2.0).sin().powi(2)
        + phi_from.cos() * phi_to.cos() * (delta_lambda / 2.0).sin().powi(2);
    let angular_distance = 2.0 * half_chord_squared.sqrt().atan2((1.0 - half_chord_squared).sqrt());
    EARTH_RADIUS_METERS * angular_distance
}

/// Initial compass bearing in degrees [0, 360) from point 1 to point 2.
pub fn bearing_deg(
    latitude_from: f64,
    longitude_from: f64,
    latitude_to: f64,
    longitude_to: f64,
) -> f64 {
    let phi_from = latitude_from.to_radians();
    let phi_to = latitude_to.to_radians();
    let delta_lambda = (longitude_to - longitude_from).to_radians();
    let y_component = delta_lambda.sin() * phi_to.cos();
    let x_component =
        phi_from.cos() * phi_to.sin() - phi_from.sin() * phi_to.cos() * delta_lambda.cos();
    let degrees = y_component.atan2(x_component) * (180.0 / PI);
    (degrees + 360.0) % 360.0
}

/// Signed turn delta in (-180, 180]. Positive = right turn, negative = left turn.
pub fn turn_delta_deg(previous_bearing: f64, next_bearing: f64) -> f64 {
    let mut signed_delta = (next_bearing - previous_bearing + 540.0) % 360.0 - 180.0;
    if signed_delta <= -180.0 {
        signed_delta += 360.0;
    }
    signed_delta
}

/// Human-friendly Polish turn instruction given signed turn angle.
pub fn turn_action_pl(delta_degrees: f64) -> &'static str {
    let absolute_angle = delta_degrees.abs();
    if absolute_angle < 25.0 {
        "jedź/idź dalej prosto"
    } else if absolute_angle < 55.0 {
        if delta_degrees > 0.0 {
            "skręć lekko w prawo"
        } else {
            "skręć lekko w lewo"
        }
    } else if absolute_angle < 135.0 {
        if delta_degrees > 0.0 {
            "skręć w prawo"
        } else {
            "skręć w lewo"
        }
    } else if delta_degrees > 0.0 {
        "zawróć w prawo"
    } else {
        "zawróć w lewo"
    }
}

/// Relative position of a POI at `(poi_latitude, poi_longitude)` relative to approach vector `(previous -> turn)`.
pub fn relative_side_pl(
    previous_latitude: f64,
    previous_longitude: f64,
    turn_latitude: f64,
    turn_longitude: f64,
    poi_latitude: f64,
    poi_longitude: f64,
) -> &'static str {
    let travel_bearing = bearing_deg(
        previous_latitude,
        previous_longitude,
        turn_latitude,
        turn_longitude,
    );
    let poi_bearing = bearing_deg(turn_latitude, turn_longitude, poi_latitude, poi_longitude);
    let angle_delta = turn_delta_deg(travel_bearing, poi_bearing);
    if angle_delta.abs() < 25.0 {
        "na wprost"
    } else if angle_delta.abs() > 155.0 {
        "tuż za plecami"
    } else if angle_delta > 0.0 {
        "po prawej"
    } else {
        "po lewej"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fold_polish_ascii_handles_all_diacritics_including_l() {
        assert_eq!(fold_polish_ascii("Marszałkowska"), "marszalkowska");
        assert_eq!(fold_polish_ascii("Świętokrzyska"), "swietokrzyska");
        assert_eq!(fold_polish_ascii("Żabka / Łódź"), "zabka / lodz");
    }

    #[test]
    fn test_canonical_landmark_category_avoids_midword_false_positives() {
        assert_eq!(canonical_landmark_category("Kubuś Puchatek"), None);
        assert_eq!(canonical_landmark_category("profesor"), None);
        assert_eq!(canonical_landmark_category("komedia"), None);
        assert_eq!(canonical_landmark_category("bus_stop"), Some("bus_stop"));
        assert_eq!(canonical_landmark_category("bus"), Some("bus_stop"));
        assert_eq!(canonical_landmark_category("przystanek autobusowy"), Some("bus_stop"));
        assert_eq!(canonical_landmark_category("SOR"), Some("hospital"));
        assert_eq!(canonical_landmark_category("tram_stop"), Some("tram_stop"));
        assert_eq!(canonical_landmark_category("fire_station"), Some("fire_station"));
    }

    #[test]
    fn test_normalize_street_query_declensions() {
        let marszalkowska_candidates = normalize_street_query("na Marszałkowskiej");
        assert!(
            marszalkowska_candidates
                .iter()
                .any(|candidate| candidate == "marszalkowska"),
            "got: {:?}",
            marszalkowska_candidates
        );

        let swietokrzyska_candidates = normalize_street_query("ul. Świętokrzyskiej");
        assert!(
            swietokrzyska_candidates
                .iter()
                .any(|candidate| candidate == "swietokrzyska"),
            "got: {:?}",
            swietokrzyska_candidates
        );

        let jerozolimskie_candidates = normalize_street_query("w Alejach Jerozolimskich");
        assert!(
            jerozolimskie_candidates
                .iter()
                .any(|candidate| candidate.contains("jerozolimsk")),
            "got: {:?}",
            jerozolimskie_candidates
        );
    }

    #[test]
    fn test_haversine_and_relative_side() {
        let distance_meters = haversine_m(52.2300, 21.0100, 52.2390, 21.0100);
        assert!(
            distance_meters > 950.0 && distance_meters < 1050.0,
            "distance_meters={distance_meters}"
        );
        assert_eq!(
            relative_side_pl(52.2290, 21.0100, 52.2300, 21.0100, 52.2300, 21.0120),
            "po prawej"
        );
        assert_eq!(
            relative_side_pl(52.2290, 21.0100, 52.2300, 21.0100, 52.2300, 21.0080),
            "po lewej"
        );
    }
}
