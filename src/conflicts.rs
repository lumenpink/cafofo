//! Conflito no servidor (ADR-006 decisão 4, #60): mais recente manda
//! pelo horário de edição declarado; cópia perdedora só no servidor,
//! fora da árvore da usuária. Um motor só para sync e acesso direto
//! (WebDAV com base declarada).

use crate::db::{ConflictRecord, Database};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadOutcome {
    /// "accepted" | "won" | "lost" | "tombstoned"
    pub outcome: &'static str,
    pub conflict_id: Option<i64>,
    pub sha256: String,
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("mocambo-tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn loser_rel_path(user_id: &str, conflict_id: i64) -> String {
    format!(".conflicts/{}/{}.bin", user_id, conflict_id)
}

fn save_loser(
    db: &Database,
    storage_dir: &Path,
    user_id: &str,
    conflict_id: i64,
    bytes: &[u8],
) -> Result<(), String> {
    let rel = loser_rel_path(user_id, conflict_id);
    write_atomic(&storage_dir.join(&rel), bytes).map_err(|e| e.to_string())?;
    db.set_conflict_loser_path(conflict_id, &rel)
        .map_err(|e| e.to_string())
}

fn record_current(
    db: &Database,
    user_id: &str,
    rel_path: &str,
    bytes: &[u8],
    sha: &str,
    declared_mtime: i64,
    arrived_at: i64,
) -> Result<(), String> {
    let canonical = format!("users/{}/{}", user_id, rel_path);
    let file_name = Path::new(rel_path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "arquivo".to_string());
    let mime = mime_guess::from_path(rel_path)
        .first_or_octet_stream()
        .to_string();
    db.record_file_sync(
        user_id,
        &canonical,
        &file_name,
        bytes.len() as i64,
        sha,
        &mime,
        declared_mtime,
        arrived_at,
    )
    .map_err(|e| e.to_string())
}

/// Adjudica um upload. `rel_path` relativo à raiz da usuária, já
/// normalizado. `base_sha256` é o hash que o servidor tinha quando a
/// edição começou; divergência da base = conflito.
#[allow(clippy::too_many_arguments)]
pub fn adjudicate_upload(
    db: &Database,
    storage_dir: &Path,
    user_id: &str,
    rel_path: &str,
    bytes: &[u8],
    declared_mtime: Option<i64>,
    base_sha256: Option<&str>,
    device_id: Option<&str>,
) -> Result<UploadOutcome, String> {
    let arrived_at = now_ms();
    // Anti-ressurreição (#67): caminho com tombstone só aceita
    // recriação declarada depois da exclusão.
    if let Some(tombstone) = db
        .get_tombstone(user_id, rel_path, arrived_at)
        .map_err(|e| e.to_string())?
    {
        if crate::tombstones::recreation_allowed(&tombstone, declared_mtime) {
            db.clear_tombstone(user_id, rel_path)
                .map_err(|e| e.to_string())?;
        } else {
            return Ok(UploadOutcome {
                outcome: "tombstoned",
                conflict_id: None,
                sha256: tombstone.sha256.unwrap_or_else(|| sha256_hex(bytes)),
            });
        }
    }
    let declared_mtime = declared_mtime.unwrap_or(arrived_at);
    let incoming_sha = sha256_hex(bytes);
    let canonical = format!("users/{}/{}", user_id, rel_path);
    let physical: PathBuf = storage_dir.join(&canonical);
    let current = db.file_sync_meta(&canonical).map_err(|e| e.to_string())?;

    let accept = |db: &Database| -> Result<(), String> {
        write_atomic(&physical, bytes).map_err(|e| e.to_string())?;
        record_current(
            db,
            user_id,
            rel_path,
            bytes,
            &incoming_sha,
            declared_mtime,
            arrived_at,
        )
    };

    let Some((current_sha, current_declared, current_arrived, current_mtime)) = current else {
        accept(db)?;
        return Ok(UploadOutcome {
            outcome: "accepted",
            conflict_id: None,
            sha256: incoming_sha,
        });
    };

    let base_matches = match base_sha256 {
        Some(base) if !base.is_empty() => base == current_sha,
        _ => false,
    };
    if base_matches || incoming_sha == current_sha {
        accept(db)?;
        return Ok(UploadOutcome {
            outcome: "accepted",
            conflict_id: None,
            sha256: incoming_sha,
        });
    }

    // Conflito: base divergiu. Mais recente (declarado) manda.
    let current_declared = current_declared.unwrap_or(current_mtime);
    let current_arrived = current_arrived.unwrap_or(current_mtime);
    if declared_mtime > current_declared {
        let current_bytes = std::fs::read(&physical).unwrap_or_default();
        let conflict_id = db
            .create_conflict(
                user_id,
                rel_path,
                &incoming_sha,
                &current_sha,
                declared_mtime,
                current_declared,
                arrived_at,
                current_arrived,
                device_id,
            )
            .map_err(|e| e.to_string())?;
        save_loser(db, storage_dir, user_id, conflict_id, &current_bytes)?;
        accept(db)?;
        Ok(UploadOutcome {
            outcome: "won",
            conflict_id: Some(conflict_id),
            sha256: incoming_sha,
        })
    } else {
        let conflict_id = db
            .create_conflict(
                user_id,
                rel_path,
                &current_sha,
                &incoming_sha,
                current_declared,
                declared_mtime,
                current_arrived,
                arrived_at,
                device_id,
            )
            .map_err(|e| e.to_string())?;
        save_loser(db, storage_dir, user_id, conflict_id, bytes)?;
        Ok(UploadOutcome {
            outcome: "lost",
            conflict_id: Some(conflict_id),
            sha256: current_sha,
        })
    }
}

/// Restaura a perdedora como arquivo atual. A vencedora atual vira
/// nova cópia perdedora pendente: restaurar também é reversível.
/// Devolve o id do novo conflito, se houve vencedora a preservar.
pub fn restore_conflict(
    db: &Database,
    storage_dir: &Path,
    conflict: &ConflictRecord,
) -> Result<Option<i64>, String> {
    let loser_bytes =
        std::fs::read(storage_dir.join(&conflict.loser_storage_path)).map_err(|e| e.to_string())?;
    let canonical = format!("users/{}/{}", conflict.user_id, conflict.path);
    let physical = storage_dir.join(&canonical);
    let arrived_at = now_ms();

    let mut new_conflict_id = None;
    if let Ok(current_bytes) = std::fs::read(&physical) {
        let current_sha = sha256_hex(&current_bytes);
        if current_sha != conflict.loser_sha256 {
            let meta = db.file_sync_meta(&canonical).map_err(|e| e.to_string())?;
            let (cur_declared, cur_arrived) = match meta {
                Some((_, d, a, m)) => (d.unwrap_or(m), a.unwrap_or(m)),
                None => (conflict.winner_declared_mtime, conflict.winner_arrived_at),
            };
            let id = db
                .create_conflict(
                    &conflict.user_id,
                    &conflict.path,
                    &conflict.loser_sha256,
                    &current_sha,
                    conflict.loser_declared_mtime,
                    cur_declared,
                    arrived_at,
                    cur_arrived,
                    conflict.device_id.as_deref(),
                )
                .map_err(|e| e.to_string())?;
            save_loser(db, storage_dir, &conflict.user_id, id, &current_bytes)?;
            new_conflict_id = Some(id);
        }
    }

    write_atomic(&physical, &loser_bytes).map_err(|e| e.to_string())?;
    record_current(
        db,
        &conflict.user_id,
        &conflict.path,
        &loser_bytes,
        &conflict.loser_sha256,
        conflict.loser_declared_mtime,
        arrived_at,
    )?;
    db.set_conflict_status(conflict.id, "restored")
        .map_err(|e| e.to_string())?;
    Ok(new_conflict_id)
}

pub fn discard_conflict(
    db: &Database,
    storage_dir: &Path,
    conflict: &ConflictRecord,
) -> Result<(), String> {
    let _ = std::fs::remove_file(storage_dir.join(&conflict.loser_storage_path));
    db.set_conflict_status(conflict.id, "discarded")
        .map_err(|e| e.to_string())
}
