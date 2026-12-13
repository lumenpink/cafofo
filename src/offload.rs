//! Remoção automática do dispositivo (ADR-007, #65): motor puro.
//!
//! Apagar do dispositivo é o ponto sem volta: só remove arquivo
//! vencido, fora de pasta fixada (ADR-006: cópia integral, não
//! cache) e com existência+integridade confirmadas no servidor
//! (check por SHA-256). Sem confirmação, mantém e registra o motivo;
//! tenta de novo no próximo ciclo.

use crate::sync::is_pinned;
use serde::{Deserialize, Serialize};

/// Prazo padrão de remoção do dispositivo, em dias (ADR-007).
/// Configurável por dispositivo; os 15 dias antigos estão superseded.
pub const DEFAULT_RETENTION_DAYS: i64 = 90;

pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Arquivo ainda presente no dispositivo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalEntry {
    /// Caminho relativo à raiz da usuária.
    pub path: String,
    pub sha256: String,
    /// Criação/edição local, ms desde epoch.
    pub created_at_ms: i64,
}

/// Por que um arquivo vencido (ou não) continua no dispositivo.
/// É o motivo registrado na auditoria do offload (#68).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeepReason {
    Favorite,
    TooRecent,
    PinnedFolder,
    NotConfirmedOnServer,
}

impl KeepReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            KeepReason::Favorite => "favorite",
            KeepReason::TooRecent => "too_recent",
            KeepReason::PinnedFolder => "pinned_folder",
            KeepReason::NotConfirmedOnServer => "not_confirmed_on_server",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffloadDecision {
    pub path: String,
    pub remove: bool,
    /// `None` quando remove; motivo registrado quando mantém.
    pub reason: Option<KeepReason>,
}

/// O arquivo está vencido e fora de pasta fixada, ou seja, merece a
/// verificação prévia no servidor? `Err(motivo)` = nem consulta.
pub fn eligibility(
    entry: &LocalEntry,
    now_ms: i64,
    retention_days: i64,
    pins: &[String],
    favorite: bool,
) -> Result<(), KeepReason> {
    // Favorito mantém indefinidamente (ADR-007, #66): primeira guarda.
    if favorite {
        return Err(KeepReason::Favorite);
    }
    if is_pinned(&entry.path, pins) {
        return Err(KeepReason::PinnedFolder);
    }
    if now_ms - entry.created_at_ms < retention_days.max(1) * DAY_MS {
        return Err(KeepReason::TooRecent);
    }
    Ok(())
}

/// Decisão completa. `server_confirmed` é o resultado do check por
/// SHA-256 no servidor (existência + integridade); só é consultado
/// para arquivo elegível, e sem confirmação nunca remove.
pub fn decide(
    entry: &LocalEntry,
    now_ms: i64,
    retention_days: i64,
    pins: &[String],
    server_confirmed: bool,
    favorite: bool,
) -> OffloadDecision {
    let reason = match eligibility(entry, now_ms, retention_days, pins, favorite) {
        Err(reason) => Some(reason),
        Ok(()) if !server_confirmed => Some(KeepReason::NotConfirmedOnServer),
        Ok(()) => None,
    };
    OffloadDecision {
        path: entry.path.clone(),
        remove: reason.is_none(),
        reason,
    }
}
