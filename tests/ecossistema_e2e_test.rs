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
//!   (`SpreadsheetRenderer` + binário `joaju-planilhas`). Contra o
//!   dublê, só o download íntegro roda; o render de verdade está na
//!   rodada de borda real abaixo.
//!
//! Rodada de borda real (opt-in, fora da CI comum): os testes
//! `fluxo2_share_borda_real_*` e `fluxo6_render_na_borda_real`
//! sobem o Fuxico PHP de verdade (`php -S` sobre o clone do Fuxico)
//! apontado para o binário `joaju-planilhas` da release, via
//! variáveis de ambiente nomeadas no spec do #86. Ficam
//! `#[ignore]` para a CI seguir leve e hermética; rodam local com
//! `cargo test --test ecossistema_e2e_test -- --ignored` e as
//! variáveis `FUXICO_E2E_PHP`, `FUXICO_E2E_DIR` e
//! `FUXICO_E2E_PLANILHA_BIN` presentes.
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

// ---------------------------------------------------------------------------
// Borda real (opt-in local) — Fuxico PHP de verdade + joaju-planilhas
//
// Os testes desta seção ficam #[ignore] para a CI comum seguir leve
// e hermética (sem PHP, sem clone vizinho). Rodam local, de forma
// reproduzível, com as variáveis:
//
//   FUXICO_E2E_PHP          caminho do binário PHP (Fuxico pede >= 8.2)
//   FUXICO_E2E_DIR          caminho do clone do Fuxico
//   FUXICO_E2E_PLANILHA_BIN caminho do binário joaju-planilhas (release)
//
//   FUXICO_E2E_PHP=... FUXICO_E2E_DIR=... FUXICO_E2E_PLANILHA_BIN=... \
//     cargo test --test ecossistema_e2e_test -- --ignored
//
// O harness sobe o Fuxico real com `php -S` e as variáveis que o
// próprio Fuxico aceita (FUXICO_MOCAMBO_SECRET,
// FUXICO_MOCAMBO_STREAM_BASE_URL, FUXICO_PLANILHA_BIN,
// FUXICO_DATA_DIR) — nenhum código do Fuxico é alterado para testar.
// ---------------------------------------------------------------------------

struct RealEdge {
    base: String,
    edge_base: String,
    client: reqwest::Client,
    #[allow(dead_code)]
    config: Config,
    db: Database,
    token: String,
    child: std::process::Child,
    _temp: TempDir,
}

impl Drop for RealEdge {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn real_edge_env() -> (String, String, String) {
    let get = |name: &str| {
        std::env::var(name).unwrap_or_else(|_| {
            panic!(
                "[borda real] variável {name} ausente: a rodada real exige \
                 FUXICO_E2E_PHP, FUXICO_E2E_DIR e FUXICO_E2E_PLANILHA_BIN; \
                 ver docs/specs/86-e2e-ecossistema.md"
            )
        })
    };
    (
        get("FUXICO_E2E_PHP"),
        get("FUXICO_E2E_DIR"),
        get("FUXICO_E2E_PLANILHA_BIN"),
    )
}

impl RealEdge {
    async fn new() -> Self {
        let (php, fuxico_dir, planilha_bin) = real_edge_env();
        let temp = TempDir::new().unwrap();

        // Listener do Mocambo primeiro: a URL dele é a base do
        // stream que o Fuxico valida e busca (FUXICO_MOCAMBO_STREAM_BASE_URL).
        let moca_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", moca_listener.local_addr().unwrap());

        // Porta efêmera para o Fuxico (bind + drop; corrida aceitável
        // em teste local opt-in).
        let fux_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let p = l.local_addr().unwrap().port();
            drop(l);
            p
        };
        let edge_base = format!("http://127.0.0.1:{fux_port}");

        let data_dir = temp.path().join("fuxico-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let log_path = temp.path().join("fuxico-server.log");
        let log_file = std::fs::File::create(&log_path).unwrap();
        let log_err = log_file.try_clone().unwrap();
        let mut child = std::process::Command::new(&php)
            .args([
                "-S",
                &format!("127.0.0.1:{fux_port}"),
                "-t",
                &fuxico_dir,
                &format!("{fuxico_dir}/index.php"),
            ])
            .env("FUXICO_DATA_DIR", &data_dir)
            .env("FUXICO_MOCAMBO_SECRET", VALIDATION_TOKEN)
            .env("FUXICO_MOCAMBO_STREAM_BASE_URL", &base)
            .env("FUXICO_PLANILHA_BIN", &planilha_bin)
            .env("FUXICO_BASE_URL", &edge_base)
            .env("PHP_CLI_SERVER_WORKERS", "4")
            .stdout(std::process::Stdio::from(log_file))
            .stderr(std::process::Stdio::from(log_err))
            .spawn()
            .unwrap_or_else(|e| panic!("[borda real] não consegui subir o PHP ({php}): {e}"));

        // Prontidão: qualquer resposta HTTP serve; processo morto, não.
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut ready = false;
        for _ in 0..100 {
            if let Some(status) = child.try_wait().unwrap() {
                let log = std::fs::read_to_string(&log_path).unwrap_or_default();
                panic!("[borda real] Fuxico morreu ao subir (status {status}):\n{log}");
            }
            if client.get(format!("{edge_base}/")).send().await.is_ok() {
                ready = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert!(
            ready,
            "[borda real] Fuxico real não respondeu em {edge_base}"
        );

        let mut config = Config::new_for_test(temp.path());
        config.fuxico_base_url = edge_base.clone();
        config.fuxico_validation_token = VALIDATION_TOKEN.to_string();
        config.mocambo_internal_url = base.clone();
        let db = Database::init(&config.db_path).unwrap();
        let created = db
            .create_service_token(
                "default",
                "e2e-ecossistema-real",
                ServiceTokenScope::Rw,
                &[],
                None,
            )
            .unwrap();
        let app = create_app(config.clone(), db.clone()).await.unwrap();
        tokio::spawn(async move {
            axum::serve(moca_listener, app).await.unwrap();
        });

        RealEdge {
            base,
            edge_base,
            client,
            config,
            db,
            token: created.token,
            child,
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
            "[borda real — criação] Mocambo recusou criar share de {storage_path} \
             contra o Fuxico real"
        );
        res.json().await.unwrap()
    }

    /// Registra um share direto na borda real (mesmo endpoint que o
    /// Mocambo usa), com ttl e expires_at desencontrados de
    /// propósito, para provar a regra do prazo mais curto no PHP.
    async fn direct_edge_share(&self, mocambo_token: &str, ttl: &str, expires_at: i64) -> String {
        let res = self
            .client
            .post(format!("{}/api/mocambo/share", self.edge_base))
            .header("x-mocambo-validation-token", VALIDATION_TOKEN)
            .json(&json!({
                "mocambo_token": mocambo_token,
                "mocambo_stream_url": format!(
                    "{}/api/internal/stream/{}",
                    self.base, mocambo_token
                ),
                "file_name": "e2e-relatorio-real.txt",
                "mime_type": "text/plain",
                "ttl": ttl,
                "expires_at": expires_at,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            reqwest::StatusCode::CREATED,
            "[borda real — registro direto] Fuxico real recusou share direto"
        );
        let body: Value = res.json().await.unwrap();
        body["slug"].as_str().unwrap().to_string()
    }

    async fn edge_get(&self, slug: &str) -> (reqwest::StatusCode, Vec<u8>) {
        let res = self
            .client
            .get(format!("{}/{}", self.edge_base, slug))
            .send()
            .await
            .unwrap();
        (res.status(), res.bytes().await.unwrap().to_vec())
    }

    /// Espera a página da borda morrer (404 do item expirado/apagado
    /// ou 410 de share revogado) e devolve o status final.
    async fn espera_pagina_morrer(&self, slug: &str) -> reqwest::StatusCode {
        for _ in 0..40 {
            let (status, _) = self.edge_get(slug).await;
            if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
                return status;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        let (status, _) = self.edge_get(slug).await;
        status
    }
}

// ---------------------------------------------------------------------------
// Fluxo 2 (borda real) — share via Fuxico PHP: stream, revogação e
// prazo mais curto provados contra o PHP, não contra o dublê.
// Origem: ADR-002; fuxico#64/#65; mocambo#86.
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "opt-in: exige FUXICO_E2E_PHP, FUXICO_E2E_DIR e FUXICO_E2E_PLANILHA_BIN; ver docs/specs/86-e2e-ecossistema.md"]
async fn fluxo2_share_borda_real_stream_revogacao_e_prazo_mais_curto() {
    let h = RealEdge::new().await;
    let content = b"relatorio e2e compartilhado pelo Fuxico real";
    assert!(
        h.dav_put("Drive/e2e-relatorio-real.txt", content)
            .await
            .is_success(),
        "[fluxo 2 real — preparo] upload do arquivo a compartilhar falhou"
    );

    // Passo 1: Mocambo cria o share chamando o Fuxico real.
    let share = h.create_share("Drive/e2e-relatorio-real.txt", "24h").await;
    let token = share["token"].as_str().unwrap().to_string();
    let slug = share["fuxico_slug"].as_str().unwrap().to_string();
    assert!(
        token.starts_with("moca_tok_"),
        "[fluxo 2 real — criação] token do Mocambo fora do formato esperado"
    );

    // Passo 2: stream pela borda real responde com os bytes do Mocambo.
    let (status, bytes) = h.edge_get(&slug).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "[fluxo 2 real — stream] página do Fuxico real não respondeu 200"
    );
    assert_eq!(
        bytes, content,
        "[fluxo 2 real — stream] bytes da borda real divergem do arquivo no Mocambo"
    );

    // Passo 3: prazo mais curto, direção expires_at do Mocambo:
    // registro direto na borda com ttl longo (30d) e expires_at
    // curto (agora + 3s) — a página tem de morrer pelo expires_at.
    let share2 = h.create_share("Drive/e2e-relatorio-real.txt", "24h").await;
    let token2 = share2["token"].as_str().unwrap().to_string();
    let slug_curto = h.direct_edge_share(&token2, "30d", now_unix() + 3).await;
    let (status, _) = h.edge_get(&slug_curto).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "[fluxo 2 real — prazo mais curto] página de vida curta não nasceu viva"
    );
    let status = h.espera_pagina_morrer(&slug_curto).await;
    assert_eq!(
        status,
        reqwest::StatusCode::NOT_FOUND,
        "[fluxo 2 real — prazo mais curto] Fuxico real ignorou o expires_at curto \
         do Mocambo (ttl da borda era 30d)"
    );

    // Passo 4: prazo mais curto, direção ttl da borda: expires_at
    // longo (agora + 1h) e ttl curto (3s) — a página morre pelo ttl.
    let share3 = h.create_share("Drive/e2e-relatorio-real.txt", "24h").await;
    let token3 = share3["token"].as_str().unwrap().to_string();
    let slug_ttl = h.direct_edge_share(&token3, "3s", now_unix() + 3600).await;
    let (status, _) = h.edge_get(&slug_ttl).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "[fluxo 2 real — prazo mais curto] página de ttl curto não nasceu viva"
    );
    let status = h.espera_pagina_morrer(&slug_ttl).await;
    assert_eq!(
        status,
        reqwest::StatusCode::NOT_FOUND,
        "[fluxo 2 real — prazo mais curto] Fuxico real ignorou o ttl curto da \
         borda (expires_at do Mocambo era +1h)"
    );

    // Passo 5: revogar no Mocambo derruba o stream (410) e a página
    // da borda real para de servir o conteúdo (404 do item apagado
    // pela revogação, ou 410 propagado do stream — os dois são a
    // proteção funcionando; o dublê devolvia sempre 410).
    let res = h
        .client
        .delete(format!("{}/api/shares/{}", h.base, token))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::OK,
        "[fluxo 2 real — revogação] DELETE /api/shares falhou"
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
        "[fluxo 2 real — revogação] stream interno não respondeu 410 após revogar"
    );
    let status = h.espera_pagina_morrer(&slug).await;
    assert!(
        status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE,
        "[fluxo 2 real — revogação] borda real continuou servindo após revogação \
         no Mocambo (status {status})"
    );

    // Passo 6: share expirado no Mocambo responde 410 no stream.
    h.db.create_share(&ShareRecord {
        id: "share_e2e_real_expirado".to_string(),
        token: "moca_tok_e2e_real_expirado".to_string(),
        user_id: "default".to_string(),
        storage_path: "users/default/Drive/e2e-relatorio-real.txt".to_string(),
        fuxico_slug: "e2e-real-expirado".to_string(),
        fuxico_url: "https://borda.e2e/e2e-real-expirado".to_string(),
        created_at: now_unix() - 7200,
        expires_at: Some(now_unix() - 3600),
        status: "active".to_string(),
    })
    .unwrap();
    let res = h
        .client
        .get(format!(
            "{}/api/internal/stream/moca_tok_e2e_real_expirado",
            h.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::GONE,
        "[fluxo 2 real — expiração] stream de share expirado não respondeu 410"
    );
}

// ---------------------------------------------------------------------------
// Fluxo 6 (borda real) — planilha compartilhada: render do Fuxico
// PHP via binário joaju-planilhas + download íntegro dos bytes.
// Origem: ADR-005; fuxico#67; mocambo#86. A fixture é um .xlsx
// mínimo de verdade (gerado uma vez, células conhecidas: "Item",
// "Qtd", "Caneta e2e", 3 e 1655.35 — que o render formata "1655,35").
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "opt-in: exige FUXICO_E2E_PHP, FUXICO_E2E_DIR e FUXICO_E2E_PLANILHA_BIN; ver docs/specs/86-e2e-ecossistema.md"]
async fn fluxo6_render_na_borda_real() {
    let h = RealEdge::new().await;
    let xlsx: &[u8] = include_bytes!("fixtures/e2e-planilha.xlsx");
    assert!(
        h.dav_put("Drive/e2e-planilha.xlsx", xlsx)
            .await
            .is_success(),
        "[fluxo 6 real — preparo] upload da planilha falhou"
    );
    let share = h.create_share("Drive/e2e-planilha.xlsx", "24h").await;
    let slug = share["fuxico_slug"].as_str().unwrap().to_string();

    // Passo 1: página da planilha no Fuxico real, com Accept de
    // navegador, traz o fragmento renderizado pelo joaju-planilhas.
    let res = h
        .client
        .get(format!("{}/{}", h.edge_base, slug))
        .header("Accept", "text/html")
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::OK,
        "[fluxo 6 real — render] página da planilha não respondeu 200"
    );
    let page = res.text().await.unwrap();
    assert!(
        page.contains("planilha-tabela"),
        "[fluxo 6 real — render] fragmento do joaju-planilhas não está na página \
         (degradou para pré-download?)"
    );
    assert!(
        page.contains("Caneta e2e"),
        "[fluxo 6 real — render] célula de texto da fixture não apareceu no render"
    );
    assert!(
        page.contains("1655,35"),
        "[fluxo 6 real — render] número da fixture não apareceu formatado em pt \
         (1655,35) no render"
    );

    // Passo 2: download pela borda real devolve os bytes íntegros.
    let res = h
        .client
        .get(format!("{}/{}?download=1", h.edge_base, slug))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        reqwest::StatusCode::OK,
        "[fluxo 6 real — download] borda real não respondeu 200 no download"
    );
    assert_eq!(
        res.bytes().await.unwrap().as_ref(),
        xlsx,
        "[fluxo 6 real — download] bytes baixados divergem do .xlsx no Mocambo"
    );
}
