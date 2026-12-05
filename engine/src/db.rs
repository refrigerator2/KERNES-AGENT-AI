use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::polish::fold_polish_ascii;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoiRecord {
    pub id: i64,
    pub osm_id: String,
    pub name: String,
    pub category: String,
    pub street: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockadeRecord {
    pub id: i64,
    pub edge_ids: Vec<String>,
    pub street_name: String,
    pub hazard_type: String,
    pub radius_m: f64,
    pub blocks_foot: bool,
    pub blocks_vehicle: bool,
    pub status: String,
    pub report_ids: Vec<i64>,
    pub confirmed_count: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditVerification {
    pub valid: bool,
    pub total_entries: usize,
    pub last_hash: String,
    pub error: Option<String>,
}

pub struct CrisisDb {
    connection_lock: Mutex<Connection>,
    pub backup_dir: PathBuf,
}

impl CrisisDb {
    pub fn open(database_path: &Path, backup_dir: &Path) -> Result<Self> {
        if let Some(parent_directory) = database_path.parent() {
            fs::create_dir_all(parent_directory)
                .with_context(|| format!("create parent dir for {:?}", database_path))?;
        }
        fs::create_dir_all(backup_dir)
            .with_context(|| format!("create backup dir {:?}", backup_dir))?;

        let connection = Connection::open(database_path)
            .with_context(|| format!("open sqlite db {:?}", database_path))?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA busy_timeout=5000;
                 PRAGMA foreign_keys=ON;",
            )
            .context("set sqlite WAL pragmas")?;

        Self::ensure_schema(&connection)?;

        Ok(Self {
            connection_lock: Mutex::new(connection),
            backup_dir: backup_dir.to_path_buf(),
        })
    }

    fn ensure_schema(connection: &Connection) -> Result<()> {
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS reports (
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
                );",
            )
            .context("ensure sqlite schema")?;
        Ok(())
    }

    #[cfg(test)]
    pub fn insert_poi(
        &self,
        osm_id: &str,
        name: &str,
        category: &str,
        street: &str,
        latitude: f64,
        longitude: f64,
    ) -> Result<i64> {
        let connection = self.connection_lock.lock().expect("db mutex poisoned");
        connection.execute(
            "INSERT INTO pois (osm_id, name, category, street, lat, lon) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![osm_id, name, category, street, latitude, longitude],
        )?;
        let poi_id = connection.last_insert_rowid();
        connection.execute(
            "INSERT INTO pois_fts (rowid, name, category, street) VALUES (?1, ?2, ?3, ?4)",
            params![
                poi_id,
                fold_polish_ascii(name),
                category,
                fold_polish_ascii(street)
            ],
        )?;
        connection.execute(
            "INSERT INTO pois_rtree (id, min_lat, max_lat, min_lon, max_lon) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![poi_id, latitude, latitude, longitude, longitude],
        )?;
        Ok(poi_id)
    }

    pub fn create_backup_locked(
        source_connection: &Connection,
        backup_directory: &Path,
        backup_tag: &str,
    ) -> Result<PathBuf> {
        fs::create_dir_all(backup_directory)?;
        let timestamp_label = Utc::now().format("%Y%m%d_%H%M%S_%3f");
        let sanitized_tag: String = backup_tag
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        let backup_filename = format!("crisis_{timestamp_label}_{sanitized_tag}.db");
        let backup_destination_path = backup_directory.join(backup_filename);
        let mut destination_connection = Connection::open(&backup_destination_path)
            .with_context(|| format!("open backup target {:?}", backup_destination_path))?;
        let online_backup =
            rusqlite::backup::Backup::new(source_connection, &mut destination_connection)?;
        online_backup.run_to_completion(128, Duration::from_millis(2), None)?;

        let mut existing_backups: Vec<PathBuf> = fs::read_dir(backup_directory)?
            .filter_map(|entry| entry.ok().map(|dir_entry| dir_entry.path()))
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("db"))
            .collect();
        existing_backups.sort();
        if existing_backups.len() > 25 {
            for obsolete_backup in &existing_backups[..existing_backups.len() - 25] {
                let _ = fs::remove_file(obsolete_backup);
            }
        }
        Ok(backup_destination_path)
    }

    pub fn compute_audit_hash(
        previous_hash: &str,
        timestamp: &str,
        action: &str,
        params_json: &str,
        result_summary: &str,
    ) -> String {
        let mut hasher = Sha256::new();
        hasher.update(previous_hash.as_bytes());
        hasher.update(timestamp.as_bytes());
        hasher.update(action.as_bytes());
        hasher.update(params_json.as_bytes());
        hasher.update(result_summary.as_bytes());
        let digest_bytes = hasher.finalize();
        let mut hex_digest = String::with_capacity(64);
        for byte in digest_bytes {
            hex_digest.push_str(&format!("{:02x}", byte));
        }
        hex_digest
    }

    pub fn append_audit_locked(
        connection: &Connection,
        actor: &str,
        action: &str,
        params_json: &str,
        result_summary: &str,
    ) -> Result<String> {
        let previous_hash: String = connection
            .query_row(
                "SELECT entry_hash FROM audit_log ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_else(|| "0".repeat(64));

        let timestamp = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let entry_hash = Self::compute_audit_hash(
            &previous_hash,
            &timestamp,
            action,
            params_json,
            result_summary,
        );

        connection.execute(
            "INSERT INTO audit_log (timestamp, actor, action, params_json, result_summary, prev_hash, entry_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                timestamp,
                actor,
                action,
                params_json,
                result_summary,
                previous_hash,
                entry_hash
            ],
        )?;
        Ok(entry_hash)
    }

    #[cfg(test)]
    pub fn append_audit_log(
        &self,
        actor: &str,
        action: &str,
        params_json: &str,
        result_summary: &str,
    ) -> Result<String> {
        let connection = self.connection_lock.lock().expect("db mutex poisoned");
        Self::append_audit_locked(&connection, actor, action, params_json, result_summary)
    }

    pub fn verify_audit_chain(&self) -> Result<AuditVerification> {
        let connection = self.connection_lock.lock().expect("db mutex poisoned");
        let mut statement = connection.prepare(
            "SELECT id, timestamp, action, params_json, result_summary, prev_hash, entry_hash
             FROM audit_log ORDER BY id ASC",
        )?;
        let audit_rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
            ))
        })?;

        let mut expected_previous_hash = "0".repeat(64);
        let mut checked_entries_count = 0usize;
        for row_result in audit_rows {
            let (
                entry_id,
                timestamp,
                action,
                params_json,
                result_summary,
                stored_previous_hash,
                stored_entry_hash,
            ) = row_result?;
            checked_entries_count += 1;
            if stored_previous_hash != expected_previous_hash {
                return Ok(AuditVerification {
                    valid: false,
                    total_entries: checked_entries_count,
                    last_hash: expected_previous_hash,
                    error: Some(format!(
                        "Chain break at audit_log id={entry_id}: prev_hash mismatch"
                    )),
                });
            }
            let recomputed_hash = Self::compute_audit_hash(
                &stored_previous_hash,
                &timestamp,
                &action,
                &params_json,
                &result_summary,
            );
            if recomputed_hash != stored_entry_hash {
                return Ok(AuditVerification {
                    valid: false,
                    total_entries: checked_entries_count,
                    last_hash: expected_previous_hash,
                    error: Some(format!(
                        "Hash tampering detected at audit_log id={entry_id}: expected {recomputed_hash}, found {stored_entry_hash}"
                    )),
                });
            }
            expected_previous_hash = stored_entry_hash;
        }

        Ok(AuditVerification {
            valid: true,
            total_entries: checked_entries_count,
            last_hash: expected_previous_hash,
            error: None,
        })
    }

    pub fn list_blockades(&self, include_cleared: bool) -> Result<Vec<BlockadeRecord>> {
        let connection = self.connection_lock.lock().expect("db mutex poisoned");
        let query_sql = if include_cleared {
            "SELECT id, edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at
             FROM blockades ORDER BY id DESC"
        } else {
            "SELECT id, edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at
             FROM blockades WHERE status != 'cleared' ORDER BY id DESC"
        };
        let mut statement = connection.prepare(query_sql)?;
        let blockade_rows = statement.query_map([], |row| {
            let edge_ids_json: String = row.get(1)?;
            let report_ids_json: String = row.get(8)?;
            let edge_ids: Vec<String> = serde_json::from_str(&edge_ids_json).unwrap_or_default();
            let report_ids: Vec<i64> = serde_json::from_str(&report_ids_json).unwrap_or_default();
            Ok(BlockadeRecord {
                id: row.get(0)?,
                edge_ids,
                street_name: row.get(2)?,
                hazard_type: row.get(3)?,
                radius_m: row.get(4)?,
                blocks_foot: row.get::<_, i64>(5)? != 0,
                blocks_vehicle: row.get::<_, i64>(6)? != 0,
                status: row.get(7)?,
                report_ids,
                confirmed_count: row.get(9)?,
                updated_at: row.get(10)?,
            })
        })?;

        let mut blockades = Vec::new();
        for blockade_result in blockade_rows {
            blockades.push(blockade_result?);
        }
        Ok(blockades)
    }

    pub fn find_overlapping_blockades(
        &self,
        edge_ids: &[String],
        street_name: &str,
    ) -> Result<Vec<BlockadeRecord>> {
        let active_blockades = self.list_blockades(false)?;
        let target_edge_set: HashSet<&String> = edge_ids.iter().collect();
        let target_street_folded = fold_polish_ascii(street_name);
        let mut overlapping_blockades = Vec::new();
        for blockade in active_blockades {
            let has_edge_overlap = blockade
                .edge_ids
                .iter()
                .any(|edge_id| target_edge_set.contains(edge_id));
            let has_same_street = !target_street_folded.is_empty()
                && fold_polish_ascii(&blockade.street_name) == target_street_folded;
            if has_edge_overlap || (target_edge_set.is_empty() && has_same_street) {
                overlapping_blockades.push(blockade);
            }
        }
        Ok(overlapping_blockades)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_report_locked(
        connection: &Connection,
        raw_text: &str,
        source_tier: &str,
        street_norm: Option<&str>,
        cross_street_norm: Option<&str>,
        hazard_type: &str,
        severity: &str,
        confidence: f64,
    ) -> Result<i64> {
        let created_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        connection.execute(
            "INSERT INTO reports (raw_text, source_tier, street_norm, cross_street_norm, hazard_type, severity, confidence, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                raw_text,
                source_tier,
                street_norm,
                cross_street_norm,
                hazard_type,
                severity,
                confidence,
                created_at
            ],
        )?;
        Ok(connection.last_insert_rowid())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_blockade_or_corroborate(
        &self,
        raw_text: &str,
        source_tier: &str,
        street_name: &str,
        cross_street_norm: Option<&str>,
        hazard_type: &str,
        severity: &str,
        confidence: f64,
        edge_ids: &[String],
        radius_m: f64,
        blocks_foot: bool,
        blocks_vehicle: bool,
        operator_approved: bool,
        params_json: &str,
    ) -> Result<(BlockadeRecord, i64, String, PathBuf, String)> {
        let overlapping_blockades = self.find_overlapping_blockades(edge_ids, street_name)?;
        let mut connection = self.connection_lock.lock().expect("db mutex poisoned");
        let backup_path = Self::create_backup_locked(&connection, &self.backup_dir, "add_blockade")?;
        let updated_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

        let transaction = connection.transaction()?;
        let report_id = Self::insert_report_locked(
            &transaction,
            raw_text,
            source_tier,
            Some(street_name),
            cross_street_norm,
            hazard_type,
            severity,
            confidence,
        )?;

        let is_clearance_claim =
            hazard_type.eq_ignore_ascii_case("cleared") || severity.eq_ignore_ascii_case("passable");

        let (blockade, outcome) = if let Some(mut existing_blockade) = overlapping_blockades.into_iter().next() {
            let mut merged_edge_set: HashSet<String> = existing_blockade.edge_ids.iter().cloned().collect();
            for edge_id in edge_ids {
                merged_edge_set.insert(edge_id.clone());
            }
            let mut merged_edge_list: Vec<String> = merged_edge_set.into_iter().collect();
            merged_edge_list.sort();
            existing_blockade.edge_ids = merged_edge_list;
            if !existing_blockade.report_ids.contains(&report_id) {
                existing_blockade.report_ids.push(report_id);
            }
            existing_blockade.confirmed_count += 1;
            existing_blockade.updated_at = updated_at.clone();

            let outcome_label = if is_clearance_claim {
                existing_blockade.status = "conflict".to_string();
                "conflict_flagged".to_string()
            } else if existing_blockade.hazard_type.eq_ignore_ascii_case(hazard_type) {
                if operator_approved
                    || source_tier.eq_ignore_ascii_case("responder")
                    || existing_blockade.confirmed_count >= 2
                {
                    existing_blockade.status = "confirmed".to_string();
                }
                existing_blockade.blocks_foot = existing_blockade.blocks_foot || blocks_foot;
                existing_blockade.blocks_vehicle = existing_blockade.blocks_vehicle || blocks_vehicle;
                existing_blockade.radius_m = existing_blockade.radius_m.max(radius_m);
                "corroborated".to_string()
            } else {
                existing_blockade.status = if operator_approved {
                    "confirmed".to_string()
                } else {
                    "conflict".to_string()
                };
                "conflict_flagged".to_string()
            };

            transaction.execute(
                "UPDATE blockades
                 SET edge_ids_json = ?1, radius_m = ?2, blocks_foot = ?3, blocks_vehicle = ?4,
                     status = ?5, report_ids_json = ?6, confirmed_count = ?7, updated_at = ?8
                 WHERE id = ?9",
                params![
                    serde_json::to_string(&existing_blockade.edge_ids)?,
                    existing_blockade.radius_m,
                    if existing_blockade.blocks_foot { 1 } else { 0 },
                    if existing_blockade.blocks_vehicle { 1 } else { 0 },
                    existing_blockade.status,
                    serde_json::to_string(&existing_blockade.report_ids)?,
                    existing_blockade.confirmed_count,
                    existing_blockade.updated_at,
                    existing_blockade.id,
                ],
            )?;
            (existing_blockade, outcome_label)
        } else {
            let initial_status = if operator_approved || source_tier.eq_ignore_ascii_case("responder") {
                "confirmed".to_string()
            } else {
                "unverified".to_string()
            };
            let report_ids = vec![report_id];
            transaction.execute(
                "INSERT INTO blockades (edge_ids_json, street_name, hazard_type, radius_m, blocks_foot, blocks_vehicle, status, report_ids_json, confirmed_count, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9)",
                params![
                    serde_json::to_string(edge_ids)?,
                    street_name,
                    hazard_type,
                    radius_m,
                    if blocks_foot { 1 } else { 0 },
                    if blocks_vehicle { 1 } else { 0 },
                    initial_status,
                    serde_json::to_string(&report_ids)?,
                    updated_at,
                ],
            )?;
            let blockade_id = transaction.last_insert_rowid();
            let new_blockade = BlockadeRecord {
                id: blockade_id,
                edge_ids: edge_ids.to_vec(),
                street_name: street_name.to_string(),
                hazard_type: hazard_type.to_string(),
                radius_m,
                blocks_foot,
                blocks_vehicle,
                status: initial_status,
                report_ids,
                confirmed_count: 1,
                updated_at,
            };
            (new_blockade, "created".to_string())
        };

        let result_summary = format!(
            "Blokada #{id} ({street}) [{status}] {outcome}, Raport #{report_id}",
            id = blockade.id,
            street = blockade.street_name,
            status = blockade.status,
        );
        let audit_hash = Self::append_audit_locked(
            &transaction,
            source_tier,
            "add_blockade",
            params_json,
            &result_summary,
        )?;
        transaction.commit()?;

        Ok((blockade, report_id, outcome, backup_path, audit_hash))
    }

    pub fn clear_blockade(
        &self,
        blockade_id: i64,
        reason: &str,
        actor: &str,
        params_json: &str,
    ) -> Result<(BlockadeRecord, PathBuf, String)> {
        let mut connection = self.connection_lock.lock().expect("db mutex poisoned");
        let backup_path =
            Self::create_backup_locked(&connection, &self.backup_dir, "clear_blockade")?;
        let updated_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let transaction = connection.transaction()?;

        let updated_rows = transaction.execute(
            "UPDATE blockades SET status = 'cleared', updated_at = ?1 WHERE id = ?2",
            params![updated_at, blockade_id],
        )?;
        if updated_rows == 0 {
            anyhow::bail!("Blokada #{blockade_id} not found");
        }

        let result_summary = format!("Cleared Blokada #{blockade_id}: {reason}");
        let audit_hash = Self::append_audit_locked(
            &transaction,
            actor,
            "clear_blockade",
            params_json,
            &result_summary,
        )?;
        transaction.commit()?;
        drop(connection);

        let cleared_record = self
            .list_blockades(true)?
            .into_iter()
            .find(|blockade| blockade.id == blockade_id)
            .context("reload cleared blockade")?;
        Ok((cleared_record, backup_path, audit_hash))
    }

    pub fn resolve_conflict(
        &self,
        blockade_id: i64,
        resolution: &str,
        notes: &str,
        actor: &str,
        params_json: &str,
    ) -> Result<(BlockadeRecord, PathBuf, String)> {
        let resolved_status = match resolution.to_ascii_lowercase().as_str() {
            "confirm" | "confirmed" | "keep" | "block" => "confirmed",
            "clear" | "cleared" | "reopen" | "passable" => "cleared",
            other => anyhow::bail!("Invalid resolution '{other}'. Expected 'confirm' or 'clear'"),
        };

        let mut connection = self.connection_lock.lock().expect("db mutex poisoned");
        let backup_path =
            Self::create_backup_locked(&connection, &self.backup_dir, "resolve_conflict")?;
        let updated_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let transaction = connection.transaction()?;

        let updated_rows = transaction.execute(
            "UPDATE blockades SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![resolved_status, updated_at, blockade_id],
        )?;
        if updated_rows == 0 {
            anyhow::bail!("Blokada #{blockade_id} not found");
        }

        let result_summary =
            format!("Resolved Blokada #{blockade_id} -> {resolved_status} ({notes})");
        let audit_hash = Self::append_audit_locked(
            &transaction,
            actor,
            "resolve_conflict",
            params_json,
            &result_summary,
        )?;
        transaction.commit()?;
        drop(connection);

        let resolved_record = self
            .list_blockades(true)?
            .into_iter()
            .find(|blockade| blockade.id == blockade_id)
            .context("reload resolved blockade")?;
        Ok((resolved_record, backup_path, audit_hash))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_route_history(
        &self,
        from_label: &str,
        to_label: &str,
        mode: &str,
        coords_json: &str,
        instructions_md: &str,
        avoided_blockade_ids: &[i64],
        params_json: &str,
        result_summary: &str,
    ) -> Result<(i64, String)> {
        let mut connection = self.connection_lock.lock().expect("db mutex poisoned");
        let created_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let transaction = connection.transaction()?;
        transaction.execute(
            "INSERT INTO routes_history (from_label, to_label, mode, coords_json, instructions_md, avoided_blockade_ids_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                from_label,
                to_label,
                mode,
                coords_json,
                instructions_md,
                serde_json::to_string(avoided_blockade_ids)?,
                created_at
            ],
        )?;
        let route_id = transaction.last_insert_rowid();
        let audit_hash =
            Self::append_audit_locked(&transaction, "engine", "route", params_json, result_summary)?;
        transaction.commit()?;
        Ok((route_id, audit_hash))
    }

    pub fn search_pois_fts(
        &self,
        query: &str,
        category_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<PoiRecord>> {
        let folded_query = fold_polish_ascii(query);
        let prefix_tokens: Vec<String> = folded_query
            .split_whitespace()
            .filter(|token| token.len() >= 2)
            .map(|token| {
                let alphanumeric_token: String = token
                    .chars()
                    .filter(|character| character.is_alphanumeric())
                    .collect();
                format!("{alphanumeric_token}*")
            })
            .filter(|token| token.len() > 1)
            .collect();
        if prefix_tokens.is_empty() && category_filter.is_none() {
            return Ok(Vec::new());
        }

        let connection = self.connection_lock.lock().expect("db mutex poisoned");
        let mut matching_pois = Vec::new();
        if !prefix_tokens.is_empty() {
            let fts_match_expression = prefix_tokens.join(" ");
            let query_sql = if category_filter.is_some() {
                "SELECT p.id, p.osm_id, p.name, p.category, p.street, p.lat, p.lon
                 FROM pois_fts f
                 JOIN pois p ON p.id = f.rowid
                 WHERE pois_fts MATCH ?1 AND p.category = ?2
                 ORDER BY bm25(pois_fts)
                 LIMIT ?3"
            } else {
                "SELECT p.id, p.osm_id, p.name, p.category, p.street, p.lat, p.lon
                 FROM pois_fts f
                 JOIN pois p ON p.id = f.rowid
                 WHERE pois_fts MATCH ?1
                 ORDER BY bm25(pois_fts)
                 LIMIT ?2"
            };
            let mut statement = connection.prepare(query_sql)?;
            let row_to_poi = |row: &rusqlite::Row<'_>| {
                Ok(PoiRecord {
                    id: row.get(0)?,
                    osm_id: row.get(1)?,
                    name: row.get(2)?,
                    category: row.get(3)?,
                    street: row.get(4)?,
                    lat: row.get(5)?,
                    lon: row.get(6)?,
                })
            };
            if let Some(category) = category_filter {
                let rows =
                    statement.query_map(params![fts_match_expression, category, limit as i64], row_to_poi)?;
                for poi_result in rows {
                    matching_pois.push(poi_result?);
                }
            } else {
                let rows =
                    statement.query_map(params![fts_match_expression, limit as i64], row_to_poi)?;
                for poi_result in rows {
                    matching_pois.push(poi_result?);
                }
            }
        } else if let Some(category) = category_filter {
            let mut statement = connection.prepare(
                "SELECT id, osm_id, name, category, street, lat, lon
                 FROM pois WHERE category = ?1 LIMIT ?2",
            )?;
            let rows = statement.query_map(params![category, limit as i64], |row| {
                Ok(PoiRecord {
                    id: row.get(0)?,
                    osm_id: row.get(1)?,
                    name: row.get(2)?,
                    category: row.get(3)?,
                    street: row.get(4)?,
                    lat: row.get(5)?,
                    lon: row.get(6)?,
                })
            })?;
            for poi_result in rows {
                matching_pois.push(poi_result?);
            }
        }
        Ok(matching_pois)
    }

    pub fn pois_in_bbox(
        &self,
        min_latitude: f64,
        max_latitude: f64,
        min_longitude: f64,
        max_longitude: f64,
        category_filter: Option<&str>,
    ) -> Result<Vec<PoiRecord>> {
        let connection = self.connection_lock.lock().expect("db mutex poisoned");
        let query_sql = if category_filter.is_some() {
            "SELECT p.id, p.osm_id, p.name, p.category, p.street, p.lat, p.lon
             FROM pois_rtree r
             JOIN pois p ON p.id = r.id
             WHERE r.min_lat >= ?1 AND r.max_lat <= ?2 AND r.min_lon >= ?3 AND r.max_lon <= ?4
               AND p.category = ?5"
        } else {
            "SELECT p.id, p.osm_id, p.name, p.category, p.street, p.lat, p.lon
             FROM pois_rtree r
             JOIN pois p ON p.id = r.id
             WHERE r.min_lat >= ?1 AND r.max_lat <= ?2 AND r.min_lon >= ?3 AND r.max_lon <= ?4"
        };
        let mut statement = connection.prepare(query_sql)?;
        let row_to_poi = |row: &rusqlite::Row<'_>| {
            Ok(PoiRecord {
                id: row.get(0)?,
                osm_id: row.get(1)?,
                name: row.get(2)?,
                category: row.get(3)?,
                street: row.get(4)?,
                lat: row.get(5)?,
                lon: row.get(6)?,
            })
        };
        let mut nearby_pois = Vec::new();
        if let Some(category) = category_filter {
            let rows = statement.query_map(
                params![min_latitude, max_latitude, min_longitude, max_longitude, category],
                row_to_poi,
            )?;
            for poi_result in rows {
                nearby_pois.push(poi_result?);
            }
        } else {
            let rows = statement.query_map(
                params![min_latitude, max_latitude, min_longitude, max_longitude],
                row_to_poi,
            )?;
            for poi_result in rows {
                nearby_pois.push(poi_result?);
            }
        }
        Ok(nearby_pois)
    }

    pub fn pois_by_category(&self, category: &str) -> Result<Vec<PoiRecord>> {
        let connection = self.connection_lock.lock().expect("db mutex poisoned");
        let mut statement = connection.prepare(
            "SELECT id, osm_id, name, category, street, lat, lon
             FROM pois WHERE category = ?1",
        )?;
        let rows = statement.query_map(params![category], |row| {
            Ok(PoiRecord {
                id: row.get(0)?,
                osm_id: row.get(1)?,
                name: row.get(2)?,
                category: row.get(3)?,
                street: row.get(4)?,
                lat: row.get(5)?,
                lon: row.get(6)?,
            })
        })?;
        let mut category_pois = Vec::new();
        for poi_result in rows {
            category_pois.push(poi_result?);
        }
        Ok(category_pois)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn create_temp_test_dir(test_name: &str) -> PathBuf {
        let timestamp_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_path = std::env::temp_dir().join(format!("nk_test_{test_name}_{timestamp_nanos}"));
        fs::create_dir_all(&temp_path).unwrap();
        temp_path
    }

    #[test]
    fn test_black_box_hash_chain_and_tamper_detection() {
        let test_dir = create_temp_test_dir("blackbox");
        let database = CrisisDb::open(&test_dir.join("crisis.db"), &test_dir.join("backups")).unwrap();

        let first_hash = database
            .append_audit_log("tester", "add_blockade", "{}", "ok 1")
            .unwrap();
        let second_hash = database
            .append_audit_log("tester", "route", "{\"from\":1}", "ok 2")
            .unwrap();
        assert_ne!(first_hash, second_hash);

        let valid_verification = database.verify_audit_chain().unwrap();
        assert!(valid_verification.valid);
        assert_eq!(valid_verification.total_entries, 2);

        {
            let connection = database.connection_lock.lock().unwrap();
            connection
                .execute(
                    "UPDATE audit_log SET result_summary = 'TAMPERED' WHERE id = 1",
                    [],
                )
                .unwrap();
        }
        let tampered_verification = database.verify_audit_chain().unwrap();
        assert!(!tampered_verification.valid);
        assert!(tampered_verification
            .error
            .unwrap_or_default()
            .contains("Hash tampering detected"));

        let _ = fs::remove_dir_all(test_dir);
    }

    #[test]
    fn test_fts5_with_polish_l_and_rtree_bbox() {
        let test_dir = create_temp_test_dir("fts_rtree");
        let database = CrisisDb::open(&test_dir.join("crisis.db"), &test_dir.join("backups")).unwrap();
        let zabka_id = database
            .insert_poi(
                "node/1",
                "Żabka",
                "convenience",
                "Marszałkowska",
                52.235,
                21.008,
            )
            .unwrap();
        let _pharmacy_id = database
            .insert_poi(
                "node/2",
                "Apteka Słoneczna",
                "pharmacy",
                "Świętokrzyska",
                52.2352,
                21.0084,
            )
            .unwrap();

        let fts_matches = database.search_pois_fts("Marszałkowska", None, 10).unwrap();
        assert_eq!(fts_matches.len(), 1);
        assert_eq!(fts_matches[0].id, zabka_id);

        let bbox_matches = database
            .pois_in_bbox(52.234, 52.236, 21.007, 21.009, Some("pharmacy"))
            .unwrap();
        assert_eq!(bbox_matches.len(), 1);
        assert_eq!(bbox_matches[0].name, "Apteka Słoneczna");

        let _ = fs::remove_dir_all(test_dir);
    }
}
