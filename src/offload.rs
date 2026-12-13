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
    PendingChange,
    NotConfirmedOnServer,
}

impl KeepReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            KeepReason::Favorite => "favorite",
            KeepReason::TooRecent => "too_recent",
            KeepReason::PinnedFolder => "pinned_folder",
            KeepReason::PendingChange => "pending_change",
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
    pending_change: bool,
) -> Result<(), KeepReason> {
    // Favorito mantém indefinidamente (ADR-007, #66): primeira guarda.
    if favorite {
        return Err(KeepReason::Favorite);
    }
    if is_pinned(&entry.path, pins) {
        return Err(KeepReason::PinnedFolder);
    }
    // Alteração pendente na fila offline (#59) nunca é removida
    // automaticamente: apagar local perderia a edição (#68).
    if pending_change {
        return Err(KeepReason::PendingChange);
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
    pending_change: bool,
) -> OffloadDecision {
    let reason = match eligibility(
        entry,
        now_ms,
        retention_days,
        pins,
        favorite,
        pending_change,
    ) {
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

/// Arquivo local com o estado que a auditoria precisa (#68).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub entry: LocalEntry,
    pub favorite: bool,
    /// Alteração aguardando sincronização (fila offline do #59).
    pub pending_change: bool,
    /// Existência+integridade confirmadas no servidor (#65).
    pub server_confirmed: bool,
}

/// Ação oferecida por item da lista de auditoria (ADR-007, #68).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditAction {
    /// Desfavoritar ou desafixar a pasta.
    RemoveRestriction,
    /// Apagar só do dispositivo, por ação explícita dela.
    DeleteDirectly,
    /// Sincronizar, confirmar no servidor e apagar em seguida.
    SyncAndDelete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditItem {
    pub path: String,
    pub age_days: i64,
    /// `None` = elegível para remoção, só não rodou o ciclo.
    pub reason: Option<KeepReason>,
    pub actions: Vec<AuditAction>,
}

/// Lista de auditoria do offload: arquivos com mais de
/// `threshold_days` ainda no dispositivo, do mais antigo para o
/// mais novo, com a razão de cada um continuar e as ações cabíveis.
pub fn audit_old_files(
    entries: &[AuditEntry],
    now_ms: i64,
    threshold_days: i64,
    pins: &[String],
) -> Vec<AuditItem> {
    let mut items: Vec<AuditItem> = entries
        .iter()
        .filter_map(|audit| {
            let age_days = (now_ms - audit.entry.created_at_ms) / DAY_MS;
            if age_days <= threshold_days.max(1) {
                return None;
            }
            let reason = if audit.favorite {
                Some(KeepReason::Favorite)
            } else if is_pinned(&audit.entry.path, pins) {
                Some(KeepReason::PinnedFolder)
            } else if audit.pending_change {
                Some(KeepReason::PendingChange)
            } else if !audit.server_confirmed {
                Some(KeepReason::NotConfirmedOnServer)
            } else {
                None
            };
            let actions = match reason {
                Some(KeepReason::Favorite) | Some(KeepReason::PinnedFolder) => {
                    vec![AuditAction::RemoveRestriction, AuditAction::DeleteDirectly]
                }
                Some(KeepReason::PendingChange) | Some(KeepReason::NotConfirmedOnServer) => {
                    vec![AuditAction::SyncAndDelete, AuditAction::DeleteDirectly]
                }
                _ => vec![AuditAction::DeleteDirectly],
            };
            Some(AuditItem {
                path: audit.entry.path.clone(),
                age_days,
                reason,
                actions,
            })
        })
        .collect();
    items.sort_by(|a, b| b.age_days.cmp(&a.age_days).then(a.path.cmp(&b.path)));
    items
}
