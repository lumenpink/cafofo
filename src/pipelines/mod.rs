use crate::config::Config;
use crate::db::{Database, PipelineJobRecord};
use crate::indexer::{IndexTask, IndexerHandle};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;
use tokio_util::io::ReaderStream;
use tracing::{error, info, warn};

const RESERVED_SUBDIRS: [&str; 4] = ["saida", "processados", "erro", "acervo"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineMode {
    IngestRef,
    Transform,
    /// #64: gatilho por silêncio — pasta recursiva, um disparo após
    /// `debounce_secs` sem alteração gravada no servidor.
    Debounce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnSuccessPolicy {
    #[default]
    Archive,
    Delete,
}

fn default_archive_subdir() -> String {
    "acervo".to_string()
}

fn default_true() -> bool {
    true
}

fn default_max_attempts() -> u32 {
    5
}

/// #64: 15 minutos de silêncio, decisão da Lumen (ADR-006).
fn default_debounce_secs() -> u64 {
    900
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineRule {
    pub id: String,
    pub folder: String,
    pub mode: PipelineMode,
    /// Webhook. Obrigatório em `ingest_ref`/`transform`; em `debounce`
    /// é opcional se houver `command` (validado no disparo).
    #[serde(default)]
    pub endpoint: String,
    /// #64 (`debounce`): argv executado sem shell ao fim do silêncio.
    #[serde(default)]
    pub command: Option<Vec<String>>,
    /// #64 (`debounce`): segundos de silêncio antes do disparo.
    #[serde(default = "default_debounce_secs")]
    pub debounce_secs: u64,
    pub preset: Option<String>,
    pub auth_token: Option<String>,
    pub auth_token_env: Option<String>,
    #[serde(default = "default_archive_subdir")]
    pub archive_subdir: String,
    #[serde(default)]
    pub on_success: OnSuccessPolicy,
    #[serde(default = "default_true")]
    pub auto_create: bool,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
}

impl PipelineRule {
    pub fn normalized_folder(&self) -> String {
        self.folder.trim_matches('/').to_string()
    }

    pub fn resolve_auth_token(&self) -> Option<String> {
        if let Some(tok) = &self.auth_token {
            let t = tok.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
        if let Some(env_name) = &self.auth_token_env {
            if let Ok(val) = std::env::var(env_name.trim()) {
                let t = val.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelinesConfig {
    #[serde(default)]
    pub pipelines: Vec<PipelineRule>,
}

impl PipelinesConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let mut cfg: Self = toml::from_str(raw)?;
        for rule in &mut cfg.pipelines {
            rule.folder = rule.normalized_folder();
            let sub = rule.archive_subdir.trim_matches('/').to_string();
            rule.archive_subdir = if sub.is_empty() {
                default_archive_subdir()
            } else {
                sub
            };
        }
        Ok(cfg)
    }

    pub fn from_file(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let content = std::fs::read_to_string(path)?;
        Ok(Self::from_toml_str(&content)?)
    }

    pub fn find_by_id(&self, id: &str) -> Option<&PipelineRule> {
        self.pipelines.iter().find(|r| r.id == id)
    }

    /// Retorna `(rule, user_id, file_name)` se `canonical_path` for filho direto da caixa de entrada.
    pub fn match_rule_for_canonical_path(
        &self,
        canonical_path: &str,
    ) -> Option<(&PipelineRule, String, String)> {
        let (user_id, rule, file_name) = self.match_inbox_entry(canonical_path)?;
        if is_ignored_filename(&file_name) {
            return None;
        }
        Some((rule, user_id, file_name))
    }

    /// Indica se `canonical_path` está na caixa de entrada direta de alguma regra (inclui lixo de SO).
    pub fn is_pipeline_inbox_path(&self, canonical_path: &str) -> bool {
        self.match_inbox_entry(canonical_path).is_some()
    }

    /// #64: regras `debounce` cuja pasta contém `canonical_path`
    /// (recursivo, incluindo a própria pasta). Lixo de SO/temporários
    /// e segmentos `.git` não disparam — o versionamento da base não
    /// pode reagendar a si mesmo.
    pub fn match_debounce_rules(&self, canonical_path: &str) -> Vec<(&PipelineRule, String)> {
        let clean = canonical_path.trim_matches('/');
        let Some(after_users) = clean.strip_prefix("users/") else {
            return Vec::new();
        };
        let Some((user_id, rel)) = after_users.split_once('/') else {
            return Vec::new();
        };
        if rel.split('/').any(|seg| seg == ".git") {
            return Vec::new();
        }
        let file_name = rel.rsplit('/').next().unwrap_or(rel);
        if is_ignored_filename(file_name) {
            return Vec::new();
        }
        self.pipelines
            .iter()
            .filter(|rule| rule.mode == PipelineMode::Debounce)
            .filter(|rule| {
                let folder = rule.normalized_folder();
                !folder.is_empty() && (rel == folder || rel.starts_with(&format!("{folder}/")))
            })
            .map(|rule| (rule, user_id.to_string()))
            .collect()
    }

    fn match_inbox_entry(&self, canonical_path: &str) -> Option<(String, &PipelineRule, String)> {
        let clean = canonical_path.trim_matches('/');
        let after_users = clean.strip_prefix("users/")?;
        let (user_id, rel) = after_users.split_once('/')?;

        for rule in &self.pipelines {
            if rule.mode == PipelineMode::Debounce {
                continue;
            }
            let folder = rule.normalized_folder();
            if folder.is_empty() {
                continue;
            }
            let prefix = format!("{folder}/");
            if let Some(file_name) = rel.strip_prefix(&prefix) {
                if !file_name.is_empty() && !file_name.contains('/') {
                    return Some((user_id.to_string(), rule, file_name.to_string()));
                }
            }
        }
        None
    }

    /// Protege pastas-raiz configuradas e seus diretórios ancestrais contra DELETE/MOVE no WebDAV.
    pub fn is_protected_dav_path(&self, user_rel_path: &str) -> bool {
        let rel = user_rel_path.trim_matches('/');
        if rel.is_empty() {
            return false;
        }
        for rule in &self.pipelines {
            // #64: pasta de debounce é a base da usuária, reorganizar
            // (DELETE/MOVE) é permitido e só reagenda o gatilho.
            if rule.mode == PipelineMode::Debounce {
                continue;
            }
            let folder = rule.normalized_folder();
            if folder.is_empty() {
                continue;
            }
            if folder == rel || folder.starts_with(&format!("{rel}/")) {
                return true;
            }
        }
        false
    }

    pub fn ensure_user_pipeline_dirs(&self, user_root: &Path) -> std::io::Result<()> {
        for rule in &self.pipelines {
            if !rule.auto_create {
                continue;
            }
            let folder = rule.normalized_folder();
            if folder.is_empty() {
                continue;
            }
            let base = user_root.join(&folder);
            if rule.mode == PipelineMode::Debounce {
                // #64: só a pasta; sem saida/erro/acervo na base.
                std::fs::create_dir_all(&base)?;
                continue;
            }
            std::fs::create_dir_all(base.join("erro"))?;
            match rule.mode {
                PipelineMode::IngestRef => {
                    std::fs::create_dir_all(base.join(&rule.archive_subdir))?;
                }
                PipelineMode::Transform => {
                    std::fs::create_dir_all(base.join("saida"))?;
                    std::fs::create_dir_all(base.join("processados"))?;
                }
                PipelineMode::Debounce => unreachable!("tratado acima"),
            }
        }
        Ok(())
    }
}

/// #64: registra uma alteração gravada no servidor. Para cada regra
/// `debounce` cuja pasta contém o caminho, agenda/reagenda o job
/// único da (regra, usuária) para `agora + debounce_secs` — o relógio
/// é a chegada no servidor, não o horário de edição declarado.
pub fn note_server_change(
    db: &Database,
    pipelines: &PipelinesConfig,
    canonical_path: &str,
    notify: Option<&Notify>,
) {
    let matches = pipelines.match_debounce_rules(canonical_path);
    if matches.is_empty() {
        return;
    }
    let clean = canonical_path.trim_matches('/');
    let file_name = clean.rsplit('/').next().unwrap_or(clean);
    let now_ms = now_epoch_ms();
    for (rule, user_id) in matches {
        let delay_ms = (rule.debounce_secs as i64).saturating_mul(1000);
        if let Err(e) = db.schedule_debounced_pipeline_job(
            &rule.id,
            &user_id,
            clean,
            file_name,
            rule.max_attempts as i64,
            delay_ms,
            now_ms,
        ) {
            error!(pipeline = %rule.id, error = %e, "Falha ao agendar gatilho debounce");
        }
    }
    if let Some(notify) = notify {
        notify.notify_one();
    }
}

pub fn is_ignored_filename(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.starts_with('.') || trimmed.starts_with("._") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "desktop.ini" | "thumbs.db")
        || RESERVED_SUBDIRS.contains(&lower.as_str())
    {
        return true;
    }
    lower.ends_with(".tmp")
        || lower.ends_with(".part")
        || lower.ends_with(".crdownload")
        || lower.ends_with('~')
}

pub fn non_colliding_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext_opt) = match file_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (file_name, None),
    };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    for idx in 1..=9999u32 {
        let name = match ext_opt {
            Some(ext) => format!("{stem}_{ts}_{idx}.{ext}"),
            None => format!("{stem}_{ts}_{idx}"),
        };
        let p = dir.join(name);
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}_{ts}_overflow"))
}

pub fn non_colliding_dir(dir: &Path, stem: &str) -> PathBuf {
    let safe_stem = if stem.is_empty() { "saida" } else { stem };
    let candidate = dir.join(safe_stem);
    if !candidate.exists() {
        return candidate;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    for idx in 1..=9999u32 {
        let p = dir.join(format!("{safe_stem}_{ts}_{idx}"));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{safe_stem}_{ts}_overflow"))
}

pub fn start_pipeline_worker(
    config: Config,
    db: Database,
    indexer: IndexerHandle,
    notify: Arc<Notify>,
) -> tokio::task::JoinHandle<()> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(600))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    tokio::spawn(async move {
        if config.pipelines.pipelines.is_empty() {
            return;
        }
        info!(
            "Worker de pipelines iniciado ({} regra(s))",
            config.pipelines.pipelines.len()
        );

        let poll_interval = Duration::from_millis(config.pipeline_retry_base_ms.clamp(20, 1000));
        loop {
            let now_ms = now_epoch_ms();
            match db.claim_next_pipeline_job(now_ms) {
                Ok(Some(job)) => {
                    process_job(&config, &db, &indexer, &client, &job).await;
                    continue;
                }
                Ok(None) => {}
                Err(e) => {
                    error!("Erro ao buscar job de pipeline no SQLite: {e}");
                }
            }

            tokio::select! {
                _ = notify.notified() => {}
                _ = tokio::time::sleep(poll_interval) => {}
            }
        }
    })
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

enum DispatchOutcome {
    Success,
    PermanentError(String),
    TransientError(String),
}

async fn process_job(
    config: &Config,
    db: &Database,
    indexer: &IndexerHandle,
    client: &reqwest::Client,
    job: &PipelineJobRecord,
) {
    let Some(rule) = config.pipelines.find_by_id(&job.pipeline_id) else {
        let _ = db.fail_pipeline_job(job.id, "regra de pipeline não encontrada");
        return;
    };

    let outcome = match rule.mode {
        PipelineMode::IngestRef => execute_ingest_ref(config, db, client, rule, job).await,
        PipelineMode::Transform => execute_transform(config, db, indexer, client, rule, job).await,
        PipelineMode::Debounce => execute_debounce(config, client, rule, job).await,
    };
    // #64: a pasta de debounce é a fonte da verdade; falha nunca
    // move/quarentena arquivo da base.
    let quarantine = rule.mode != PipelineMode::Debounce;

    match outcome {
        DispatchOutcome::Success => {
            let _ = db.complete_pipeline_job(job.id);
        }
        DispatchOutcome::PermanentError(reason) => {
            warn!(
                pipeline = %rule.id,
                job_id = job.id,
                error = %reason,
                "Falha definitiva no pipeline; movendo para quarentena"
            );
            if quarantine {
                quarantine_job_file(config, rule, job, &reason);
            }
            let _ = db.fail_pipeline_job(job.id, &reason);
        }
        DispatchOutcome::TransientError(reason) => {
            if job.attempts >= job.max_attempts {
                warn!(
                    pipeline = %rule.id,
                    job_id = job.id,
                    attempts = job.attempts,
                    error = %reason,
                    "Tentativas esgotadas no pipeline; movendo para quarentena"
                );
                if quarantine {
                    quarantine_job_file(config, rule, job, &reason);
                }
                let _ = db.fail_pipeline_job(job.id, &reason);
            } else {
                let shift = (job.attempts.saturating_sub(1)).min(6);
                let backoff_ms = config.pipeline_retry_base_ms.saturating_mul(1u64 << shift);
                let next_run = now_epoch_ms() + backoff_ms as i64;
                warn!(
                    pipeline = %rule.id,
                    job_id = job.id,
                    attempt = job.attempts,
                    backoff_ms,
                    error = %reason,
                    "Erro transitório no pipeline; reagendando retry"
                );
                let _ = db.retry_pipeline_job(job.id, next_run, &reason);
            }
        }
    }
}

/// #64: fim do silêncio. Executa o `command` (argv, sem shell) e/ou o
/// webhook configurados, nessa ordem; retry repete os dois, então o
/// montador (IndieInABox hoje, Trama depois) precisa ser idempotente.
/// Quem versiona/reconstrói é quem recebe — aqui é só o gatilho.
async fn execute_debounce(
    config: &Config,
    client: &reqwest::Client,
    rule: &PipelineRule,
    job: &PipelineJobRecord,
) -> DispatchOutcome {
    let has_command = rule
        .command
        .as_ref()
        .is_some_and(|argv| argv.first().is_some_and(|a| !a.trim().is_empty()));
    let has_endpoint = !rule.endpoint.trim().is_empty();
    if !has_command && !has_endpoint {
        return DispatchOutcome::PermanentError(
            "regra debounce sem endpoint nem command configurados".to_string(),
        );
    }

    if has_command {
        let argv = rule.command.as_ref().unwrap();
        let folder_phys = config.user_dir(&job.user_id).join(rule.normalized_folder());
        let mut cmd = tokio::process::Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .env("MOCAMBO_PIPELINE_ID", &rule.id)
            .env("MOCAMBO_USER_ID", &job.user_id)
            .env("MOCAMBO_FOLDER", rule.normalized_folder())
            .env("MOCAMBO_SOURCE_PATH", &job.source_path);
        if folder_phys.is_dir() {
            cmd.current_dir(&folder_phys);
        }
        match tokio::time::timeout(Duration::from_secs(600), cmd.output()).await {
            Ok(Ok(output)) if output.status.success() => {}
            Ok(Ok(output)) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let tail: String = stderr
                    .chars()
                    .rev()
                    .take(500)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                return DispatchOutcome::TransientError(format!(
                    "command saiu com {}: {}",
                    output.status,
                    tail.trim()
                ));
            }
            Ok(Err(e)) => {
                return DispatchOutcome::PermanentError(format!(
                    "command não executável ({}): {e}",
                    argv[0]
                ));
            }
            Err(_) => {
                return DispatchOutcome::TransientError("command excedeu 600s".to_string());
            }
        }
    }

    if has_endpoint {
        let mut req = client.post(rule.endpoint.trim()).json(&serde_json::json!({
            "event": "folder_quiet",
            "pipeline_id": rule.id,
            "user_id": job.user_id,
            "folder": rule.normalized_folder(),
            "source_path": job.source_path,
            "debounce_secs": rule.debounce_secs,
        }));
        if let Some(tok) = rule.resolve_auth_token() {
            req = req.bearer_auth(tok);
        }
        return send_and_classify_response(req).await;
    }

    DispatchOutcome::Success
}

async fn execute_ingest_ref(
    config: &Config,
    db: &Database,
    client: &reqwest::Client,
    rule: &PipelineRule,
    job: &PipelineJobRecord,
) -> DispatchOutcome {
    let mut current_canon = job.source_path.clone();
    let mut current_phys = config.resolve_physical_path(&current_canon);
    let archive_prefix = format!(
        "users/{}/{}/{}/",
        job.user_id,
        rule.normalized_folder(),
        rule.archive_subdir
    );

    // Move da caixa de entrada para <folder>/<archive_subdir>/ na primeira tentativa
    if !current_canon.starts_with(&archive_prefix) {
        if !current_phys.is_file() {
            return DispatchOutcome::PermanentError(format!(
                "arquivo de origem não encontrado em {}",
                current_canon
            ));
        }
        let archive_dir = config
            .user_dir(&job.user_id)
            .join(rule.normalized_folder())
            .join(&rule.archive_subdir);
        if let Err(e) = std::fs::create_dir_all(&archive_dir) {
            return DispatchOutcome::TransientError(format!("erro ao criar pasta de acervo: {e}"));
        }
        let dest_phys = non_colliding_path(&archive_dir, &job.file_name);
        if let Err(e) = move_file_cross_fs(&current_phys, &dest_phys) {
            return DispatchOutcome::TransientError(format!(
                "erro ao mover áudio para acervo: {e}"
            ));
        }
        let dest_name = dest_phys
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| job.file_name.clone());
        current_canon = format!("{}{}", archive_prefix, dest_name);
        current_phys = dest_phys;
        let _ = db.update_pipeline_job_source_path(job.id, &current_canon);
    }

    let (size, sha256) = match compute_size_and_sha256(&current_phys) {
        Ok(v) => v,
        Err(e) => {
            return DispatchOutcome::PermanentError(format!("erro ao ler arquivo arquivado: {e}"));
        }
    };
    let final_name = current_phys
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| job.file_name.clone());
    let mime = mime_guess::from_path(&current_phys)
        .first_or_octet_stream()
        .to_string();

    if let Err(e) = db.record_file(
        &job.user_id,
        &current_canon,
        &final_name,
        size,
        &sha256,
        &mime,
    ) {
        return DispatchOutcome::TransientError(format!(
            "erro ao registrar arquivo no SQLite: {e}"
        ));
    }

    let file_id = match db.get_file_by_storage_path(&current_canon) {
        Ok(Some(rec)) => rec.id,
        Ok(None) => {
            return DispatchOutcome::TransientError(
                "registro não encontrado após inserção no SQLite".to_string(),
            );
        }
        Err(e) => return DispatchOutcome::TransientError(e.to_string()),
    };

    let mut req = client.post(&rule.endpoint).json(&serde_json::json!({
        "user_id": job.user_id,
        "sha256": sha256,
        "file_id": file_id,
        "filename": final_name,
    }));
    if let Some(tok) = rule.resolve_auth_token() {
        req = req.bearer_auth(tok);
    }

    send_and_classify_response(req).await
}

async fn execute_transform(
    config: &Config,
    db: &Database,
    indexer: &IndexerHandle,
    client: &reqwest::Client,
    rule: &PipelineRule,
    job: &PipelineJobRecord,
) -> DispatchOutcome {
    let source_phys = config.resolve_physical_path(&job.source_path);
    if !source_phys.is_file() {
        return DispatchOutcome::PermanentError(format!(
            "arquivo de entrada ausente em {}",
            job.source_path
        ));
    }

    let file = match tokio::fs::File::open(&source_phys).await {
        Ok(f) => f,
        Err(e) => {
            return DispatchOutcome::TransientError(format!(
                "erro ao abrir entrada para envio: {e}"
            ))
        }
    };
    let stream = ReaderStream::new(file);
    let body = reqwest::Body::wrap_stream(stream);

    let preset = rule.preset.as_deref().unwrap_or(&rule.id);
    let mut url = match reqwest::Url::parse(&rule.endpoint) {
        Ok(u) => u,
        Err(e) => {
            return DispatchOutcome::PermanentError(format!("endpoint inválido: {e}"));
        }
    };
    url.query_pairs_mut()
        .append_pair("preset", preset)
        .append_pair("filename", &job.file_name);

    let mut req = client
        .post(url)
        .header("content-type", "application/octet-stream")
        .body(body);
    if let Some(tok) = rule.resolve_auth_token() {
        req = req.bearer_auth(tok);
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => return DispatchOutcome::TransientError(format!("erro de rede: {e}")),
    };

    let status = resp.status();
    if !status.is_success() {
        let err_body = resp.text().await.unwrap_or_default();
        let msg = format!("HTTP {}: {}", status.as_u16(), err_body.trim());
        if status.is_client_error() {
            return DispatchOutcome::PermanentError(msg);
        }
        return DispatchOutcome::TransientError(msg);
    }

    let output_mode = resp
        .headers()
        .get("x-output-mode")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("single")
        .trim()
        .to_ascii_lowercase();
    let header_filename = resp
        .headers()
        .get("x-output-filename")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let folder_root = config.user_dir(&job.user_id).join(rule.normalized_folder());
    let saida_dir = folder_root.join("saida");
    if let Err(e) = std::fs::create_dir_all(&saida_dir) {
        return DispatchOutcome::TransientError(format!("erro ao criar pasta saida/: {e}"));
    }

    let save_res = if output_mode == "tar" {
        save_tar_output(config, db, indexer, job, rule, &saida_dir, resp).await
    } else {
        let out_name = header_filename
            .as_deref()
            .and_then(|n| Path::new(n).file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("{}.out", job.file_name));
        save_single_output(db, indexer, job, rule, &saida_dir, &out_name, resp).await
    };

    if let Err(e) = save_res {
        return DispatchOutcome::TransientError(format!("erro ao salvar saída convertida: {e}"));
    }

    match rule.on_success {
        OnSuccessPolicy::Archive => {
            let proc_dir = folder_root.join("processados");
            let _ = std::fs::create_dir_all(&proc_dir);
            let dest = non_colliding_path(&proc_dir, &job.file_name);
            if let Err(e) = move_file_cross_fs(&source_phys, &dest) {
                warn!(job_id = job.id, error = %e, "Falha ao mover original para processados/");
            }
        }
        OnSuccessPolicy::Delete => {
            let _ = std::fs::remove_file(&source_phys);
        }
    }

    DispatchOutcome::Success
}

async fn save_single_output(
    db: &Database,
    indexer: &IndexerHandle,
    job: &PipelineJobRecord,
    rule: &PipelineRule,
    saida_dir: &Path,
    out_name: &str,
    resp: reqwest::Response,
) -> Result<(), String> {
    let tmp_path = saida_dir.join(format!(".{}.{}.tmp", job.id, out_name));
    stream_response_to_file(resp, &tmp_path).await?;

    let final_path = non_colliding_path(saida_dir, out_name);
    std::fs::rename(&tmp_path, &final_path).map_err(|e| e.to_string())?;

    let final_name = final_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| out_name.to_string());
    let canon_path = format!(
        "users/{}/{}/saida/{}",
        job.user_id,
        rule.normalized_folder(),
        final_name
    );
    register_and_index_output(
        db,
        indexer,
        &job.user_id,
        &final_path,
        &canon_path,
        &final_name,
    )
}

async fn save_tar_output(
    _config: &Config,
    db: &Database,
    indexer: &IndexerHandle,
    job: &PipelineJobRecord,
    rule: &PipelineRule,
    saida_dir: &Path,
    resp: reqwest::Response,
) -> Result<(), String> {
    let tmp_tar = saida_dir.join(format!(".{}.bundle.tar.tmp", job.id));
    stream_response_to_file(resp, &tmp_tar).await?;

    let stem = Path::new(&job.file_name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| job.file_name.clone());
    let bundle_dir = non_colliding_dir(saida_dir, &stem);
    std::fs::create_dir_all(&bundle_dir).map_err(|e| e.to_string())?;
    let bundle_dir_name = bundle_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or(stem);

    let file = std::fs::File::open(&tmp_tar).map_err(|e| e.to_string())?;
    let mut archive = tar::Archive::new(file);
    let entries = archive.entries().map_err(|e| e.to_string())?;

    let mut extracted = Vec::new();
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| e.to_string())?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let rel_path = entry.path().map_err(|e| e.to_string())?.into_owned();
        if !is_safe_relative_path(&rel_path) {
            let _ = std::fs::remove_file(&tmp_tar);
            return Err(format!("caminho inseguro dentro do tar: {:?}", rel_path));
        }
        let dest_path = bundle_dir.join(&rel_path);
        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut out_f = std::fs::File::create(&dest_path).map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut out_f).map_err(|e| e.to_string())?;

        let rel_str = rel_path.to_string_lossy().replace('\\', "/");
        let file_name = dest_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| rel_str.clone());
        let canon_path = format!(
            "users/{}/{}/saida/{}/{}",
            job.user_id,
            rule.normalized_folder(),
            bundle_dir_name,
            rel_str
        );
        extracted.push((dest_path, canon_path, file_name));
    }

    let _ = std::fs::remove_file(&tmp_tar);

    for (phys, canon, fname) in extracted {
        register_and_index_output(db, indexer, &job.user_id, &phys, &canon, &fname)?;
    }

    Ok(())
}

fn is_safe_relative_path(path: &Path) -> bool {
    let mut has_normal = false;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    has_normal
}

async fn stream_response_to_file(resp: reqwest::Response, dest: &Path) -> Result<(), String> {
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| e.to_string())?;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| e.to_string())?;
        file.write_all(&bytes).await.map_err(|e| e.to_string())?;
    }
    file.flush().await.map_err(|e| e.to_string())?;
    Ok(())
}

fn register_and_index_output(
    db: &Database,
    indexer: &IndexerHandle,
    user_id: &str,
    phys_path: &Path,
    canon_path: &str,
    file_name: &str,
) -> Result<(), String> {
    let (size, sha256) = compute_size_and_sha256(phys_path).map_err(|e| e.to_string())?;
    let mime = mime_guess::from_path(phys_path)
        .first_or_octet_stream()
        .to_string();
    db.record_file(user_id, canon_path, file_name, size, &sha256, &mime)
        .map_err(|e| e.to_string())?;
    indexer.enqueue(IndexTask {
        storage_path: canon_path.to_string(),
        rel_path: PathBuf::from(canon_path),
    });
    Ok(())
}

async fn send_and_classify_response(req: reqwest::RequestBuilder) -> DispatchOutcome {
    match req.send().await {
        Ok(resp) if resp.status().is_success() => DispatchOutcome::Success,
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let msg = format!("HTTP {}: {}", status.as_u16(), body.trim());
            if status.is_client_error() {
                DispatchOutcome::PermanentError(msg)
            } else {
                DispatchOutcome::TransientError(msg)
            }
        }
        Err(e) => DispatchOutcome::TransientError(format!("erro de rede: {e}")),
    }
}

fn quarantine_job_file(
    config: &Config,
    rule: &PipelineRule,
    job: &PipelineJobRecord,
    reason: &str,
) {
    let src = config.resolve_physical_path(&job.source_path);
    let erro_dir = config
        .user_dir(&job.user_id)
        .join(rule.normalized_folder())
        .join("erro");
    if let Err(e) = std::fs::create_dir_all(&erro_dir) {
        error!(job_id = job.id, error = %e, "Falha ao criar pasta erro/");
        return;
    }
    let dest = non_colliding_path(&erro_dir, &job.file_name);
    if src.is_file() {
        if let Err(e) = move_file_cross_fs(&src, &dest) {
            error!(job_id = job.id, error = %e, "Falha ao mover arquivo para quarentena");
        }
    }
    let dest_name = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| job.file_name.clone());
    let report_path = erro_dir.join(format!("{dest_name}.erro.txt"));
    let body = format!(
        "Pipeline: {}\nJob ID: {}\nArquivo: {}\nMotivo:\n{}\n",
        rule.id, job.id, job.file_name, reason
    );
    let _ = std::fs::write(report_path, body);
}

fn compute_size_and_sha256(path: &Path) -> std::io::Result<(i64, String)> {
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut total = 0i64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as i64;
    }
    Ok((total, hex::encode(hasher.finalize())))
}

fn move_file_cross_fs(src: &Path, dst: &Path) -> std::io::Result<()> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            std::fs::copy(src, dst)?;
            std::fs::remove_file(src)?;
            Ok(())
        }
    }
}
