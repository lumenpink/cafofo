//! Núcleo do drive montado (ADR-006 decisão 5, #61): árvore do
//! manifesto do #59, cache integral de pasta fixada, resto sob
//! demanda, escrita sempre local + fila offline, conflito e
//! tombstone resolvidos no servidor (#60/#67).
//!
//! Sem dependência de FUSE e sem amarra com app nenhum: o binário
//! `mocambo-fuse` monta isto no Linux; qualquer cliente desktop pode
//! reusar o mesmo motor. Todas as operações são síncronas (callbacks
//! de sistema de arquivos são síncronos) e serializadas por um mutex
//! — correção primeiro, paralelismo depois.

use crate::sync::{is_pinned, normalize_rel_path, OfflineQueue, PendingChange, PendingOp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFile {
    pub path: String,
    pub sha256: String,
    pub size: i64,
    /// ms desde epoch (mesma unidade de `files.mtime`).
    pub mtime: i64,
    pub pinned: bool,
    #[serde(default)]
    pub favorite: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteManifest {
    pub pinned: Vec<String>,
    pub files: Vec<RemoteFile>,
    /// Caminhos apagados em todos os dispositivos (#67) ainda não
    /// confirmados por este dispositivo.
    #[serde(default)]
    pub tombstones: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadOutcome {
    /// Versão local venceu/foi gravada; `sha256` é o do servidor.
    Stored { sha256: String },
    /// Outra versão mais recente venceu (#60); a perdedora ficou só
    /// no servidor e o cache deve voltar a ser a vencedora.
    Lost { sha256: String },
    /// Caminho com tombstone (#67): não ressuscitar.
    Tombstoned,
}

/// Transporte até o servidor. Erro = sem rede/servidor indisponível
/// na prática: o núcleo trata como offline e segue do cache/fila.
pub trait Remote: Send + Sync {
    fn manifest(&self) -> Result<RemoteManifest, String>;
    fn download(&self, path: &str) -> Result<Vec<u8>, String>;
    fn upload(
        &self,
        path: &str,
        bytes: &[u8],
        base_sha256: Option<&str>,
        declared_mtime: i64,
    ) -> Result<UploadOutcome, String>;
    fn delete_everywhere(&self, path: &str) -> Result<(), String>;
    fn ack_tombstones(&self, paths: &[String]) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriveError {
    NotFound,
    /// Existe no servidor, não está em cache e não há rede.
    NotCached,
    IsDir,
    NotDir,
    Exists,
    NotEmpty,
    NotPermitted,
    InvalidPath,
    Remote(String),
    Io(String),
}

impl std::fmt::Display for DriveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DriveError::NotFound => write!(f, "não encontrado"),
            DriveError::NotCached => write!(f, "sem cache local e sem rede"),
            DriveError::IsDir => write!(f, "é uma pasta"),
            DriveError::NotDir => write!(f, "não é uma pasta"),
            DriveError::Exists => write!(f, "já existe"),
            DriveError::NotEmpty => write!(f, "pasta não vazia"),
            DriveError::NotPermitted => write!(f, "operação não permitida"),
            DriveError::InvalidPath => write!(f, "caminho inválido"),
            DriveError::Remote(e) => write!(f, "servidor: {e}"),
            DriveError::Io(e) => write!(f, "disco local: {e}"),
        }
    }
}

impl std::error::Error for DriveError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    /// Relativo à raiz da usuária; raiz é `""`.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_ms: i64,
    pub pinned: bool,
    /// Conteúdo presente no cache local (fixada: sempre após refresh).
    pub cached: bool,
}

#[derive(Debug, Clone)]
pub struct DriveConfig {
    pub cache_dir: PathBuf,
    pub device_id: String,
    /// Idade máxima do manifesto antes de buscar outro na navegação.
    pub refresh_ttl_ms: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Snapshot {
    pinned: Vec<String>,
    files: Vec<RemoteFile>,
    /// Pastas criadas localmente (no servidor pasta é implícita:
    /// existe quando o primeiro arquivo dentro dela sobe).
    local_dirs: Vec<String>,
}

struct State {
    snapshot: Snapshot,
    queue: OfflineQueue,
    last_refresh_ms: i64,
}

pub struct DriveCore<R: Remote> {
    remote: R,
    config: DriveConfig,
    state: Mutex<State>,
}

fn parent_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[..i],
        None => "",
    }
}

fn name_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

/// Normaliza caminho da montagem: `""`/`"/"` é a raiz.
fn normalize(path: &str) -> Result<String, DriveError> {
    let clean = path.trim_matches('/');
    if clean.is_empty() {
        return Ok(String::new());
    }
    normalize_rel_path(clean).ok_or(DriveError::InvalidPath)
}

impl<R: Remote> DriveCore<R> {
    pub fn open(remote: R, config: DriveConfig) -> Result<Self, DriveError> {
        std::fs::create_dir_all(config.cache_dir.join("files"))
            .map_err(|e| DriveError::Io(e.to_string()))?;
        let snapshot = std::fs::read(config.cache_dir.join("snapshot.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let queue = OfflineQueue::load(&config.cache_dir.join("queue.json"))
            .map_err(|e| DriveError::Io(e.to_string()))?;
        Ok(Self {
            remote,
            config,
            state: Mutex::new(State {
                snapshot,
                queue,
                last_refresh_ms: 0,
            }),
        })
    }

    pub fn remote(&self) -> &R {
        &self.remote
    }

    pub fn pending_count(&self) -> usize {
        self.state.lock().unwrap().queue.pending().len()
    }

    fn cache_path(&self, rel: &str) -> PathBuf {
        let mut p = self.config.cache_dir.join("files");
        for part in rel.split('/') {
            p.push(part);
        }
        p
    }

    fn save_locked(&self, state: &State) {
        let _ = state.queue.save(&self.config.cache_dir.join("queue.json"));
        if let Ok(bytes) = serde_json::to_vec_pretty(&state.snapshot) {
            let tmp = self.config.cache_dir.join("snapshot.json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, self.config.cache_dir.join("snapshot.json"));
            }
        }
    }

    /// Pastas visíveis: implícitas nos arquivos, fixadas e locais.
    fn dirs_locked(state: &State) -> BTreeSet<String> {
        let mut dirs = BTreeSet::new();
        let mut add_with_parents = |path: &str, include_self: bool| {
            let mut cur = if include_self {
                path.to_string()
            } else {
                parent_of(path).to_string()
            };
            while !cur.is_empty() {
                let parent = parent_of(&cur).to_string();
                dirs.insert(cur);
                cur = parent;
            }
        };
        for f in &state.snapshot.files {
            add_with_parents(&f.path, false);
        }
        for d in &state.snapshot.local_dirs {
            add_with_parents(d, true);
        }
        for p in &state.snapshot.pinned {
            add_with_parents(p, true);
        }
        for c in state.queue.pending() {
            if c.op == PendingOp::Upsert {
                add_with_parents(&c.path, false);
            }
        }
        dirs
    }

    fn pending_delete_locked(state: &State, path: &str) -> bool {
        state
            .queue
            .pending()
            .iter()
            .any(|c| c.path == path && c.op == PendingOp::Delete)
    }

    fn file_entry_locked<'a>(state: &'a State, path: &str) -> Option<&'a RemoteFile> {
        if Self::pending_delete_locked(state, path) {
            return None;
        }
        state.snapshot.files.iter().find(|f| f.path == path)
    }

    fn is_file_locked(&self, state: &State, path: &str) -> bool {
        if Self::file_entry_locked(state, path).is_some() {
            return true;
        }
        // Nasceu offline: está na fila e no cache, ainda não no manifesto.
        state
            .queue
            .pending()
            .iter()
            .any(|c| c.path == path && c.op == PendingOp::Upsert)
            && self.cache_path(path).is_file()
    }

    fn node_locked(&self, state: &State, path: &str) -> Result<Node, DriveError> {
        if path.is_empty() {
            return Ok(Node {
                name: String::new(),
                path: String::new(),
                is_dir: true,
                size: 0,
                mtime_ms: 0,
                pinned: false,
                cached: true,
            });
        }
        if self.is_file_locked(state, path) {
            let entry = Self::file_entry_locked(state, path);
            let cache = self.cache_path(path);
            let cached = cache.is_file();
            let size = if cached {
                std::fs::metadata(&cache).map(|m| m.len()).unwrap_or(0)
            } else {
                entry.map(|e| e.size.max(0) as u64).unwrap_or(0)
            };
            return Ok(Node {
                name: name_of(path).to_string(),
                path: path.to_string(),
                is_dir: false,
                size,
                mtime_ms: entry.map(|e| e.mtime).unwrap_or(0),
                pinned: is_pinned(path, &state.snapshot.pinned),
                cached,
            });
        }
        if Self::dirs_locked(state).contains(path) {
            return Ok(Node {
                name: name_of(path).to_string(),
                path: path.to_string(),
                is_dir: true,
                size: 0,
                mtime_ms: 0,
                pinned: is_pinned(path, &state.snapshot.pinned),
                cached: true,
            });
        }
        Err(DriveError::NotFound)
    }

    pub fn stat(&self, path: &str) -> Result<Node, DriveError> {
        let path = normalize(path)?;
        self.refresh(false);
        let state = self.state.lock().unwrap();
        self.node_locked(&state, &path)
    }

    pub fn list(&self, dir: &str) -> Result<Vec<Node>, DriveError> {
        let dir = normalize(dir)?;
        self.refresh(false);
        let state = self.state.lock().unwrap();
        let node = self.node_locked(&state, &dir)?;
        if !node.is_dir {
            return Err(DriveError::NotDir);
        }
        let mut children: BTreeSet<String> = BTreeSet::new();
        for f in &state.snapshot.files {
            if parent_of(&f.path) == dir && !Self::pending_delete_locked(&state, &f.path) {
                children.insert(f.path.clone());
            }
        }
        for c in state.queue.pending() {
            if c.op == PendingOp::Upsert
                && parent_of(&c.path) == dir
                && self.cache_path(&c.path).is_file()
            {
                children.insert(c.path.clone());
            }
        }
        for d in Self::dirs_locked(&state) {
            if parent_of(&d) == dir {
                children.insert(d);
            }
        }
        children
            .iter()
            .map(|p| self.node_locked(&state, p))
            .collect()
    }

    /// Busca manifesto, aplica tombstones, baixa integral o fixado e
    /// tenta esvaziar a fila. Sem rede: mantém snapshot e segue.
    pub fn refresh(&self, force: bool) {
        let mut state = self.state.lock().unwrap();
        if !force && now_ms() - state.last_refresh_ms < self.config.refresh_ttl_ms {
            return;
        }
        state.last_refresh_ms = now_ms();
        let Ok(manifest) = self.remote.manifest() else {
            return; // offline: árvore do snapshot, fila intacta
        };
        state.snapshot.pinned = manifest.pinned;
        state.snapshot.files = manifest.files;
        if !manifest.tombstones.is_empty() {
            for path in &manifest.tombstones {
                let _ = std::fs::remove_file(self.cache_path(path));
                state.queue.remove(path);
                state.snapshot.files.retain(|f| &f.path != path);
            }
            let _ = self.remote.ack_tombstones(&manifest.tombstones);
        }
        // Cache integral por pasta fixada, sem passar por cima de
        // edição local pendente.
        let pinned_files: Vec<RemoteFile> = state
            .snapshot
            .files
            .iter()
            .filter(|f| f.pinned)
            .cloned()
            .collect();
        for file in pinned_files {
            let has_pending = state.queue.pending().iter().any(|c| c.path == file.path);
            if has_pending {
                continue;
            }
            let cache = self.cache_path(&file.path);
            let fresh = std::fs::read(&cache)
                .map(|b| sha256_hex(&b) == file.sha256)
                .unwrap_or(false);
            if !fresh {
                if let Ok(bytes) = self.remote.download(&file.path) {
                    let _ = self.write_cache(&file.path, &bytes);
                }
            }
        }
        self.flush_locked(&mut state);
        self.save_locked(&state);
    }

    fn write_cache(&self, rel: &str, bytes: &[u8]) -> Result<(), DriveError> {
        let cache = self.cache_path(rel);
        if let Some(parent) = cache.parent() {
            std::fs::create_dir_all(parent).map_err(|e| DriveError::Io(e.to_string()))?;
        }
        let tmp = cache.with_extension("mocambo-tmp");
        std::fs::write(&tmp, bytes).map_err(|e| DriveError::Io(e.to_string()))?;
        std::fs::rename(&tmp, &cache).map_err(|e| DriveError::Io(e.to_string()))
    }

    /// Garante conteúdo local: cache ou download sob demanda.
    fn ensure_cached_locked(&self, state: &State, path: &str) -> Result<PathBuf, DriveError> {
        let cache = self.cache_path(path);
        if cache.is_file() {
            return Ok(cache);
        }
        if !self.is_file_locked(state, path) {
            return Err(DriveError::NotFound);
        }
        match self.remote.download(path) {
            Ok(bytes) => {
                self.write_cache(path, &bytes)?;
                Ok(cache)
            }
            Err(_) => Err(DriveError::NotCached),
        }
    }

    pub fn read(&self, path: &str, offset: u64, size: usize) -> Result<Vec<u8>, DriveError> {
        let path = normalize(path)?;
        if path.is_empty() {
            return Err(DriveError::IsDir);
        }
        self.refresh(false);
        let state = self.state.lock().unwrap();
        let node = self.node_locked(&state, &path)?;
        if node.is_dir {
            return Err(DriveError::IsDir);
        }
        let cache = self.ensure_cached_locked(&state, &path)?;
        let mut file = std::fs::File::open(&cache).map_err(|e| DriveError::Io(e.to_string()))?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| DriveError::Io(e.to_string()))?;
        let mut buf = vec![0u8; size];
        let mut read = 0;
        while read < size {
            match file.read(&mut buf[read..]) {
                Ok(0) => break,
                Ok(n) => read += n,
                Err(e) => return Err(DriveError::Io(e.to_string())),
            }
        }
        buf.truncate(read);
        Ok(buf)
    }

    fn enqueue_upsert_locked(&self, state: &mut State, path: &str) {
        let base = Self::file_entry_locked(state, path).map(|e| e.sha256.clone());
        state.queue.enqueue(PendingChange {
            op: PendingOp::Upsert,
            path: path.to_string(),
            base_sha256: base,
            declared_mtime: now_ms(),
            queued_at: now_ms(),
        });
        self.save_locked(state);
    }

    fn require_parent_locked(&self, state: &State, path: &str) -> Result<(), DriveError> {
        let parent = parent_of(path);
        if parent.is_empty() || Self::dirs_locked(state).contains(parent) {
            Ok(())
        } else {
            Err(DriveError::NotFound)
        }
    }

    pub fn create(&self, path: &str) -> Result<(), DriveError> {
        let path = normalize(path)?;
        if path.is_empty() {
            return Err(DriveError::InvalidPath);
        }
        let mut state = self.state.lock().unwrap();
        if self.node_locked(&state, &path).is_ok() {
            return Err(DriveError::Exists);
        }
        self.require_parent_locked(&state, &path)?;
        self.write_cache(&path, &[])?;
        self.enqueue_upsert_locked(&mut state, &path);
        Ok(())
    }

    pub fn write(&self, path: &str, offset: u64, data: &[u8]) -> Result<usize, DriveError> {
        let path = normalize(path)?;
        if path.is_empty() {
            return Err(DriveError::IsDir);
        }
        let mut state = self.state.lock().unwrap();
        match self.node_locked(&state, &path) {
            Ok(node) if node.is_dir => return Err(DriveError::IsDir),
            Ok(_) => {
                self.ensure_cached_locked(&state, &path)?;
            }
            Err(DriveError::NotFound) => {
                self.require_parent_locked(&state, &path)?;
                self.write_cache(&path, &[])?;
            }
            Err(e) => return Err(e),
        }
        let cache = self.cache_path(&path);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&cache)
            .map_err(|e| DriveError::Io(e.to_string()))?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| DriveError::Io(e.to_string()))?;
        file.write_all(data)
            .map_err(|e| DriveError::Io(e.to_string()))?;
        file.sync_all().ok();
        self.enqueue_upsert_locked(&mut state, &path);
        Ok(data.len())
    }

    pub fn truncate(&self, path: &str, size: u64) -> Result<(), DriveError> {
        let path = normalize(path)?;
        let mut state = self.state.lock().unwrap();
        let node = self.node_locked(&state, &path)?;
        if node.is_dir {
            return Err(DriveError::IsDir);
        }
        let cache = self.ensure_cached_locked(&state, &path)?;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&cache)
            .map_err(|e| DriveError::Io(e.to_string()))?;
        file.set_len(size)
            .map_err(|e| DriveError::Io(e.to_string()))?;
        self.enqueue_upsert_locked(&mut state, &path);
        Ok(())
    }

    pub fn mkdir(&self, path: &str) -> Result<(), DriveError> {
        let path = normalize(path)?;
        if path.is_empty() {
            return Err(DriveError::Exists);
        }
        let mut state = self.state.lock().unwrap();
        if self.node_locked(&state, &path).is_ok() {
            return Err(DriveError::Exists);
        }
        self.require_parent_locked(&state, &path)?;
        state.snapshot.local_dirs.push(path);
        self.save_locked(&state);
        Ok(())
    }

    /// Apagar na montagem é apagar em todos os dispositivos (#67):
    /// a montagem é o depósito, não uma cópia. Nasceu offline e
    /// nunca subiu: criar+apagar cancela na fila.
    pub fn unlink(&self, path: &str) -> Result<(), DriveError> {
        let path = normalize(path)?;
        let mut state = self.state.lock().unwrap();
        let node = self.node_locked(&state, &path)?;
        if node.is_dir {
            return Err(DriveError::IsDir);
        }
        let base = Self::file_entry_locked(&state, &path).map(|e| e.sha256.clone());
        let _ = std::fs::remove_file(self.cache_path(&path));
        state.snapshot.files.retain(|f| f.path != path);
        state.queue.enqueue(PendingChange {
            op: PendingOp::Delete,
            path: path.clone(),
            base_sha256: base,
            declared_mtime: now_ms(),
            queued_at: now_ms(),
        });
        self.flush_locked(&mut state);
        self.save_locked(&state);
        Ok(())
    }

    pub fn rmdir(&self, path: &str) -> Result<(), DriveError> {
        let path = normalize(path)?;
        if path.is_empty() {
            return Err(DriveError::NotPermitted);
        }
        let mut state = self.state.lock().unwrap();
        let node = self.node_locked(&state, &path)?;
        if !node.is_dir {
            return Err(DriveError::NotDir);
        }
        let prefix = format!("{path}/");
        let has_children = state
            .snapshot
            .files
            .iter()
            .any(|f| f.path.starts_with(&prefix))
            || state
                .snapshot
                .local_dirs
                .iter()
                .any(|d| d.starts_with(&prefix));
        if has_children {
            return Err(DriveError::NotEmpty);
        }
        if !state.snapshot.local_dirs.contains(&path) {
            // Pasta implícita do servidor (ex.: fixada vazia): não há
            // entidade para apagar; some quando o conteúdo sai.
            return Err(DriveError::NotPermitted);
        }
        state.snapshot.local_dirs.retain(|d| d != &path);
        self.save_locked(&state);
        Ok(())
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<(), DriveError> {
        let from = normalize(from)?;
        let to = normalize(to)?;
        if from.is_empty() || to.is_empty() {
            return Err(DriveError::InvalidPath);
        }
        if from == to {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap();
        let node = self.node_locked(&state, &from)?;
        self.require_parent_locked(&state, &to)?;
        if node.is_dir {
            if to.starts_with(&format!("{from}/")) {
                return Err(DriveError::InvalidPath);
            }
            if self.node_locked(&state, &to).is_ok() {
                return Err(DriveError::Exists);
            }
            let prefix = format!("{from}/");
            let files: Vec<String> = state
                .snapshot
                .files
                .iter()
                .map(|f| f.path.clone())
                .filter(|p| p.starts_with(&prefix))
                .collect();
            for old in files {
                let new = format!("{to}/{}", &old[prefix.len()..]);
                self.rename_file_locked(&mut state, &old, &new)?;
            }
            for dir in state.snapshot.local_dirs.iter_mut() {
                if *dir == from {
                    *dir = to.clone();
                } else if let Some(rest) = dir.strip_prefix(&prefix) {
                    *dir = format!("{to}/{rest}");
                }
            }
            // Fila pendente dentro da pasta acompanha o novo caminho.
            let pending: Vec<PendingChange> = state.queue.pending().to_vec();
            for change in pending {
                if let Some(rest) = change.path.strip_prefix(&prefix) {
                    let new_path = format!("{to}/{rest}");
                    state.queue.remove(&change.path);
                    state.queue.enqueue(PendingChange {
                        path: new_path,
                        ..change
                    });
                }
            }
        } else {
            self.rename_file_locked(&mut state, &from, &to)?;
        }
        self.flush_locked(&mut state);
        self.save_locked(&state);
        Ok(())
    }

    fn rename_file_locked(
        &self,
        state: &mut State,
        from: &str,
        to: &str,
    ) -> Result<(), DriveError> {
        // Destino existente é sobrescrito (padrão de editor:
        // grava temporário e renomeia por cima).
        let target_base = Self::file_entry_locked(state, to).map(|e| e.sha256.clone());
        if let Ok(target) = self.node_locked(state, to) {
            if target.is_dir {
                return Err(DriveError::IsDir);
            }
        }
        self.ensure_cached_locked(state, from)?;
        let from_cache = self.cache_path(from);
        let to_cache = self.cache_path(to);
        if let Some(parent) = to_cache.parent() {
            std::fs::create_dir_all(parent).map_err(|e| DriveError::Io(e.to_string()))?;
        }
        std::fs::rename(&from_cache, &to_cache).map_err(|e| DriveError::Io(e.to_string()))?;
        let from_base = Self::file_entry_locked(state, from).map(|e| e.sha256.clone());
        state
            .snapshot
            .files
            .retain(|f| f.path != from && f.path != to);
        // Pendência do caminho antigo morre com ele; o conteúdo sobe
        // pelo caminho novo.
        state.queue.remove(from);
        state.queue.enqueue(PendingChange {
            op: PendingOp::Upsert,
            path: to.to_string(),
            base_sha256: target_base,
            declared_mtime: now_ms(),
            queued_at: now_ms(),
        });
        if from_base.is_some() {
            state.queue.enqueue(PendingChange {
                op: PendingOp::Delete,
                path: from.to_string(),
                base_sha256: from_base,
                declared_mtime: now_ms(),
                queued_at: now_ms(),
            });
        }
        Ok(())
    }

    /// Tenta esvaziar a fila offline agora. Sem rede, mantém tudo.
    pub fn flush(&self) {
        let mut state = self.state.lock().unwrap();
        self.flush_locked(&mut state);
        self.save_locked(&state);
    }

    fn flush_locked(&self, state: &mut State) {
        for change in state.queue.pending().to_vec() {
            match change.op {
                PendingOp::Upsert => {
                    let Ok(bytes) = std::fs::read(self.cache_path(&change.path)) else {
                        state.queue.remove(&change.path);
                        continue;
                    };
                    match self.remote.upload(
                        &change.path,
                        &bytes,
                        change.base_sha256.as_deref(),
                        change.declared_mtime,
                    ) {
                        Ok(UploadOutcome::Stored { sha256 }) => {
                            state.queue.remove(&change.path);
                            self.upsert_snapshot_locked(
                                state,
                                &change.path,
                                sha256,
                                bytes.len() as i64,
                                change.declared_mtime,
                            );
                        }
                        Ok(UploadOutcome::Lost { sha256 }) => {
                            // Vencedora volta para o cache; perdedora
                            // fica só no servidor (#60).
                            state.queue.remove(&change.path);
                            if let Ok(winner) = self.remote.download(&change.path) {
                                let _ = self.write_cache(&change.path, &winner);
                                self.upsert_snapshot_locked(
                                    state,
                                    &change.path,
                                    sha256,
                                    winner.len() as i64,
                                    change.declared_mtime,
                                );
                            }
                        }
                        Ok(UploadOutcome::Tombstoned) => {
                            state.queue.remove(&change.path);
                            let _ = std::fs::remove_file(self.cache_path(&change.path));
                            state.snapshot.files.retain(|f| f.path != change.path);
                        }
                        Err(_) => break, // offline: resto espera
                    }
                }
                PendingOp::Delete => match self.remote.delete_everywhere(&change.path) {
                    Ok(()) => {
                        state.queue.remove(&change.path);
                        state.snapshot.files.retain(|f| f.path != change.path);
                    }
                    Err(_) => break,
                },
            }
        }
    }

    fn upsert_snapshot_locked(
        &self,
        state: &mut State,
        path: &str,
        sha256: String,
        size: i64,
        mtime: i64,
    ) {
        let pinned = is_pinned(path, &state.snapshot.pinned);
        if let Some(entry) = state.snapshot.files.iter_mut().find(|f| f.path == path) {
            entry.sha256 = sha256;
            entry.size = size;
            entry.mtime = mtime;
            entry.pinned = pinned;
        } else {
            state.snapshot.files.push(RemoteFile {
                path: path.to_string(),
                sha256,
                size,
                mtime,
                pinned,
                favorite: false,
            });
        }
    }
}

/// Cliente HTTP síncrono sobre as rotas reais do servidor.
/// Autenticação: token de serviço `rw` (#49/#51) em Bearer; token
/// vazio só serve para servidor local sem `require_auth` (testes).
/// Não chamar de dentro de runtime async: usa `block_on` próprio.
pub struct HttpRemote {
    base_url: String,
    token: String,
    device_id: String,
    runtime: Option<tokio::runtime::Runtime>,
    client: reqwest::Client,
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            let mut out = String::new();
            for byte in segment.bytes() {
                match byte {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                        out.push(byte as char)
                    }
                    _ => out.push_str(&format!("%{byte:02X}")),
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

impl HttpRemote {
    pub fn new(base_url: &str, token: &str, device_id: &str) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.to_string(),
            device_id: device_id.to_string(),
            runtime: Some(runtime),
            client,
        })
    }

    fn request(&self, method: reqwest::Method, url: String) -> reqwest::RequestBuilder {
        let req = self.client.request(method, url);
        if self.token.is_empty() {
            req
        } else {
            req.bearer_auth(&self.token)
        }
    }
}

impl Drop for HttpRemote {
    fn drop(&mut self) {
        // Runtime não pode ser derrubado bloqueando em contexto
        // async (ex.: cliente criado num teste/serviço async).
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl Remote for HttpRemote {
    fn manifest(&self) -> Result<RemoteManifest, String> {
        let url = format!(
            "{}/api/sync/manifest?device_id={}",
            self.base_url,
            encode_path(&self.device_id)
        );
        self.runtime.as_ref().unwrap().block_on(async {
            let res = self
                .request(reqwest::Method::GET, url)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !res.status().is_success() {
                return Err(format!("manifesto: HTTP {}", res.status()));
            }
            let value: serde_json::Value = res.json().await.map_err(|e| e.to_string())?;
            let pinned = value["pinned"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let files = value["files"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|f| {
                            Some(RemoteFile {
                                path: f["path"].as_str()?.to_string(),
                                sha256: f["sha256"].as_str()?.to_string(),
                                size: f["size"].as_i64().unwrap_or(0),
                                mtime: f["mtime"].as_i64().unwrap_or(0),
                                pinned: f["pinned"].as_bool().unwrap_or(false),
                                favorite: f["favorite"].as_bool().unwrap_or(false),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let tombstones = value["tombstones"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t["path"].as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            Ok(RemoteManifest {
                pinned,
                files,
                tombstones,
            })
        })
    }

    fn download(&self, path: &str) -> Result<Vec<u8>, String> {
        let url = format!("{}/dav/{}", self.base_url, encode_path(path));
        self.runtime.as_ref().unwrap().block_on(async {
            let res = self
                .request(reqwest::Method::GET, url)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !res.status().is_success() {
                return Err(format!("download {path}: HTTP {}", res.status()));
            }
            res.bytes()
                .await
                .map(|b| b.to_vec())
                .map_err(|e| e.to_string())
        })
    }

    fn upload(
        &self,
        path: &str,
        bytes: &[u8],
        base_sha256: Option<&str>,
        declared_mtime: i64,
    ) -> Result<UploadOutcome, String> {
        let url = format!("{}/api/sync/files/{}", self.base_url, encode_path(path));
        let body = bytes.to_vec();
        let base = base_sha256.map(String::from);
        self.runtime.as_ref().unwrap().block_on(async {
            let mut req = self
                .request(reqwest::Method::PUT, url)
                .header("x-mocambo-declared-mtime", declared_mtime.to_string())
                .header("x-mocambo-device-id", &self.device_id)
                .body(body);
            if let Some(base) = &base {
                req = req.header("x-mocambo-base-sha256", base);
            }
            let res = req.send().await.map_err(|e| e.to_string())?;
            let status = res.status();
            let value: serde_json::Value = res.json().await.unwrap_or(serde_json::Value::Null);
            let sha256 = value["sha256"].as_str().unwrap_or_default().to_string();
            match status.as_u16() {
                200 => Ok(UploadOutcome::Stored { sha256 }),
                409 => Ok(UploadOutcome::Lost { sha256 }),
                410 => Ok(UploadOutcome::Tombstoned),
                _ => Err(format!("upload {path}: HTTP {status}")),
            }
        })
    }

    fn delete_everywhere(&self, path: &str) -> Result<(), String> {
        // Confirmação de escopo do #67: apagar na montagem é apagar
        // em todos, e o cliente declara isso explicitamente.
        let url = format!(
            "{}/api/sync/files/{}?confirm=all&device_id={}",
            self.base_url,
            encode_path(path),
            encode_path(&self.device_id)
        );
        self.runtime.as_ref().unwrap().block_on(async {
            let res = self
                .request(reqwest::Method::DELETE, url)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if res.status().is_success() {
                Ok(())
            } else {
                Err(format!("delete {path}: HTTP {}", res.status()))
            }
        })
    }

    fn ack_tombstones(&self, paths: &[String]) -> Result<(), String> {
        let url = format!("{}/api/sync/tombstones/ack", self.base_url);
        let payload = serde_json::json!({
            "device_id": self.device_id,
            "paths": paths,
        });
        self.runtime.as_ref().unwrap().block_on(async {
            let res = self
                .request(reqwest::Method::POST, url)
                .json(&payload)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if res.status().is_success() {
                Ok(())
            } else {
                Err(format!("ack tombstones: HTTP {}", res.status()))
            }
        })
    }
}
