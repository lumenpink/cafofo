//! Suíte de ponta a ponta do ecossistema de arquivos — ticket #86.
//!
//! Spec: `docs/specs/86-e2e-ecossistema.md`. Ambiente descartável e
//! hermético: Mocambo real em porta efêmera (`Config::new_for_test`),
//! usuário `default` e token de serviço de teste gerado no banco
//! descartável. Nenhuma credencial real, nenhum dado de produção.
//!
//! Peças vizinhas:
//! - **Fuxico (borda)**: é PHP e esta casa não instala PHP na VM/CI
//!   do Mocambo. A suíte sobe um dublê de borda em Rust que
//!   implementa o contrato verificado no código do Fuxico
//!   (`src/App.php`, fuxico#64/#65): validação por
//!   `x-mocambo-validation-token`, expiração pelo prazo mais curto e
//!   stream buscado ao vivo no Mocambo a cada pedido (a borda não
//!   guarda cópia). O dublê prova o contrato e o lado do Mocambo;
//!   NÃO prova o PHP real — bloqueio nomeado no spec do #86.
//! - **Mandu (casca)**: o fluxo 3 exercita o protocolo exato do
//!   storage WebDAV da casca (mandu-core `mocambo.rs`, mandu#56/#57):
//!   leitura com ETag e escrita condicional `If-Match`. A prova da
//!   classe em si vive em `mandu-core/tests/mocambo_storage_test.rs`.
//! - **Render de planilha (fluxo 6)**: o render é do Fuxico
//!   (`SpreadsheetRenderer` + binário `joaju-planilhas`), bloqueado
//!   sem PHP; o download íntegro pela borda roda verde e o passo do
//!   render está declarado em `fluxo6_render_na_borda_bloqueado_sem_php`.
//!
//! Cada asserção nomeia `[fluxo N — passo]` para a falha apontar a
//! peça e o passo, como pede o ticket.

use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete as axum_delete, get, post};
use axum::{Json, Router};
use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::{Database, ShareRecord};
use mocambo::offload::{decide, KeepReason, LocalEntry};
use mocambo::service_tokens::ServiceTokenScope;
use mocambo::sync::{plan_sync, ManifestEntry, OfflineQueue, SyncAction};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;

const VALIDATION_TOKEN: &str = "validacao-e2e";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

// ---------------------------------------------------------------------------
// Dublê de borda (contrato do Fuxico, fuxico#64/#65)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct EdgeShare {
    mocambo_token: String,
    stream_url: String,
    mocambo_expires_at: Option<i64>,
    effective_expires_at: Option<i64>,
}

struct EdgeState {
    shares: Mutex<HashMap<String, EdgeShare>>,
    counter: AtomicUsize,
    delete_calls: AtomicUsize,
    edge_ttl_secs: i64,
    http: reqwest::Client,
}

impl EdgeState {
    fn check_validation(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        match headers
            .get("x-mocambo-validation-token")
            .and_then(|v| v.to_str().ok())
        {
            Some(v) if v == VALIDATION_TOKEN => Ok(()),
            _ => Err(StatusCode::UNAUTHORIZED),
        }
    }

    /// Busca os bytes ao vivo no stream do Mocambo, como a borda real:
    /// sem cópia própria, propagando o status do Mocambo (410 incluso).
    async fn fetch_stream(&self, share: &EdgeShare) -> (StatusCode, Vec<u8>) {
        if let Some(exp) = share.effective_expires_at {
            if exp <= now_unix() {
                return (StatusCode::GONE, b"expirado na borda".to_vec());
            }
        }
        match self.http.get(&share.stream_url).send().await {
            Ok(res) => {
                let status = res.status();
                let bytes = res.bytes().await.unwrap_or_default().to_vec();
                (status, bytes)
            }
            Err(_) => (StatusCode::BAD_GATEWAY, Vec::new()),
        }
    }
}

async fn edge_create_share(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if let Err(code) = state.check_validation(&headers) {
        return (code, Json(json!({"error": "validacao recusada"})));
    }
    let mocambo_expires_at = body["expires_at"].as_i64();
    if let Some(exp) = mocambo_expires_at {
        if exp <= now_unix() {
            // Fuxico real recusa share já expirado (fuxico#65).
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "share ja expirado"})),
            );
        }
    }
    // Prazo mais curto: min(TTL da borda, expiração do Mocambo).
    let edge_exp = now_unix() + state.edge_ttl_secs;
    let effective = match mocambo_expires_at {
        Some(exp) => Some(exp.min(edge_exp)),
        None => Some(edge_exp),
    };
    let n = state.counter.fetch_add(1, Ordering::SeqCst) + 1;
    let slug = format!("e2e-slug-{n}");
    state.shares.lock().unwrap().insert(
        slug.clone(),
        EdgeShare {
            mocambo_token: body["mocambo_token"].as_str().unwrap_or("").to_string(),
            stream_url: body["mocambo_stream_url"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            mocambo_expires_at,
            effective_expires_at: effective,
        },
    );
    (
        StatusCode::CREATED,
        Json(json!({
            "slug": slug,
            "url": format!("https://borda.e2e/{slug}"),
            "x_token": "fux_delete_token_e2e",
        })),
    )
}

async fn edge_delete_share(
    State(state): State<Arc<EdgeState>>,
    headers: HeaderMap,
    AxumPath(slug): AxumPath<String>,
) -> (StatusCode, Json<Value>) {
    if let Err(code) = state.check_validation(&headers) {
        return (code, Json(json!({"error": "validacao recusada"})));
    }
    state.delete_calls.fetch_add(1, Ordering::SeqCst);
    // A borda real apaga o item; o dublê mantém o registro marcado
    // para provar que, mesmo com a página de pé, o conteúdo morre no
    // stream do Mocambo (410) — a proteção não depende da borda.
    match state.shares.lock().unwrap().get_mut(&slug) {
        Some(share) => {
            share.effective_expires_at = Some(0);
            (StatusCode::OK, Json(json!({"success": true, "slug": slug})))
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"success": false, "slug": slug})),
        ),
    }
}

async fn edge_page(
    State(state): State<Arc<EdgeState>>,
    AxumPath(slug): AxumPath<String>,
) -> (StatusCode, Vec<u8>) {
    let share = state.shares.lock().unwrap().get(&slug).cloned();
    match share {
        None => (StatusCode::NOT_FOUND, Vec::new()),
        Some(share) => state.fetch_stream(&share).await,
    }
}

async fn edge_download(
    State(state): State<Arc<EdgeState>>,
    AxumPath(slug): AxumPath<String>,
) -> (StatusCode, Vec<u8>) {
    // Download na borda = mesmos bytes do stream, sem render.
    edge_page(State(state), AxumPath(slug)).await
}

async fn edge_introspect(
    State(state): State<Arc<EdgeState>>,
    AxumPath(slug): AxumPath<String>,
) -> (StatusCode, Json<Value>) {
    match state.shares.lock().unwrap().get(&slug) {
        Some(s) => (
            StatusCode::OK,
            Json(json!({
                "mocambo_token": s.mocambo_token,
                "mocambo_expires_at": s.mocambo_expires_at,
                "effective_expires_at": s.effective_expires_at,
            })),
        ),
        None => (StatusCode::NOT_FOUND, Json(json!({"error": "sem share"}))),
    }
}

// ---------------------------------------------------------------------------
// Harness hermético: Mocambo real + borda de teste + token de teste
// ---------------------------------------------------------------------------

struct Harness {
    base: String,
    edge_base: String,
    edge_state: Arc<EdgeState>,
    client: reqwest::Client,
    config: Config,
    db: Database,
    token: String,
    _temp: TempDir,
}

impl Harness {
    async fn new(edge_ttl_secs: i64) -> Self {
        // Borda primeiro: o Mocambo precisa da URL dela na config.
        let edge_state = Arc::new(EdgeState {
            shares: Mutex::new(HashMap::new()),
            counter: AtomicUsize::new(0),
            delete_calls: AtomicUsize::new(0),
            edge_ttl_secs,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        });
        let edge_router = Router::new()
            .route("/api/mocambo/share", post(edge_create_share))
            .route("/api/mocambo/share/{slug}", axum_delete(edge_delete_share))
            .route("/__edge/shares/{slug}", get(edge_introspect))
            .route("/{slug}/download", get(edge_download))
            .route("/{slug}", get(edge_page))
            .with_state(edge_state.clone());
        let edge_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let edge_addr = edge_listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(edge_listener, edge_router).await.unwrap();
        });
        let edge_base = format!("http://{edge_addr}");

        // Listener do Mocambo antes do app: a URL interna (stream)
        // precisa ser a real para a borda buscar os bytes.
        let temp = TempDir::new().unwrap();
        let mut config = Config::new_for_test(temp.path());
        config.fuxico_base_url = edge_base.clone();
        config.fuxico_validation_token = VALIDATION_TOKEN.to_string();
        let moca_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let moca_addr = moca_listener.local_addr().unwrap();
        let base = format!("http://{moca_addr}");
        config.mocambo_internal_url = base.clone();

        let db = Database::init(&config.db_path).unwrap();
        // Usuário e token próprios de teste (escopo rw), gerados no
        // ambiente descartável — nenhuma credencial real.
        let created = db
            .create_service_token(
                "default",
                "e2e-ecossistema",
                ServiceTokenScope::Rw,
                &[],
                None,
            )
            .unwrap();
        let app = create_app(config.clone(), db.clone()).await.unwrap();
        tokio::spawn(async move {
            axum::serve(moca_listener, app).await.unwrap();
        });

        Harness {
            base,
            edge_base,
            edge_state,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            config,
            db,
            token: created.token,
            _temp: temp,
        }
    }

    fn bearer(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req.header("Authorization", format!("Bearer {}", self.token))
    }

    async fn dav_put(&self, path: &str, bytes: &[u8]) -> reqwest::StatusCode {
        self.bearer(self.client.put(format!("{}/dav/{}", self.base, path)))
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn dav_get(&self, path: &str) -> (reqwest::StatusCode, Vec<u8>, Option<String>) {
        let res = self
            .bearer(self.client.get(format!("{}/dav/{}", self.base, path)))
            .send()
            .await
            .unwrap();
        let status = res.status();
        let etag = res
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        (status, res.bytes().await.unwrap().to_vec(), etag)
    }

    async fn put_sync(
        &self,
        path: &str,
        body: &[u8],
        declared: i64,
        base_sha: Option<&str>,
    ) -> (reqwest::StatusCode, Value) {
        let mut req = self
            .client
            .put(format!("{}/api/sync/files/{}", self.base, path))
            .header("x-mocambo-declared-mtime", declared.to_string())
            .header("x-mocambo-device-id", "e2e")
            .body(body.to_vec());
        if let Some(base) = base_sha {
            req = req.header("x-mocambo-base-sha256", base);
        }
        let res = req.send().await.unwrap();
        let status = res.status();
        (status, res.json().await.unwrap_or(Value::Null))
    }

    async fn create_share(&self, storage_path: &str, ttl: &str) -> Value {
        let res = self
            .client
            .post(format!("{}/api/shares", self.base))
            .json(&json!({"storage_path": storage_path, "ttl": ttl}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            reqwest::StatusCode::CREATED,
            "[share] Mocambo recusou criar share de {storage_path}"
        );
        res.json().await.unwrap()
    }
}

// ---------------------------------------------------------------------------
// Fluxo 1 — arquivo entra (WebDAV/API) e aparece na busca híbrida
// Origem: mocambo (indexador/FTS5 + busca híbrida), ticket #86 item 1.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fluxo1_arquivo_entra_e_aparece_na_busca_hibrida() {
    let h = Harness::new(3600).await;
    let content = "Documento e2e sobre o consenso bizantino do ecossistema de arquivos.";

    let status = h.dav_put("Drive/e2e-busca.txt", content.as_bytes()).await;
    assert!(
        status.is_success(),
        "[fluxo 1 — entrada WebDAV] PUT com token de teste falhou: {status}"
    );

    // Indexação é assíncrona: aguarda aparecer na busca híbrida.
    let mut found = None;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let res = h
            .bearer(h.client.get(format!("{}/api/search?q=bizantino", h.base)))
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            reqwest::StatusCode::OK,
            "[fluxo 1 — busca híbrida] GET /api/search não respondeu 200"
        );
        let data: Value = res.json().await.unwrap();
        if data["total"].as_u64().unwrap_or(0) > 0 {
            found = Some(data);
            break;
        }
    }
    let data = found.expect("[fluxo 1 — busca híbrida] arquivo não apareceu na busca");
    assert_eq!(
        data["results"][0]["file_name"], "e2e-busca.txt",
        "[fluxo 1 — busca híbrida] resultado não é o arquivo que entrou"
    );
}

// ---------------------------------------------------------------------------
// Fluxo 2 — share via Fuxico: stream, revogação (410), prazo mais curto
// Origem: ADR-002; fuxico#64 (token de validação), fuxico#65
// (expiração/revogação), mocambo (shares + stream interno).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fluxo2_share_stream_revogacao_e_prazo_mais_curto() {
    let h = Harness::new(120).await; // TTL da borda: 120s (mais curto que 24h)
    let content = b"relatorio e2e compartilhado pela borda";
    assert!(
        h.dav_put("Drive/e2e-relatorio.txt", content)
            .await
            .is_success(),
        "[fluxo 2 — preparo] upload do arquivo a compartilhar falhou"
    );

    // Passo 1: Mocambo cria o share chamando a borda com validação.
    let share = h.create_share("Drive/e2e-relatorio.txt", "24h").await;
    let token = share["token"].as_str().unwrap().to_string();
    let slug = share["fuxico_slug"].as_str().unwrap().to_string();
    let mocambo_expires_at = share["expires_at"].as_i64().unwrap();
    assert!(
        token.starts_with("moca_tok_"),
        "[fluxo 2 — criação] token do Mocambo fora do formato esperado"
    );

    // Passo 2: prazo mais curto manda — a borda registra
    // min(TTL da borda, expiração do Mocambo), não as 24h do Mocambo.
    let info: Value = h
        .client
        .get(format!("{}/__edge/shares/{}", h.edge_base, slug))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let effective = info["effective_expires_at"].as_i64().unwrap();
    assert_eq!(
        info["mocambo_expires_at"].as_i64(),
        Some(mocambo_expires_at),
        "[fluxo 2 — prazo mais curto] borda não recebeu a expiração do Mocambo"
    );
    assert!(
        effective < mocambo_expires_at && effective <= now_unix() + 121,
        "[fluxo 2 — prazo mais curto] expiração efetiva na borda ({effective}) \
         não é o prazo mais curto (Mocambo: {mocambo_expires_at})"
    );

    // Passo 3: stream pela borda responde com os bytes do Mocambo.
    let res = h
        .client
        .get(format!("{}/{}", h.edge_base, slug))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::OK,
        "[fluxo 2 — stream] página da borda não respondeu 200"
    );
    assert_eq!(
        res.bytes().await.unwrap().as_ref(),
        content,
        "[fluxo 2 — stream] bytes da borda divergem do arquivo no Mocambo"
    );

    // Passo 4: revogar no Mocambo derruba o stream (410), inclusive
    // através da borda, que busca ao vivo e não guarda cópia.
    let res = h
        .client
        .delete(format!("{}/api/shares/{}", h.base, token))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::OK,
        "[fluxo 2 — revogação] DELETE /api/shares falhou"
    );
    assert_eq!(
        h.edge_state.delete_calls.load(Ordering::SeqCst),
        1,
        "[fluxo 2 — revogação] Mocambo não chamou a revogação na borda"
    );
    let res = h
        .client
        .get(format!("{}/api/internal/stream/{}", h.base, token))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::GONE,
        "[fluxo 2 — revogação] stream interno não respondeu 410 após revogar"
    );
    let res = h
        .client
        .get(format!("{}/{}", h.edge_base, slug))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::GONE,
        "[fluxo 2 — revogação] borda continuou servindo após revogação no Mocambo"
    );

    // Passo 5: share expirado no Mocambo também responde 410 no stream.
    h.db.create_share(&ShareRecord {
        id: "share_e2e_expirado".to_string(),
        token: "moca_tok_e2e_expirado".to_string(),
        user_id: "default".to_string(),
        storage_path: "users/default/Drive/e2e-relatorio.txt".to_string(),
        fuxico_slug: "e2e-expirado".to_string(),
        fuxico_url: "https://borda.e2e/e2e-expirado".to_string(),
        created_at: now_unix() - 7200,
        expires_at: Some(now_unix() - 3600),
        status: "active".to_string(),
    })
    .unwrap();
    let res = h
        .client
        .get(format!(
            "{}/api/internal/stream/moca_tok_e2e_expirado",
            h.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::GONE,
        "[fluxo 2 — expiração] stream de share expirado não respondeu 410"
    );
}

// ---------------------------------------------------------------------------
// Fluxo 3 — edição estilo Mandu via storage WebDAV da casca
// Origem: mandu#56 (regra de conflito por hash base), mandu#57
// (storage WebDAV), mandu#67/#89/#90; ADR-003. Exercita o protocolo
// da casca contra o Mocambo real; a classe do Mandu é provada no
// repo do Mandu (ver cabeçalho deste arquivo).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fluxo3_edicao_mandu_webdav_conflito_vira_copia() {
    let h = Harness::new(3600).await;
    let path = "Drive/e2e-nota.md";

    // Passo 1: a casca cria e lê o documento, guardando o ETag.
    assert!(
        h.dav_put(path, b"# Nota e2e\nversao um\n")
            .await
            .is_success(),
        "[fluxo 3 — criar] PUT inicial falhou"
    );
    let (status, bytes, etag) = h.dav_get(path).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "[fluxo 3 — ler] GET não respondeu 200"
    );
    assert_eq!(bytes, b"# Nota e2e\nversao um\n");
    let etag = etag.expect("[fluxo 3 — ler] Mocambo não devolveu ETag");

    // Passo 2: salvar com If-Match do ETag lido altera o arquivo.
    let res = h
        .bearer(h.client.put(format!("{}/dav/{}", h.base, path)))
        .header("If-Match", &etag)
        .body("# Nota e2e\nversao dois\n")
        .send()
        .await
        .unwrap();
    assert!(
        res.status().is_success(),
        "[fluxo 3 — salvar] PUT condicional falhou: {}",
        res.status()
    );
    let (_, bytes, etag2) = h.dav_get(path).await;
    assert_eq!(
        bytes, b"# Nota e2e\nversao dois\n",
        "[fluxo 3 — salvar] arquivo no Mocambo não mudou após salvar"
    );
    let etag2 = etag2.unwrap();

    // Passo 3: outra escrita muda a base por fora (ETag novo).
    assert!(
        h.dav_put(path, b"# Nota e2e\nversao externa\n")
            .await
            .is_success(),
        "[fluxo 3 — base alterada] escrita externa falhou"
    );

    // Passo 4: salvar sobre a base alterada com o ETag velho é
    // recusado (412) — nunca sobrescreve em silêncio.
    let res = h
        .bearer(h.client.put(format!("{}/dav/{}", h.base, path)))
        .header("If-Match", &etag2)
        .body("# Nota e2e\nedicao local sobre base velha\n")
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::PRECONDITION_FAILED,
        "[fluxo 3 — conflito] PUT com ETag vencido não respondeu 412"
    );
    let (_, bytes, _) = h.dav_get(path).await;
    assert_eq!(
        bytes, b"# Nota e2e\nversao externa\n",
        "[fluxo 3 — conflito] arquivo atual foi sobrescrito em silêncio"
    );

    // Passo 5: a regra da casca grava a cópia de conflito ao lado.
    let conflict_path = "Drive/e2e-nota.conflito-e2e.md";
    assert!(
        h.dav_put(
            conflict_path,
            b"# Nota e2e\nedicao local sobre base velha\n"
        )
        .await
        .is_success(),
        "[fluxo 3 — cópia de conflito] PUT da cópia falhou"
    );
    let (_, bytes, _) = h.dav_get(conflict_path).await;
    assert_eq!(
        bytes, b"# Nota e2e\nedicao local sobre base velha\n",
        "[fluxo 3 — cópia de conflito] cópia não guarda a edição local"
    );
    let (_, bytes, _) = h.dav_get(path).await;
    assert_eq!(
        bytes, b"# Nota e2e\nversao externa\n",
        "[fluxo 3 — cópia de conflito] original mudou ao gravar a cópia"
    );
}

// ---------------------------------------------------------------------------
// Fluxo 4 — conflito no servidor (ADR-006)
// Origem: ADR-006 decisão 4; mocambo#60.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fluxo4_conflito_no_servidor_mais_recente_manda() {
    let h = Harness::new(3600).await;
    let path = "Drive/Base/e2e-conflito.md";
    let v1 = b"base e2e";
    let (status, body) = h.put_sync(path, v1, 1_000, None).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "[fluxo 4 — base] upload inicial não foi aceito"
    );
    assert_eq!(body["outcome"], "accepted");

    let v2 = b"edicao atual e2e";
    let (status, _) = h.put_sync(path, v2, 5_000, Some(&sha(v1))).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "[fluxo 4 — edição] edição com base certa não foi aceita"
    );

    // Escrita concorrente a partir da mesma base, editada ANTES: perde.
    let velha = b"edicao concorrente antiga e2e";
    let (status, body) = h.put_sync(path, velha, 3_000, Some(&sha(v1))).await;
    assert_eq!(
        status,
        reqwest::StatusCode::CONFLICT,
        "[fluxo 4 — adjudicação] escrita mais antiga não perdeu (esperado 409)"
    );
    assert_eq!(body["outcome"], "lost");
    let current = std::fs::read(h.config.user_dir("default").join(path)).unwrap();
    assert_eq!(
        current, v2,
        "[fluxo 4 — adjudicação] arquivo atual mudou com a escrita perdedora"
    );

    // Escrita concorrente a partir da mesma base, editada DEPOIS: vence.
    let nova = b"edicao concorrente recente e2e";
    let (status, body) = h.put_sync(path, nova, 9_000, Some(&sha(v1))).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "[fluxo 4 — adjudicação] escrita mais recente não venceu"
    );
    assert_eq!(body["outcome"], "won");
    let current = std::fs::read(h.config.user_dir("default").join(path)).unwrap();
    assert_eq!(
        current, nova,
        "[fluxo 4 — adjudicação] vencedora não virou o arquivo atual"
    );

    // Perdedoras fora da árvore e visíveis na lista/tela de conflitos.
    let dir = h.config.user_dir("default").join("Drive/Base");
    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        names,
        vec!["e2e-conflito.md".to_string()],
        "[fluxo 4 — árvore] cópia de conflito vazou para a árvore da usuária"
    );
    let list: Value = h
        .client
        .get(format!("{}/api/sync/conflicts", h.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let do_caminho: Vec<&Value> = list["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["path"] == path && c["status"] == "pending")
        .collect();
    assert_eq!(
        do_caminho.len(),
        2,
        "[fluxo 4 — lista de conflitos] esperadas 2 perdedoras pendentes, veio {}",
        do_caminho.len()
    );
    let page = h
        .client
        .get(format!("{}/conflitos", h.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        page.contains("Conflitos"),
        "[fluxo 4 — tela de conflitos] /conflitos não respondeu a tela"
    );
}

// ---------------------------------------------------------------------------
// Fluxo 5 — sync seletivo (ADR-006/007)
// Origem: mocambo#59 (sync seletivo), #65 (remoção automática com
// verificação de hash), #66 (favorito), #67 (apagar em todos).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fluxo5_sync_seletivo_favorito_remocao_e_tombstone() {
    let h = Harness::new(3600).await;
    let device = "e2e-tablet";

    // Preparo: três arquivos sobem pelo sync.
    let integral = b"conteudo integral da pasta fixada";
    let foto = b"foto comum e2e";
    let favorita = b"foto favorita e2e";
    for (path, bytes) in [
        ("Drive/Base/integral.md", integral.as_slice()),
        ("Drive/Fotos/comum.jpg", foto.as_slice()),
        ("Drive/Fotos/favorita.jpg", favorita.as_slice()),
    ] {
        let (status, _) = h.put_sync(path, bytes, 1_000, None).await;
        assert_eq!(
            status,
            reqwest::StatusCode::OK,
            "[fluxo 5 — preparo] upload de {path} falhou"
        );
    }

    // Passo 1: pasta fixada — plano baixa integral; fora dela, sob demanda.
    let res = h
        .client
        .put(format!("{}/api/sync/pinned", h.base))
        .json(&json!({"device_id": device, "path": "Drive/Base"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::OK,
        "[fluxo 5 — pasta fixada] PUT /api/sync/pinned falhou"
    );
    let manifest: Value = h
        .client
        .get(format!("{}/api/sync/manifest?device_id={}", h.base, device))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pins: Vec<String> = serde_json::from_value(manifest["pinned"].clone()).unwrap();
    assert_eq!(pins, vec!["Drive/Base".to_string()]);
    let remote: Vec<ManifestEntry> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| ManifestEntry {
            path: f["path"].as_str().unwrap().to_string(),
            sha256: f["sha256"].as_str().unwrap().to_string(),
            size: f["size"].as_i64().unwrap(),
            mtime: f["mtime"].as_i64().unwrap(),
        })
        .collect();
    let plan = plan_sync(&[], &remote, &pins, &OfflineQueue::default(), &[]);
    assert!(
        plan.contains(&SyncAction::Download {
            path: "Drive/Base/integral.md".into()
        }),
        "[fluxo 5 — pasta fixada] arquivo de pasta fixada não entrou como download integral"
    );
    assert!(
        plan.contains(&SyncAction::OnDemand {
            path: "Drive/Fotos/comum.jpg".into()
        }) && !plan.contains(&SyncAction::Download {
            path: "Drive/Fotos/comum.jpg".into()
        }),
        "[fluxo 5 — sob demanda] arquivo fora da pasta fixada não ficou sob demanda"
    );

    // Passo 2: favorito nunca é removido automaticamente.
    let res = h
        .client
        .put(format!("{}/api/sync/favorites", h.base))
        .json(&json!({"path": "Drive/Fotos/favorita.jpg"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::OK,
        "[fluxo 5 — favorito] PUT /api/sync/favorites falhou"
    );
    let now_ms = now_unix() * 1000;
    let fav_entry = LocalEntry {
        path: "Drive/Fotos/favorita.jpg".into(),
        sha256: sha(favorita),
        created_at_ms: now_ms - 365 * DAY_MS,
    };
    let d = decide(&fav_entry, now_ms, 90, &pins, true, true, false);
    assert!(
        !d.remove && d.reason == Some(KeepReason::Favorite),
        "[fluxo 5 — favorito] favorito vencido foi marcado para remoção automática"
    );

    // Passo 3: remoção automática só após verificação de hash no
    // servidor — check real por SHA-256 contra este Mocambo.
    let check = |hash: &str| {
        let url = format!("{}/api/files/check/{}", h.base, hash);
        let client = h.client.clone();
        async move { client.head(url).send().await.unwrap().status() }
    };
    assert_eq!(
        check(&sha(foto)).await,
        reqwest::StatusCode::OK,
        "[fluxo 5 — verificação de hash] servidor não confirmou arquivo íntegro"
    );
    let foto_entry = LocalEntry {
        path: "Drive/Fotos/comum.jpg".into(),
        sha256: sha(foto),
        created_at_ms: now_ms - 365 * DAY_MS,
    };
    let d = decide(&foto_entry, now_ms, 90, &pins, true, false, false);
    assert!(
        d.remove,
        "[fluxo 5 — remoção] arquivo vencido e confirmado não foi liberado para remoção"
    );
    assert_eq!(
        check(&sha(b"conteudo que nao esta no servidor")).await,
        reqwest::StatusCode::NOT_FOUND,
        "[fluxo 5 — verificação de hash] hash ausente não respondeu 404"
    );
    let d = decide(&foto_entry, now_ms, 90, &pins, false, false, false);
    assert!(
        !d.remove && d.reason == Some(KeepReason::NotConfirmedOnServer),
        "[fluxo 5 — remoção] arquivo sem confirmação de hash foi marcado para remoção"
    );

    // Passo 4: apagar em todos propaga com tombstone e não ressuscita.
    let res = h
        .client
        .delete(format!(
            "{}/api/sync/files/Drive/Fotos/comum.jpg?confirm=all&device_id=e2e-celular",
            h.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::OK,
        "[fluxo 5 — apagar em todos] DELETE com confirm=all falhou"
    );
    let tombs: Value = h
        .client
        .get(format!(
            "{}/api/sync/tombstones?device_id={}",
            h.base, device
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        tombs["tombstones"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["path"] == "Drive/Fotos/comum.jpg"),
        "[fluxo 5 — tombstone] dispositivo offline não recebeu o tombstone"
    );
    let (status, _) = h
        .put_sync("Drive/Fotos/comum.jpg", foto, 1_000, Some(&sha(foto)))
        .await;
    assert_eq!(
        status,
        reqwest::StatusCode::GONE,
        "[fluxo 5 — tombstone] edição antiga ressuscitou arquivo apagado em todos"
    );
    assert!(
        !h.config
            .user_dir("default")
            .join("Drive/Fotos/comum.jpg")
            .exists(),
        "[fluxo 5 — tombstone] arquivo voltou ao disco do servidor"
    );
}

// ---------------------------------------------------------------------------
// Fluxo 6 — planilha compartilhada: download pela borda (render bloqueado)
// Origem: ADR-005; fuxico#67 (render na borda via joaju-planilhas).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fluxo6_planilha_download_integro_pela_borda() {
    let h = Harness::new(3600).await;
    // Bytes de um .xlsx de teste (zip): o Mocambo guarda e faz stream
    // sem interpretar; quem renderiza é a borda (passo bloqueado).
    let xlsx: &[u8] = b"PK\x03\x04-planilha-e2e-bytes-de-teste";
    assert!(
        h.dav_put("Drive/e2e-planilha.xlsx", xlsx)
            .await
            .is_success(),
        "[fluxo 6 — preparo] upload da planilha falhou"
    );
    let share = h.create_share("Drive/e2e-planilha.xlsx", "24h").await;
    let slug = share["fuxico_slug"].as_str().unwrap().to_string();

    let res = h
        .client
        .get(format!("{}/{}/download", h.edge_base, slug))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::OK,
        "[fluxo 6 — download] borda não respondeu 200 no download da planilha"
    );
    assert_eq!(
        res.bytes().await.unwrap().as_ref(),
        xlsx,
        "[fluxo 6 — download] bytes baixados pela borda divergem do .xlsx no Mocambo"
    );
}

/// BLOQUEADO (declarado no ticket #86 e no spec): o render da
/// planilha na borda é do Fuxico real — `SpreadsheetRenderer` (PHP)
/// chama o binário `joaju-planilhas render` sobre os bytes do
/// stream. Sem runtime PHP nesta VM/CI (decisão da casa), o Fuxico
/// real não sobe e este passo não roda hermeticamente aqui. Falta:
/// um job com PHP + `joaju-planilhas` que suba o Fuxico real contra
/// este mesmo harness e assert o fragmento HTML renderizado.
#[tokio::test]
#[ignore = "bloqueado: render de planilha exige Fuxico real (PHP) + joaju-planilhas; ver docs/specs/86-e2e-ecossistema.md"]
async fn fluxo6_render_na_borda_bloqueado_sem_php() {
    panic!("bloqueado: sem PHP nesta VM/CI, o Fuxico real não sobe; render não exercitado");
}
