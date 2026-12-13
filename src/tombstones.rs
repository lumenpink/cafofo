//! Apagar em todos os dispositivos (ADR-007, #67).
//!
//! Ação explícita e sem volta, diferente de remover do dispositivo
//! (#65, mantém no servidor). O tombstone fica retido por
//! [`TOMBSTONE_RETENTION_DAYS`] dias: confirmações dos dispositivos
//! não encurtam a retenção, porque dispositivo que o servidor nunca
//! viu pode voltar dentro do prazo — é o tombstone que impede a
//! ressurreição do arquivo apagado.

use crate::conflicts::now_ms;
use crate::db::{Database, ShareRecord, TombstoneRecord};
use crate::offload::DAY_MS;
use std::path::Path;

pub const TOMBSTONE_RETENTION_DAYS: i64 = 180;

/// Apaga o arquivo do servidor e grava o tombstone. Devolve o
/// tombstone e os shares afetados (quem chama revoga no Fuxico,
/// como no WebDAV). `rel_path` já normalizado, relativo à usuária.
pub fn delete_everywhere(
    db: &Database,
    storage_dir: &Path,
    user_id: &str,
    rel_path: &str,
    device_id: Option<&str>,
) -> Result<(TombstoneRecord, Vec<ShareRecord>), String> {
    let canonical = format!("users/{}/{}", user_id, rel_path);
    let physical = storage_dir.join(&canonical);
    if physical.is_dir() {
        return Err("apagar em todos é por arquivo, não pasta".to_string());
    }
    let sha256 = db
        .file_sync_meta(&canonical)
        .map_err(|e| e.to_string())?
        .map(|(sha, _, _, _)| sha);
    let _ = std::fs::remove_file(&physical);
    let shares = db
        .remove_path_or_prefix(&canonical)
        .map_err(|e| e.to_string())?;
    // Favorito protege de remoção automática (#66), não dela mesma.
    let _ = db.set_favorite(user_id, rel_path, false);
    let deleted_at = now_ms();
    let tombstone = db
        .create_tombstone(
            user_id,
            rel_path,
            sha256.as_deref(),
            deleted_at,
            deleted_at + TOMBSTONE_RETENTION_DAYS * DAY_MS,
            device_id,
        )
        .map_err(|e| e.to_string())?;
    Ok((tombstone, shares))
}

/// O upload pode prosseguir apesar do tombstone? Só recriação
/// intencional declarada depois da exclusão; sem declarado, ou com
/// declarado antigo, é ressurreição e não passa.
pub fn recreation_allowed(tombstone: &TombstoneRecord, declared_mtime: Option<i64>) -> bool {
    matches!(declared_mtime, Some(declared) if declared > tombstone.deleted_at)
}
