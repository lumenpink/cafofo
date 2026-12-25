use crate::auth::{
    audit_access, ensure_write_allowed, extract_identity, is_valid_username,
    service_token_identity, PeerIp, RequestIdentity,
};
use crate::config::Config;
use crate::db::{is_valid_share_slug, Database, SharePermission, ShareRecord};
use crate::fuxico::{FuxicoClient, FuxicoShareRequest};
use crate::webdav::SHARED_MOUNT_NAME;
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{delete, get, post, put};
use axum::Router;
use serde::Deserialize;
use serde_json::json;
use sha2::Digest;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio_util::io::ReaderStream;
use tower::ServiceExt;
use tower_http::services::ServeFile;

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub config: Config,
    pub fuxico: Arc<FuxicoClient>,
    pub vision: Arc<dyn crate::vision::VisionEmbedder>,
    /// Porta OIDC (#115): `None` quando desligada na configuração.
    pub oidc: Option<Arc<crate::oidc::OidcValidator>>,
}

#[derive(Debug, Deserialize)]
pub struct CreateSharePayload {
    pub storage_path: String,
    pub ttl: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DedupFilePayload {
    pub sha256: String,
    pub storage_path: String,
    pub file_name: String,
    pub source: Option<String>,
    pub original_path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SourceQuery {
    pub source: String,
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct CreateSharedFolderPayload {
    pub slug: String,
    pub display_name: String,
}

#[derive(Debug, Deserialize)]
pub struct GrantSharedFolderAclPayload {
    pub subject_type: String,
    pub subject_id: String,
    pub permission: SharePermission,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(crate::web_ui::web_ui_handler))
        .route("/ui", get(crate::web_ui::web_ui_handler))
        .route("/api/files", get(crate::web_ui::list_files_handler))
        .route("/raw/{*path}", get(crate::web_ui::raw_file_handler))
        .route("/s3/{bucket}", get(crate::s3::s3_list_objects_v2_handler))
        .route(
            "/s3/{bucket}/{*key}",
            get(crate::s3::s3_get_object_handler)
                .put(crate::s3::s3_put_object_handler)
                .delete(crate::s3::s3_delete_object_handler),
        )
        .route("/health", get(healthcheck))
        .route("/api/search", get(search_handler))
        .route(
            "/api/files/check/{hash}",
            get(check_file_get).head(check_file_head),
        )
        .route("/api/files/dedup", post(dedup_file_handler))
        .route("/api/files/sources", get(get_sources_handler))
        .route("/api/files/by-source", get(get_files_by_source_handler))
        .route("/api/shares", post(create_share_handler))
        .route("/api/shares/{token}", delete(revoke_share_handler))
        .route("/api/internal/stream/{token}", get(stream_share_handler))
        .route(
            "/api/internal/files/by-hash/{sha256}",
            get(internal_stream_by_hash_handler),
        )
        .route(
            "/api/shared-folders",
            get(list_shared_folders_handler).post(create_shared_folder_handler),
        )
        .route(
            "/api/shared-folders/{slug}/acl",
            post(grant_shared_folder_acl_handler),
        )
        .route(
            "/api/sync/pinned",
            get(list_pinned_handler)
                .put(pin_folder_handler)
                .delete(unpin_folder_handler),
        )
        .route("/api/sync/manifest", get(sync_manifest_handler))
        .route(
            "/api/sync/favorites",
            get(list_favorites_handler)
                .put(favorite_handler)
                .delete(unfavorite_handler),
        )
        .route(
            "/api/sync/retention",
            get(get_retention_handler).put(set_retention_handler),
        )
        .route(
            "/api/sync/files/{*path}",
            put(sync_upload_handler).delete(delete_everywhere_handler),
        )
        .route("/api/sync/tombstones", get(list_tombstones_handler))
        .route("/api/sync/tombstones/ack", post(ack_tombstones_handler))
        .route("/api/sync/conflicts", get(list_conflicts_handler))
        .route(
            "/api/sync/conflicts/{id}/loser",
            get(download_loser_handler),
        )
        .route(
            "/api/sync/conflicts/{id}/restore",
            post(restore_conflict_handler),
        )
        .route(
            "/api/sync/conflicts/{id}/discard",
            post(discard_conflict_handler),
        )
        .route("/conflitos", get(crate::web_ui::conflicts_page_handler))
        .route("/conflicts", get(crate::web_ui::conflicts_page_handler))
        .with_state(state.clone())
        // Tokens de serviço: rotas e página da crate cara-cracha
        // (#125), sobre a mesma loja da CLI/autenticação. O roteador
        // da crate já nasce com o estado dela aplicado, então a
        // fusão acontece depois do `with_state` deste roteador.
        .merge(crate::tokens::rotas_tokens(
            state.db.tokens_loja(),
            state.config.trusted_proxy_cidrs.clone(),
        ))
}

async fn healthcheck() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION")
        })),
    )
}

/// Resolve o arquivo pelo hash respeitando o escopo da identidade.
/// Token de serviço só enxerga o próprio escopo; fora dele, `404`
/// sem vazar existência. Identidade comum mantém o comportamento atual.
fn resolve_checked_file(
    state: &AppState,
    identity: Option<&RequestIdentity>,
    hash: &str,
    verify_integrity: bool,
) -> Option<crate::db::FileRecord> {
    if let Some(identity) = identity.filter(|id| id.is_service_token()) {
        let accessible_slugs: Vec<String> = state
            .db
            .list_accessible_shared_folders(&identity.user_id, &identity.groups)
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.slug)
            .collect();
        state
            .db
            .get_accessible_file_by_hash(hash, &identity.user_id, &accessible_slugs)
            .ok()
            .flatten()
    } else {
        state.db.get_file_by_hash(hash).ok().flatten()
    }
    .filter(|record| !verify_integrity || verify_physical_integrity(state, record, hash))
}

/// Integridade de verdade para o check (#65): o arquivo físico
/// precisa existir e o SHA-256 recalculado conferir com o hash
/// pedido. Registro órfão ou conteúdo corrompido não confirma —
/// é o que impede o dispositivo de apagar a única cópia boa.
fn verify_physical_integrity(state: &AppState, record: &crate::db::FileRecord, hash: &str) -> bool {
    use std::io::Read;
    let rel = record
        .storage_path
        .trim_start_matches('/')
        .trim_start_matches("dav/")
        .trim_start_matches('/');
    if rel.contains("..") {
        return false;
    }
    let physical = state.config.storage_dir.join(rel);
    let Ok(mut file) = std::fs::File::open(&physical) else {
        return false;
    };
    let mut hasher = sha2::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return false,
        }
    }
    hex::encode(hasher.finalize()).eq_ignore_ascii_case(hash)
}

async fn check_file_head(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(hash): Path<String>,
) -> Response {
    let identity = match service_token_identity(&state.db, &headers) {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Some(identity) = &identity {
        audit_access(&state.db, identity, "GET /api/files/check", Some(&hash));
    }
    match resolve_checked_file(&state, identity.as_ref(), &hash, true) {
        Some(_) => StatusCode::OK.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn check_file_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(hash): Path<String>,
) -> Response {
    let identity = match service_token_identity(&state.db, &headers) {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Some(identity) = &identity {
        audit_access(&state.db, identity, "GET /api/files/check", Some(&hash));
    }
    match resolve_checked_file(&state, identity.as_ref(), &hash, false) {
        Some(record) => (
            StatusCode::OK,
            Json(json!({
                "exists": true,
                "integrity_verified": verify_physical_integrity(&state, &record, &hash),
                "file_name": record.file_name,
                "file_size": record.file_size,
                "sha256": record.sha256,
                "mime_type": record.mime_type,
                "storage_path": record.storage_path,
                "source": record.source,
                "original_path": record.original_path,
                "created_at": record.created_at,
                "mtime": record.mtime,
                "analysis_status": record.analysis_status,
            })),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "exists": false,
                "error": "Arquivo não encontrado para este hash SHA-256"
            })),
        )
            .into_response(),
    }
}

async fn dedup_file_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Json(payload): Json<DedupFilePayload>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }

    audit_access(
        &state.db,
        &identity,
        "POST /api/files/dedup",
        Some(&payload.storage_path),
    );

    if payload.storage_path.contains("..") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Caminho de destino inválido" })),
        )
            .into_response();
    }

    if state.config.ensure_user_dirs(&identity.user_id).is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Erro ao preparar diretório da usuária" })),
        )
            .into_response();
    }

    // Anti-ressurreição (#67): dedup não religa caminho apagado em todos.
    {
        let raw_candidate = payload
            .storage_path
            .trim_start_matches('/')
            .trim_start_matches("dav/")
            .trim_start_matches('/');
        let rel_candidate = raw_candidate
            .strip_prefix(&format!("users/{}/", identity.user_id))
            .unwrap_or(raw_candidate);
        if let Some(rel) = crate::sync::normalize_rel_path(rel_candidate) {
            if state
                .db
                .get_tombstone(&identity.user_id, &rel, crate::conflicts::now_ms())
                .ok()
                .flatten()
                .is_some()
            {
                return (
                    StatusCode::GONE,
                    Json(json!({"error": "arquivo apagado em todos os dispositivos", "outcome": "tombstoned", "path": rel})),
                )
                    .into_response();
            }
        }
    }

    let existing = match state.db.get_file_by_hash(&payload.sha256) {
        Ok(Some(rec)) => rec,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": "Hash não encontrado. Upload completo necessário."
                })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Erro no banco de dados: {}", e) })),
            )
                .into_response();
        }
    };

    let target_clean = payload
        .storage_path
        .trim_start_matches('/')
        .trim_start_matches("dav/")
        .trim_start_matches('/');
    let canonical_target = if let Some(after_shared) =
        target_clean.strip_prefix(&format!("{}/", SHARED_MOUNT_NAME))
    {
        let mut split = after_shared.splitn(2, '/');
        let slug = split.next().unwrap_or("");
        let rest = split.next().unwrap_or("");
        if rest.is_empty() {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Caminho compartilhado inválido" })),
            )
                .into_response();
        }
        match state
            .db
            .resolve_shared_folder_permission(slug, &identity.user_id, &identity.groups)
        {
            Ok(Some(SharePermission::Rw)) => format!("shared/{}/{}", slug, rest),
            Ok(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "error": "Sem permissão de escrita na pasta compartilhada" })),
                )
                    .into_response()
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": e.to_string() })),
                )
                    .into_response()
            }
        }
    } else if let Some(after_users) = target_clean.strip_prefix("users/") {
        let mut split = after_users.splitn(2, '/');
        let owner = split.next().unwrap_or("");
        let rest = split.next().unwrap_or("");
        if owner != identity.user_id || rest.is_empty() {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Acesso proibido ao espaço de outra usuária" })),
            )
                .into_response();
        }
        target_clean.to_string()
    } else {
        format!("users/{}/{}", identity.user_id, target_clean)
    };

    let target_abs = state.config.resolve_physical_path(&canonical_target);
    let existing_abs = state.config.resolve_physical_path(&existing.storage_path);

    if !existing_abs.exists() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "Arquivo físico de origem não encontrado no disco"
            })),
        )
            .into_response();
    }

    if let Some(parent) = target_abs.parent() {
        if let Err(e) = tokio::fs::create_dir_all(parent).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Erro ao criar diretórios: {}", e) })),
            )
                .into_response();
        }
    }

    if !target_abs.exists() {
        if let Err(e) = std::fs::hard_link(&existing_abs, &target_abs) {
            if let Err(copy_err) = std::fs::copy(&existing_abs, &target_abs) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "error": format!("Erro ao criar hardlink/cópia: {} / {}", e, copy_err)
                    })),
                )
                    .into_response();
            }
        }
    }

    if let Err(e) = state.db.record_file_with_metadata(
        &identity.user_id,
        &canonical_target,
        &payload.file_name,
        existing.file_size,
        &payload.sha256,
        &existing.mime_type,
        payload.source.as_deref(),
        payload.original_path.as_deref(),
    ) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Erro ao registrar arquivo no banco: {}", e) })),
        )
            .into_response();
    }

    (
        StatusCode::CREATED,
        Json(json!({
            "status": "deduplicated",
            "storage_path": canonical_target,
            "sha256": payload.sha256,
            "file_size": existing.file_size,
            "mime_type": existing.mime_type,
            "source": payload.source,
            "original_path": payload.original_path
        })),
    )
        .into_response()
}

async fn get_sources_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let identity = match service_token_identity(&state.db, &headers) {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Some(identity) = &identity {
        audit_access(&state.db, identity, "GET /api/files/sources", None);
    }

    if let Some(identity) = identity.filter(|id| id.is_service_token()) {
        // Origens só dos arquivos dentro do escopo do token.
        let accessible_slugs: Vec<String> = state
            .db
            .list_accessible_shared_folders(&identity.user_id, &identity.groups)
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.slug)
            .collect();
        let mut sources: Vec<String> = Vec::new();
        if let Ok(all) = state.db.get_sources() {
            for source in all {
                if let Ok(files) = state.db.get_files_by_source(&source) {
                    if files.iter().any(|f| {
                        Database::is_storage_path_accessible(
                            &f.storage_path,
                            &identity.user_id,
                            &accessible_slugs,
                        )
                    }) {
                        sources.push(source);
                    }
                }
            }
        }
        return (StatusCode::OK, Json(json!(sources))).into_response();
    }

    match state.db.get_sources() {
        Ok(sources) => (StatusCode::OK, Json(json!(sources))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Erro ao consultar origens: {}", e) })),
        )
            .into_response(),
    }
}

async fn get_files_by_source_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SourceQuery>,
) -> Response {
    let identity = match service_token_identity(&state.db, &headers) {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Some(identity) = &identity {
        audit_access(
            &state.db,
            identity,
            "GET /api/files/by-source",
            Some(&query.source),
        );
    }

    match state.db.get_files_by_source(&query.source) {
        Ok(files) => {
            let files: Vec<_> = if let Some(identity) = identity.filter(|id| id.is_service_token())
            {
                let accessible_slugs: Vec<String> = state
                    .db
                    .list_accessible_shared_folders(&identity.user_id, &identity.groups)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| s.slug)
                    .collect();
                files
                    .into_iter()
                    .filter(|f| {
                        Database::is_storage_path_accessible(
                            &f.storage_path,
                            &identity.user_id,
                            &accessible_slugs,
                        )
                    })
                    .collect()
            } else {
                files
            };
            (StatusCode::OK, Json(json!(files))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Erro ao consultar arquivos por origem: {}", e) })),
        )
            .into_response(),
    }
}

async fn search_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };

    let q = match query.q {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Parâmetro de busca 'q' é obrigatório" })),
            )
                .into_response();
        }
    };

    audit_access(&state.db, &identity, "GET /api/search", Some(&q));

    let accessible_slugs: Vec<String> = state
        .db
        .list_accessible_shared_folders(&identity.user_id, &identity.groups)
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.slug)
        .collect();

    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let offset = query.offset.unwrap_or(0);

    // 1. Busca FTS5
    let (_fts_total, fts_results) = match state.db.search_fts(&q, 500, 0) {
        Ok(res) => res,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Erro na busca FTS5: {}", e) })),
            )
                .into_response();
        }
    };

    // 2. Busca Semântica Vetorial de Visão
    let vec_matches = match state.vision.embed_text(&q) {
        Ok(q_vec) => state.db.search_vec(&q_vec, 500).unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    // 3. Reciprocal Rank Fusion (RRF) filtrado pelo escopo da usuária
    const K: f64 = 60.0;
    use std::collections::HashMap;

    struct RrfEntry {
        result: crate::db::SearchResult,
        rrf_score: f64,
    }

    let mut map: HashMap<i64, RrfEntry> = HashMap::new();

    for (rank, mut fts_res) in fts_results
        .into_iter()
        .filter(|r| {
            Database::is_storage_path_accessible(
                &r.storage_path,
                &identity.user_id,
                &accessible_slugs,
            )
        })
        .enumerate()
    {
        let score = 1.0 / (K + (rank as f64) + 1.0);
        let id = fts_res.id;
        fts_res.match_type = "text".to_string();
        map.insert(
            id,
            RrfEntry {
                result: fts_res,
                rrf_score: score,
            },
        );
    }

    for (rank, (file_id, cos_score)) in vec_matches.into_iter().enumerate() {
        let score = 1.0 / (K + (rank as f64) + 1.0);
        if let Some(entry) = map.get_mut(&file_id) {
            entry.rrf_score += score;
            entry.result.match_type = "hybrid".to_string();
        } else if let Ok(Some(file_rec)) = state.db.get_file_by_id(file_id) {
            if !Database::is_storage_path_accessible(
                &file_rec.storage_path,
                &identity.user_id,
                &accessible_slugs,
            ) {
                continue;
            }
            let clean_path = file_rec.storage_path.trim_start_matches('/').to_string();
            let res = crate::db::SearchResult {
                id: file_id,
                storage_path: clean_path,
                file_name: file_rec.file_name,
                file_size: file_rec.file_size,
                sha256: file_rec.sha256,
                mime_type: file_rec.mime_type,
                snippet: format!("[Similaridade visual: {:.2}]", cos_score),
                score: cos_score,
                match_type: "semantic_image".to_string(),
            };
            map.insert(
                file_id,
                RrfEntry {
                    result: res,
                    rrf_score: score,
                },
            );
        }
    }

    let mut combined: Vec<crate::db::SearchResult> = map
        .into_values()
        .map(|mut entry| {
            entry.result.score = entry.rrf_score;
            entry.result
        })
        .collect();

    combined.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let total = combined.len();
    let paged: Vec<crate::db::SearchResult> =
        combined.into_iter().skip(offset).take(limit).collect();

    (
        StatusCode::OK,
        Json(json!({
            "query": q,
            "total": total,
            "results": paged
        })),
    )
        .into_response()
}

/// Interpreta o `ttl` de um share nos mesmos formatos que o Fuxico
/// aceita (relativo `10m`/`2h`/`7d`/`1w`, horas numéricas, epoch em
/// segundos/milissegundos) e devolve o `expires_at` absoluto.
/// `Ok(None)` sem ttl; `Err(())` para ttl presente e inválido.
/// Regra completa em docs/specs/57-expiracao-revogacao-fuxico.md.
fn parse_ttl_expires_at(ttl: Option<&str>, now_secs: i64) -> Result<Option<i64>, ()> {
    let Some(raw) = ttl.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };

    let lower = raw.to_ascii_lowercase();
    // Plural opcional do sufixo ("2days", "10mins"), como no Fuxico.
    let lower = match lower.strip_suffix('s') {
        Some(core) if core.chars().last().is_some_and(|c| c.is_ascii_alphabetic()) => {
            core.to_string()
        }
        _ => lower,
    };
    for (suffix, multiplier) in [
        ("sec", 1_i64),
        ("min", 60),
        ("hr", 3600),
        ("day", 86_400),
        ("week", 604_800),
        ("year", 31_536_000),
        ("s", 1),
        ("m", 60),
        ("h", 3600),
        ("d", 86_400),
        ("w", 604_800),
        ("y", 31_536_000),
    ] {
        if let Some(num_part) = lower.strip_suffix(suffix) {
            let num_part = num_part.trim_end();
            if let Ok(num) = num_part.parse::<i64>() {
                if num > 0 {
                    return Ok(Some(now_secs + num * multiplier));
                }
            }
            // Sufixo reconhecido mas número inválido: não tenta outros
            // formatos, é ttl inválido.
            if !num_part.is_empty() && num_part.chars().all(|c| c.is_ascii_digit()) {
                return Err(());
            }
        }
    }

    if let Ok(num) = lower.parse::<f64>() {
        if num > 1_000_000_000_000.0 {
            return Ok(Some((num / 1000.0).round() as i64));
        }
        if num > 1_000_000_000.0 {
            return Ok(Some(num as i64));
        }
        if num > 0.0 {
            return Ok(Some(now_secs + (num * 3600.0).round() as i64));
        }
    }

    Err(())
}

async fn create_share_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Json(payload): Json<CreateSharePayload>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }

    audit_access(
        &state.db,
        &identity,
        "POST /api/shares",
        Some(&payload.storage_path),
    );

    let clean_req = payload
        .storage_path
        .trim_start_matches('/')
        .trim_start_matches("dav/")
        .trim_start_matches('/');
    let resolved_path = if clean_req.starts_with("users/") || clean_req.starts_with("shared/") {
        clean_req.to_string()
    } else if let Some(after_shared) = clean_req.strip_prefix(&format!("{}/", SHARED_MOUNT_NAME)) {
        format!("shared/{}", after_shared)
    } else {
        format!("users/{}/{}", identity.user_id, clean_req)
    };

    let accessible_slugs: Vec<String> = state
        .db
        .list_accessible_shared_folders(&identity.user_id, &identity.groups)
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.slug)
        .collect();

    if !Database::is_storage_path_accessible(&resolved_path, &identity.user_id, &accessible_slugs) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Acesso proibido ao arquivo solicitado" })),
        )
            .into_response();
    }

    let file = match state.db.get_file_by_storage_path(&resolved_path) {
        Ok(Some(f)) => f,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "Arquivo não encontrado no storage do Cafofo" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let now_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let now_secs = (now_nanos / 1_000_000_000) as i64;

    let mut hasher = sha2::Sha256::new();
    hasher.update(now_nanos.to_le_bytes());
    hasher.update(resolved_path.as_bytes());
    let hash = hex::encode(hasher.finalize());
    let token = format!("moca_tok_{}", &hash[..32]);

    // O Cafofo é a autoridade do prazo: ttl vira expires_at gravado
    // aqui e enviado ao Fuxico; prevalece a expiração mais cedo.
    let expires_at = match parse_ttl_expires_at(payload.ttl.as_deref(), now_secs) {
        Ok(Some(exp)) if exp <= now_secs => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "ttl já vencido" })),
            )
                .into_response();
        }
        Ok(exp) => exp,
        Err(()) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "ttl inválido" })),
            )
                .into_response();
        }
    };

    let stream_url = format!(
        "{}/api/internal/stream/{}",
        state.config.cafofo_internal_url.trim_end_matches('/'),
        token
    );

    let fux_req = FuxicoShareRequest {
        file_name: file.file_name.clone(),
        file_size: file.file_size,
        mime_type: file.mime_type.clone(),
        cafofo_token: token.clone(),
        cafofo_stream_url: stream_url,
        ttl: payload.ttl,
        expires_at,
    };

    let fux_resp = match state.fuxico.create_share(&fux_req).await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("Falha ao registrar share no Fuxico: {}", e) })),
            )
                .into_response();
        }
    };

    let share_record = ShareRecord {
        id: format!("share_{}", &hash[..16]),
        token: token.clone(),
        user_id: file.user_id,
        storage_path: file.storage_path.clone(),
        fuxico_slug: fux_resp.slug.clone(),
        fuxico_url: fux_resp.url.clone(),
        created_at: now_secs,
        expires_at,
        status: "active".to_string(),
    };

    if let Err(e) = state.db.create_share(&share_record) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    (
        StatusCode::CREATED,
        Json(json!({
            "token": token,
            "storage_path": file.storage_path,
            "fuxico_slug": fux_resp.slug,
            "fuxico_url": fux_resp.url,
            "created_at": now_secs,
            "expires_at": expires_at
        })),
    )
        .into_response()
}

async fn revoke_share_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> Response {
    let identity = match service_token_identity(&state.db, &headers) {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Some(identity) = &identity {
        if let Err(resp) = ensure_write_allowed(identity) {
            return *resp;
        }
    }
    let share = match state.db.get_share_by_token(&token) {
        Ok(Some(share)) => share,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "Compartilhamento não encontrado" })),
            )
                .into_response()
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response()
        }
    };
    if let Some(identity) = &identity {
        audit_access(
            &state.db,
            identity,
            "DELETE /api/shares",
            Some(&share.storage_path),
        );
        if share.user_id != identity.user_id {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Share pertence a outra usuária" })),
            )
                .into_response();
        }
    }

    // Revogação local primeiro: o Cafofo é a fonte da verdade do
    // conteúdo e o stream morre mesmo se a borda não confirmar.
    // O resultado do Fuxico é declarado, nunca ignorado em silêncio.
    if let Err(e) = state.db.revoke_share(&token) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    let fuxico_revoked = state
        .fuxico
        .revoke_share(&share.fuxico_slug)
        .await
        .unwrap_or(false);

    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "token": token,
            "fuxico_revoked": fuxico_revoked
        })),
    )
        .into_response()
}

async fn stream_share_handler(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Response, (StatusCode, &'static str)> {
    let share = state
        .db
        .get_share_by_token(&token)
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Database error"))?
        .ok_or((StatusCode::NOT_FOUND, "Share not found"))?;

    if share.status != "active" {
        return Err((StatusCode::GONE, "Share revoked or expired"));
    }

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    if let Some(exp) = share.expires_at {
        if exp <= now_secs {
            let _ = state.db.revoke_share(&token);
            return Err((StatusCode::GONE, "Share expired"));
        }
    }

    let abs_path = state.config.resolve_physical_path(&share.storage_path);
    if !abs_path.exists() {
        return Err((StatusCode::NOT_FOUND, "Physical file not found"));
    }

    let file = tokio::fs::File::open(&abs_path)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Cannot open file"))?;
    let metadata = file.metadata().await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cannot read file metadata",
        )
    })?;

    let mime = mime_guess::from_path(&abs_path)
        .first_or_octet_stream()
        .to_string();

    let filename = abs_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");

    let stream = ReaderStream::new(file);
    let body = Body::from_stream(stream);

    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&mime) {
        headers.insert(CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&metadata.len().to_string()) {
        headers.insert(CONTENT_LENGTH, v);
    }
    let disposition = format!("inline; filename=\"{}\"", filename);
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        headers.insert(CONTENT_DISPOSITION, v);
    }

    Ok((headers, body).into_response())
}

async fn list_shared_folders_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    match state
        .db
        .list_accessible_shared_folders(&identity.user_id, &identity.groups)
    {
        Ok(list) => (StatusCode::OK, Json(json!(list))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn create_shared_folder_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Json(payload): Json<CreateSharedFolderPayload>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    audit_access(
        &state.db,
        &identity,
        "POST /api/shared-folders",
        Some(payload.slug.trim()),
    );
    let slug = payload.slug.trim();
    if !is_valid_share_slug(slug) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Slug inválido (use apenas a-z, 0-9, '-' e '_')" })),
        )
            .into_response();
    }
    if let Err(e) = state.config.ensure_shared_dir(slug) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Erro ao criar diretório compartilhado: {e}") })),
        )
            .into_response();
    }
    match state
        .db
        .create_shared_folder(slug, payload.display_name.trim(), &identity.user_id)
    {
        Ok(rec) => (StatusCode::CREATED, Json(json!(rec))).into_response(),
        Err(e) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": format!("Falha ao registrar pasta compartilhada: {e}") })),
        )
            .into_response(),
    }
}

async fn grant_shared_folder_acl_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Json(payload): Json<GrantSharedFolderAclPayload>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    audit_access(
        &state.db,
        &identity,
        "POST /api/shared-folders/acl",
        Some(&slug),
    );
    if !matches!(payload.subject_type.as_str(), "user" | "group")
        || payload.subject_id.trim().is_empty()
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(
                json!({ "error": "subject_type deve ser 'user' ou 'group' com subject_id válido" }),
            ),
        )
            .into_response();
    }
    match state
        .db
        .resolve_shared_folder_permission(&slug, &identity.user_id, &identity.groups)
    {
        Ok(Some(SharePermission::Rw)) => {}
        Ok(_) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Apenas usuárias com permissão rw podem gerenciar ACLs" })),
            )
                .into_response()
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response()
        }
    }
    if let Err(e) = state.db.grant_shared_folder_access(
        &slug,
        &payload.subject_type,
        payload.subject_id.trim(),
        payload.permission,
    ) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "slug": slug,
            "subject_type": payload.subject_type,
            "subject_id": payload.subject_id.trim(),
            "permission": payload.permission
        })),
    )
        .into_response()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn internal_stream_by_hash_handler(
    State(state): State<AppState>,
    Path(sha256): Path<String>,
    req: Request,
) -> Response {
    let expected_token = state.config.internal_api_token.trim();
    if expected_token.is_empty() {
        return (StatusCode::UNAUTHORIZED, "Token interno não configurado").into_response();
    }

    let provided_token = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.strip_prefix("Bearer "))
        .map(str::trim);

    let Some(provided) = provided_token else {
        return (StatusCode::UNAUTHORIZED, "Authorization Bearer obrigatório").into_response();
    };

    if !constant_time_eq(provided.as_bytes(), expected_token.as_bytes()) {
        return (StatusCode::UNAUTHORIZED, "Token interno inválido").into_response();
    }

    let Some(user_id) = req
        .headers()
        .get("x-user")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return (StatusCode::BAD_REQUEST, "Cabeçalho X-User obrigatório").into_response();
    };

    if !is_valid_username(user_id) {
        return (StatusCode::BAD_REQUEST, "Cabeçalho X-User inválido").into_response();
    }

    let sha_clean = sha256.trim();
    if sha_clean.is_empty()
        || !sha_clean
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return (StatusCode::BAD_REQUEST, "Hash inválido").into_response();
    }

    let groups: Vec<String> = req
        .headers()
        .get("x-groups")
        .and_then(|v| v.to_str().ok())
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let accessible_slugs: Vec<String> = state
        .db
        .list_accessible_shared_folders(user_id, &groups)
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.slug)
        .collect();

    let file_rec = match state
        .db
        .get_accessible_file_by_hash(sha_clean, user_id, &accessible_slugs)
    {
        Ok(Some(rec)) => rec,
        Ok(None) => return (StatusCode::NOT_FOUND, "Arquivo não encontrado").into_response(),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Erro ao consultar banco de dados: {e}"),
            )
                .into_response()
        }
    };

    let canon_root = match state.config.storage_dir.canonicalize() {
        Ok(r) => r,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "Storage inválido").into_response(),
    };
    let abs_path = state.config.resolve_physical_path(&file_rec.storage_path);
    let canon_file = match abs_path.canonicalize() {
        Ok(f) => f,
        Err(_) => return (StatusCode::NOT_FOUND, "Arquivo físico não encontrado").into_response(),
    };
    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return (StatusCode::NOT_FOUND, "Arquivo físico inválido").into_response();
    }

    match ServeFile::new(&canon_file).oneshot(req).await {
        Ok(res) => res.into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Falha no streaming: {e}"),
        )
            .into_response(),
    }
}

// --- Sync seletivo (#59) ---

#[derive(Debug, Deserialize)]
pub struct PinnedQuery {
    pub device_id: String,
    pub path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PinFolderPayload {
    pub device_id: String,
    pub path: String,
}

fn valid_device_id(device_id: &str) -> bool {
    !device_id.is_empty()
        && device_id.len() <= 128
        && device_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

async fn list_pinned_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Query(query): Query<PinnedQuery>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if !valid_device_id(&query.device_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "device_id inválido"})),
        )
            .into_response();
    }
    match state
        .db
        .list_pinned_folders(&identity.user_id, &query.device_id)
    {
        Ok(pinned) => (
            StatusCode::OK,
            Json(json!({"device_id": query.device_id, "pinned": pinned})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn pin_folder_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Json(payload): Json<PinFolderPayload>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    let Some(path) = crate::sync::normalize_rel_path(&payload.path) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "caminho inválido"})),
        )
            .into_response();
    };
    if !valid_device_id(&payload.device_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "device_id inválido"})),
        )
            .into_response();
    }
    audit_access(&state.db, &identity, "PUT /api/sync/pinned", Some(&path));
    match state
        .db
        .pin_folder(&identity.user_id, &payload.device_id, &path)
    {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"device_id": payload.device_id, "pinned": [path]})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn unpin_folder_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Query(query): Query<PinnedQuery>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    let Some(path) = query
        .path
        .as_deref()
        .and_then(crate::sync::normalize_rel_path)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "caminho inválido"})),
        )
            .into_response();
    };
    if !valid_device_id(&query.device_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "device_id inválido"})),
        )
            .into_response();
    }
    match state
        .db
        .unpin_folder(&identity.user_id, &query.device_id, &path)
    {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"device_id": query.device_id, "unpinned": path})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn sync_manifest_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Query(query): Query<PinnedQuery>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if !valid_device_id(&query.device_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "device_id inválido"})),
        )
            .into_response();
    }
    let pinned = state
        .db
        .list_pinned_folders(&identity.user_id, &query.device_id)
        .unwrap_or_default();
    let tombstones: Vec<_> = state
        .db
        .list_pending_tombstones(
            &identity.user_id,
            &query.device_id,
            crate::conflicts::now_ms(),
        )
        .unwrap_or_default()
        .into_iter()
        .map(|t| {
            json!({
                "path": t.path,
                "sha256": t.sha256,
                "deleted_at": t.deleted_at,
                "expires_at": t.expires_at,
            })
        })
        .collect();
    let favorites = state
        .db
        .list_favorites(&identity.user_id)
        .unwrap_or_default();
    let retention_days = state
        .db
        .get_retention_days(&identity.user_id, &query.device_id)
        .unwrap_or(crate::offload::DEFAULT_RETENTION_DAYS);
    let prefix = format!("users/{}/", identity.user_id);
    let files: Vec<_> = state
        .db
        .list_user_files(&identity.user_id)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|f| {
            let rel = f.storage_path.strip_prefix(&prefix)?.to_string();
            Some(json!({
                "path": rel,
                "sha256": f.sha256,
                "size": f.file_size,
                "mtime": f.mtime,
                "pinned": crate::sync::is_pinned(&rel, &pinned),
                "favorite": favorites.contains(&rel),
            }))
        })
        .collect();
    (
        StatusCode::OK,
        Json(json!({"device_id": query.device_id, "pinned": pinned, "retention_days": retention_days, "favorites": favorites, "tombstones": tombstones, "files": files})),
    )
        .into_response()
}

// --- Conflito no servidor (#60) ---

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

async fn sync_upload_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Path(path): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    let Some(rel) = crate::sync::normalize_rel_path(&path) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "caminho inválido"})),
        )
            .into_response();
    };
    let declared =
        header_str(&headers, "x-cafofo-declared-mtime").and_then(|v| v.parse::<i64>().ok());
    let base = header_str(&headers, "x-cafofo-base-sha256");
    let device = header_str(&headers, "x-cafofo-device-id");
    audit_access(&state.db, &identity, "PUT /api/sync/files", Some(&rel));
    match crate::conflicts::adjudicate_upload(
        &state.db,
        &state.config.storage_dir,
        &identity.user_id,
        &rel,
        &body,
        declared,
        base.as_deref(),
        device.as_deref(),
    ) {
        Ok(out) => {
            let status = match out.outcome {
                "lost" => StatusCode::CONFLICT,
                "tombstoned" => StatusCode::GONE,
                _ => StatusCode::OK,
            };
            (
                status,
                Json(json!({
                    "outcome": out.outcome,
                    "conflict_id": out.conflict_id,
                    "sha256": out.sha256,
                    "path": rel,
                })),
            )
                .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

async fn list_conflicts_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    match state.db.list_conflicts(&identity.user_id) {
        Ok(conflicts) => {
            let items: Vec<_> = conflicts
                .into_iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "path": c.path,
                        "winner_sha256": c.winner_sha256,
                        "loser_sha256": c.loser_sha256,
                        "winner_declared_mtime": c.winner_declared_mtime,
                        "loser_declared_mtime": c.loser_declared_mtime,
                        "winner_arrived_at": c.winner_arrived_at,
                        "loser_arrived_at": c.loser_arrived_at,
                        "device_id": c.device_id,
                        "status": c.status,
                        "created_at": c.created_at,
                    })
                })
                .collect();
            (StatusCode::OK, Json(json!({"conflicts": items}))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

fn owned_conflict(
    state: &AppState,
    identity: &RequestIdentity,
    id: i64,
) -> Result<crate::db::ConflictRecord, Box<Response>> {
    match state.db.get_conflict(id) {
        Ok(Some(c)) if c.user_id == identity.user_id => Ok(c),
        _ => Err(Box::new(
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "conflito não encontrado"})),
            )
                .into_response(),
        )),
    }
}

async fn download_loser_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    let conflict = match owned_conflict(&state, &identity, id) {
        Ok(c) => c,
        Err(resp) => return *resp,
    };
    if conflict.status == "discarded" {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "cópia perdedora descartada"})),
        )
            .into_response();
    }
    let loser_path = state.config.storage_dir.join(&conflict.loser_storage_path);
    match tokio::fs::read(&loser_path).await {
        Ok(bytes) => {
            let file_name = std::path::Path::new(&conflict.path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "perdedora".to_string());
            let mut resp_headers = HeaderMap::new();
            resp_headers.insert(
                CONTENT_DISPOSITION,
                HeaderValue::from_str(&format!("attachment; filename=\"{}\"", file_name))
                    .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
            );
            resp_headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            (StatusCode::OK, resp_headers, bytes).into_response()
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "cópia perdedora ausente"})),
        )
            .into_response(),
    }
}

async fn restore_conflict_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    let conflict = match owned_conflict(&state, &identity, id) {
        Ok(c) => c,
        Err(resp) => return *resp,
    };
    if conflict.status != "pending" {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": "conflito já resolvido"})),
        )
            .into_response();
    }
    match crate::conflicts::restore_conflict(&state.db, &state.config.storage_dir, &conflict) {
        Ok(new_id) => (
            StatusCode::OK,
            Json(json!({"restored": id, "new_conflict_id": new_id, "path": conflict.path})),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

async fn discard_conflict_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    let conflict = match owned_conflict(&state, &identity, id) {
        Ok(c) => c,
        Err(resp) => return *resp,
    };
    match crate::conflicts::discard_conflict(&state.db, &state.config.storage_dir, &conflict) {
        Ok(()) => (StatusCode::OK, Json(json!({"discarded": id}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

// --- Remoção automática (#65): prazo por dispositivo ---

#[derive(Debug, Deserialize)]
pub struct RetentionPayload {
    pub device_id: String,
    pub retention_days: i64,
}

async fn get_retention_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Query(query): Query<PinnedQuery>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if !valid_device_id(&query.device_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "device_id inválido"})),
        )
            .into_response();
    }
    match state
        .db
        .get_retention_days(&identity.user_id, &query.device_id)
    {
        Ok(days) => (
            StatusCode::OK,
            Json(json!({"device_id": query.device_id, "retention_days": days})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn set_retention_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Json(payload): Json<RetentionPayload>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    if !valid_device_id(&payload.device_id) || !(1..=3650).contains(&payload.retention_days) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "device_id ou retention_days inválido"})),
        )
            .into_response();
    }
    audit_access(
        &state.db,
        &identity,
        "PUT /api/sync/retention",
        Some(&payload.device_id),
    );
    match state.db.set_retention_days(
        &identity.user_id,
        &payload.device_id,
        payload.retention_days,
    ) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"device_id": payload.device_id, "retention_days": payload.retention_days})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// --- Favorito (#66) ---

#[derive(Debug, Deserialize)]
pub struct FavoritePayload {
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct FavoriteQuery {
    pub path: Option<String>,
}

async fn list_favorites_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    match state.db.list_favorites(&identity.user_id) {
        Ok(favorites) => (StatusCode::OK, Json(json!({"favorites": favorites}))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn favorite_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Json(payload): Json<FavoritePayload>,
) -> Response {
    set_favorite_response(state, peer_ip, headers, &payload.path, true).await
}

async fn unfavorite_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Query(query): Query<FavoriteQuery>,
) -> Response {
    set_favorite_response(
        state,
        peer_ip,
        headers,
        query.path.as_deref().unwrap_or(""),
        false,
    )
    .await
}

async fn set_favorite_response(
    state: AppState,
    peer_ip: std::net::IpAddr,
    headers: HeaderMap,
    raw_path: &str,
    favorite: bool,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    let Some(path) = crate::sync::normalize_rel_path(raw_path) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "caminho inválido"})),
        )
            .into_response();
    };
    audit_access(
        &state.db,
        &identity,
        if favorite {
            "PUT /api/sync/favorites"
        } else {
            "DELETE /api/sync/favorites"
        },
        Some(&path),
    );
    match state.db.set_favorite(&identity.user_id, &path, favorite) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"path": path, "favorite": favorite})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

// --- Apagar em todos (#67) ---

#[derive(Debug, Deserialize)]
pub struct DeleteEverywhereQuery {
    pub confirm: Option<String>,
    pub device_id: Option<String>,
}

async fn delete_everywhere_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Path(path): Path<String>,
    Query(query): Query<DeleteEverywhereQuery>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    let Some(rel) = crate::sync::normalize_rel_path(&path) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "caminho inválido"})),
        )
            .into_response();
    };
    if rel.starts_with(&format!("{}/", SHARED_MOUNT_NAME)) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "apagar em todos não vale para pasta compartilhada"})),
        )
            .into_response();
    }
    // Confirmação de escopo obrigatória: sem ela, nada é apagado.
    if query.confirm.as_deref() != Some("all") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "confirmação de escopo obrigatória: isto apaga do servidor e de todos os dispositivos (diferente de remover só deste dispositivo). Repita com ?confirm=all",
                "scope": "server_and_all_devices",
                "path": rel,
            })),
        )
            .into_response();
    }
    let device_id = query.device_id.as_deref().filter(|d| valid_device_id(d));
    audit_access(
        &state.db,
        &identity,
        "DELETE /api/sync/files (apagar em todos)",
        Some(&rel),
    );
    match crate::tombstones::delete_everywhere(
        &state.db,
        &state.config.storage_dir,
        &identity.user_id,
        &rel,
        device_id,
    ) {
        Ok((tombstone, shares)) => {
            for share in shares {
                let _ = state.db.revoke_share(&share.token);
                let fuxico = state.fuxico.clone();
                let slug = share.fuxico_slug.clone();
                tokio::spawn(async move {
                    let _ = fuxico.revoke_share(&slug).await;
                });
            }
            (
                StatusCode::OK,
                Json(json!({
                    "deleted": rel,
                    "scope": "server_and_all_devices",
                    "tombstone_deleted_at": tombstone.deleted_at,
                    "tombstone_expires_at": tombstone.expires_at,
                })),
            )
                .into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response(),
    }
}

async fn list_tombstones_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Query(query): Query<PinnedQuery>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if !valid_device_id(&query.device_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "device_id inválido"})),
        )
            .into_response();
    }
    match state.db.list_pending_tombstones(
        &identity.user_id,
        &query.device_id,
        crate::conflicts::now_ms(),
    ) {
        Ok(list) => {
            let items: Vec<_> = list
                .into_iter()
                .map(|t| {
                    json!({
                        "path": t.path,
                        "sha256": t.sha256,
                        "deleted_at": t.deleted_at,
                        "expires_at": t.expires_at,
                    })
                })
                .collect();
            (
                StatusCode::OK,
                Json(json!({"device_id": query.device_id, "tombstones": items})),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct AckTombstonesPayload {
    pub device_id: String,
    pub paths: Vec<String>,
}

async fn ack_tombstones_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Json(payload): Json<AckTombstonesPayload>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };
    if let Err(resp) = ensure_write_allowed(&identity) {
        return *resp;
    }
    if !valid_device_id(&payload.device_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "device_id inválido"})),
        )
            .into_response();
    }
    let paths: Vec<String> = payload
        .paths
        .iter()
        .filter_map(|p| crate::sync::normalize_rel_path(p))
        .collect();
    match state.db.ack_tombstones(
        &identity.user_id,
        &payload.device_id,
        &paths,
        crate::conflicts::now_ms(),
    ) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"device_id": payload.device_id, "acked": paths})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}
