//! Motor de sync seletivo (ADR-006, #59): biblioteca pura e reutilizável.
//!
//! Sem rede e sem amarra com app nenhum: quem chama decide como baixar
//! (WebDAV, HTTP) e onde guardar. Pasta fixada tem cópia integral
//! local; o resto é sob demanda. A fila offline persiste em JSON e
//! sobrevive a dias sem conexão — offline é o caminho normal.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Normaliza caminho relativo à raiz da usuária. `None` se inválido
/// (vazio, `..`, componente vazio no meio).
pub fn normalize_rel_path(path: &str) -> Option<String> {
    let clean = path.trim().trim_matches('/');
    if clean.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for part in clean.split('/') {
        match part {
            "" | "." => return None,
            ".." => return None,
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// `path` está dentro de alguma pasta fixada? Prefixo por componente:
/// `Drive/Base2` não é fixada por `Drive/Base`.
pub fn is_pinned(path: &str, pins: &[String]) -> bool {
    let Some(path) = normalize_rel_path(path) else {
        return false;
    };
    pins.iter().any(|pin| {
        normalize_rel_path(pin)
            .map(|pin| path == pin || path.starts_with(&format!("{}/", pin)))
            .unwrap_or(false)
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub path: String,
    pub sha256: String,
    pub size: i64,
    /// ms desde epoch (mesma unidade de `files.mtime`).
    pub mtime: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PendingOp {
    Upsert,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingChange {
    pub op: PendingOp,
    pub path: String,
    /// Hash que o servidor tinha quando a edição offline começou.
    /// `None` = arquivo nasceu offline. É a base da detecção de
    /// conflito (resolução no #60).
    pub base_sha256: Option<String>,
    /// Horário de edição declarado pelo dispositivo (ms).
    pub declared_mtime: i64,
    pub queued_at: i64,
}

/// Fila de alterações pendentes, persistente em JSON.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OfflineQueue {
    pending: Vec<PendingChange>,
}

impl OfflineQueue {
    pub fn load(path: &Path) -> std::io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)
    }

    pub fn pending(&self) -> &[PendingChange] {
        &self.pending
    }

    pub fn remove(&mut self, path: &str) {
        self.pending.retain(|c| c.path != path);
    }

    /// Enfileira coalescendo por caminho: a alteração mais nova manda,
    /// mas o `base_sha256` original é preservado (é contra ele que o
    /// conflito é detectado). Criar e apagar offline sem base cancela.
    pub fn enqueue(&mut self, change: PendingChange) {
        let Some(path) = normalize_rel_path(&change.path) else {
            return;
        };
        let mut change = PendingChange { path, ..change };
        if let Some(pos) = self.pending.iter().position(|c| c.path == change.path) {
            let old = self.pending.remove(pos);
            if change.op == PendingOp::Delete && old.base_sha256.is_none() {
                return; // nasceu e morreu offline: nada a reconciliar
            }
            if old.base_sha256.is_some() {
                change.base_sha256 = old.base_sha256;
            }
        }
        self.pending.push(change);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SyncAction {
    /// Pasta fixada: baixar integral para o dispositivo.
    Download { path: String },
    /// Enviar alteração local (pendente ou nova em pasta fixada).
    Upload { path: String },
    /// Propagar exclusão offline ao servidor.
    DeleteRemote { path: String },
    /// Não fixada: só aparece na árvore, baixa sob demanda.
    OnDemand { path: String },
    /// Base divergiu no servidor: não sobrescrever; resolução é o
    /// conflito no servidor (#60).
    Conflict { path: String },
    /// Apagado em todos os dispositivos (#67): apagar a cópia local,
    /// nunca ressuscitar com upload pendente.
    DeleteLocal { path: String },
}

/// Plano de reconciliação. Não executa nada: devolve o que fazer,
/// caminho a caminho, em ordem estável.
pub fn plan_sync(
    local: &[ManifestEntry],
    remote: &[ManifestEntry],
    pins: &[String],
    queue: &OfflineQueue,
    tombstones: &[String],
) -> Vec<SyncAction> {
    let local_map: BTreeMap<&str, &ManifestEntry> =
        local.iter().map(|e| (e.path.as_str(), e)).collect();
    let remote_map: BTreeMap<&str, &ManifestEntry> =
        remote.iter().map(|e| (e.path.as_str(), e)).collect();
    let pending_map: BTreeMap<&str, &PendingChange> = queue
        .pending()
        .iter()
        .map(|c| (c.path.as_str(), c))
        .collect();

    let mut paths: Vec<&str> = Vec::new();
    paths.extend(local_map.keys());
    paths.extend(remote_map.keys());
    paths.extend(pending_map.keys());
    paths.extend(tombstones.iter().map(|t| t.as_str()));
    paths.sort_unstable();
    paths.dedup();

    let mut plan = Vec::new();
    for path in paths {
        // Tombstone (#67) manda em tudo: apaga local e descarta
        // pendência, para dispositivo offline não ressuscitar.
        if tombstones.iter().any(|t| t == path) {
            if local_map.contains_key(path) || pending_map.contains_key(path) {
                plan.push(SyncAction::DeleteLocal {
                    path: path.to_string(),
                });
            }
            continue;
        }
        if let Some(change) = pending_map.get(path) {
            match change.op {
                PendingOp::Delete => plan.push(SyncAction::DeleteRemote {
                    path: path.to_string(),
                }),
                PendingOp::Upsert => {
                    let diverged = match (remote_map.get(path), &change.base_sha256) {
                        (Some(remote_entry), Some(base)) => &remote_entry.sha256 != base,
                        (Some(_), None) => true,
                        (None, _) => false,
                    };
                    let already_there = match (local_map.get(path), remote_map.get(path)) {
                        (Some(l), Some(r)) => l.sha256 == r.sha256,
                        _ => false,
                    };
                    if already_there {
                        // Upload anterior chegou; nada a fazer.
                    } else if diverged {
                        plan.push(SyncAction::Conflict {
                            path: path.to_string(),
                        });
                    } else {
                        plan.push(SyncAction::Upload {
                            path: path.to_string(),
                        });
                    }
                }
            }
            continue;
        }
        match (local_map.get(path), remote_map.get(path)) {
            (Some(l), Some(r)) if l.sha256 == r.sha256 => {}
            (_, Some(_)) if is_pinned(path, pins) => plan.push(SyncAction::Download {
                path: path.to_string(),
            }),
            (None, Some(_)) => plan.push(SyncAction::OnDemand {
                path: path.to_string(),
            }),
            (Some(_), Some(_)) => plan.push(SyncAction::OnDemand {
                path: path.to_string(),
            }),
            (Some(_), None) if is_pinned(path, pins) => plan.push(SyncAction::Upload {
                path: path.to_string(),
            }),
            _ => {}
        }
    }
    plan
}
