use crate::api::{router as api_router, AppState};
use crate::auth::{audit_access, ensure_write_allowed, extract_identity, peer_ip_from_extensions};
use crate::config::Config;
use crate::db::Database;
use crate::pipelines::start_pipeline_worker;
use crate::webdav::UserScopedFs;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Router;
use dav_server::memls::MemLs;
use dav_server::DavHandler;
use std::sync::Arc;
use tokio::sync::Notify;

pub async fn create_app(
    config: Config,
    db: Database,
) -> Result<Router, Box<dyn std::error::Error>> {
    let fuxico = Arc::new(crate::fuxico::FuxicoClient::new(
        config.fuxico_base_url.clone(),
        config.fuxico_api_token.clone(),
        config.fuxico_validation_token_resolved().to_string(),
    ));

    let (indexer_tx, indexer_rx) = tokio::sync::mpsc::channel(512);
    let indexer_handle = crate::indexer::IndexerHandle::new(indexer_tx);
    let vision = crate::vision::create_default_embedder();
    crate::indexer::start_indexer(
        indexer_rx,
        db.clone(),
        config.storage_dir.clone(),
        vision.clone(),
    );

    let pipeline_notify = Arc::new(Notify::new());
    let pipelines_arc = Arc::new(config.pipelines.clone());
    start_pipeline_worker(
        config.clone(),
        db.clone(),
        indexer_handle.clone(),
        pipeline_notify.clone(),
    );

    // Reconciliação periódica (#143): opção desligada por padrão
    // (CAFOFO_RECONCILE_INTERVAL_SECS=0). Ligada, roda a mesma
    // varredura do comando manual — uma na partida, em background, e
    // depois a cada intervalo. Sem a opção, a partida não reconcilia.
    if config.reconcile_interval_secs > 0 {
        let db_rec = db.clone();
        let storage_rec = config.storage_dir.clone();
        let indexer_rec = indexer_handle.clone();
        let intervalo = std::time::Duration::from_secs(config.reconcile_interval_secs);
        let opts_rec = crate::reconcile::ReconcileOptions {
            dry_run: false,
            stability_wait: std::time::Duration::from_millis(config.reconcile_stability_ms),
        };
        tokio::spawn(async move {
            loop {
                let db2 = db_rec.clone();
                let storage2 = storage_rec.clone();
                let indexer2 = indexer_rec.clone();
                let opts2 = opts_rec.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    crate::reconcile::reconcile_scan(&db2, &storage2, Some(&indexer2), &opts2)
                })
                .await;
                tokio::time::sleep(intervalo).await;
            }
        });
    }

    let lock_system = (*MemLs::new()).clone();

    let oidc = crate::oidc::OidcValidator::from_config(&config).map(Arc::new);

    let state = AppState {
        db: db.clone(),
        config: config.clone(),
        fuxico: fuxico.clone(),
        vision,
        oidc: oidc.clone(),
    };

    let app = api_router(state).fallback(move |req: Request| {
        let config = config.clone();
        let db = db.clone();
        let oidc = oidc.clone();
        let fuxico = fuxico.clone();
        let indexer_handle = indexer_handle.clone();
        let pipelines_arc = pipelines_arc.clone();
        let pipeline_notify = pipeline_notify.clone();
        let lock_system = lock_system.clone();
        async move {
            let peer_ip = peer_ip_from_extensions(req.extensions());
            let identity =
                match extract_identity(&config, &db, oidc.as_deref(), peer_ip, req.headers()).await
                {
                    Ok(id) => id,
                    Err(err) => return err.into_http_response(),
                };
            // WebDAV fica fora do escopo read (#49); token rw lê e escreve
            // dentro do escopo da identidade, com ACL aplicada na camada
            // WebDAV (#51).
            if let Err(resp) = ensure_write_allowed(&identity) {
                return *resp;
            }
            audit_access(
                &db,
                &identity,
                &format!("WebDAV {}", req.method()),
                Some(req.uri().path()),
            );

            let rel_dav = dav_rel_path(req.uri().path());

            // Conflito no servidor (#60): PUT WebDAV com base declarada
            // passa pelo mesmo motor de adjudicação do sync. Sem o
            // cabeçalho, WebDAV genérico segue como sempre.
            if req.method().as_str() == "PUT"
                && req.headers().contains_key("x-cafofo-base-sha256")
                && !rel_dav.starts_with(crate::webdav::SHARED_MOUNT_NAME)
                && !rel_dav.is_empty()
            {
                let declared = req
                    .headers()
                    .get("x-cafofo-declared-mtime")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<i64>().ok());
                let base = req
                    .headers()
                    .get("x-cafofo-base-sha256")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.to_string());
                let device = req
                    .headers()
                    .get("x-cafofo-device-id")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.to_string());
                let rel = percent_decode(rel_dav);
                let Some(rel) = crate::sync::normalize_rel_path(&rel) else {
                    return (StatusCode::BAD_REQUEST, "Caminho inválido").into_response();
                };
                let bytes = match axum::body::to_bytes(req.into_body(), 1024 * 1024 * 1024).await {
                    Ok(b) => b,
                    Err(_) => {
                        return (StatusCode::BAD_REQUEST, "Corpo inválido").into_response();
                    }
                };
                return match crate::conflicts::adjudicate_upload(
                    &db,
                    &config.storage_dir,
                    &identity.user_id,
                    &rel,
                    &bytes,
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
                            axum::Json(serde_json::json!({
                                "outcome": out.outcome,
                                "conflict_id": out.conflict_id,
                                "sha256": out.sha256,
                                "path": rel,
                            })),
                        )
                            .into_response()
                    }
                    Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
                };
            }
            // Anti-ressurreição (#67) no WebDAV genérico (upload de
            // mídia do app é esse caminho): PUT em caminho com
            // tombstone só passa como recriação declarada posterior.
            if req.method().as_str() == "PUT"
                && !rel_dav.starts_with(crate::webdav::SHARED_MOUNT_NAME)
                && !rel_dav.is_empty()
            {
                if let Some(rel) = crate::sync::normalize_rel_path(&percent_decode(rel_dav)) {
                    if let Ok(Some(tombstone)) =
                        db.get_tombstone(&identity.user_id, &rel, crate::conflicts::now_ms())
                    {
                        let declared = req
                            .headers()
                            .get("x-cafofo-declared-mtime")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.parse::<i64>().ok());
                        if crate::tombstones::recreation_allowed(&tombstone, declared) {
                            let _ = db.clear_tombstone(&identity.user_id, &rel);
                        } else {
                            return (
                                StatusCode::GONE,
                                axum::Json(serde_json::json!({
                                    "outcome": "tombstoned",
                                    "error": "arquivo apagado em todos os dispositivos",
                                    "path": rel,
                                })),
                            )
                                .into_response();
                        }
                    }
                }
            }
            if matches!(req.method().as_str(), "DELETE" | "MOVE")
                && (is_protected_virtual_dav_root(rel_dav)
                    || pipelines_arc.is_protected_dav_path(rel_dav))
            {
                return (
                    StatusCode::FORBIDDEN,
                    "Operação proibida em pasta protegida",
                )
                    .into_response();
            }

            let user_root = match config.ensure_user_dirs(&identity.user_id) {
                Ok(p) => p,
                Err(_) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Erro ao preparar diretório da usuária",
                    )
                        .into_response();
                }
            };
            if pipelines_arc.ensure_user_pipeline_dirs(&user_root).is_err() {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Erro ao preparar pastas de pipeline",
                )
                    .into_response();
            }

            let source = req
                .headers()
                .get("x-cafofo-source")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let original_path = req
                .headers()
                .get("x-cafofo-original-path")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());

            let fs = UserScopedFs::new(
                config.storage_dir.clone(),
                user_root,
                db,
                identity.user_id.clone(),
                identity.groups,
                Some(fuxico),
                Some(indexer_handle),
                pipelines_arc,
                pipeline_notify,
                source,
                original_path,
            );

            let dav_handler = DavHandler::builder()
                .strip_prefix("/dav")
                .filesystem(fs)
                .locksystem(Box::new(lock_system))
                .principal(&identity.user_id)
                .build_handler();

            let res = dav_handler.handle(req).await;
            res.map(Body::new).into_response()
        }
    });

    Ok(app)
}

fn dav_rel_path(uri_path: &str) -> &str {
    uri_path
        .trim_start_matches('/')
        .strip_prefix("dav")
        .unwrap_or(uri_path.trim_start_matches('/'))
        .trim_matches('/')
}

fn is_protected_virtual_dav_root(rel_dav: &str) -> bool {
    let mut parts = rel_dav.split('/').filter(|s| !s.is_empty());
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(crate::webdav::SHARED_MOUNT_NAME), None, None)
            | (Some(crate::webdav::SHARED_MOUNT_NAME), Some(_), None)
    )
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}
