//! Fase 4 do #115: a terceira via de identidade — Bearer OIDC
//! validado no userinfo da Authelia. Os testes definem o contrato:
//! identidade de pessoa quando o userinfo confirma; 401 fail-closed
//! em qualquer outro desfecho; porta desligada sem a configuração;
//! cache por token; auditoria dos acessos; e as duas vias antigas
//! (token de serviço e Remote-User) sem afrouxar.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use cafofo::app::create_app;
use cafofo::config::Config;
use cafofo::db::Database;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

/// Userinfo falso: mapa token → resposta, com contador de chamadas.
/// - `token-bom` → lumen, com grupos
/// - `token-sem-grupo` → maria, sem grupos
/// - `token-evil` → username inválido pra caminho
/// - qualquer outro → 401
async fn spawn_userinfo_falso() -> (SocketAddr, Arc<AtomicUsize>) {
    let chamadas = Arc::new(AtomicUsize::new(0));
    let contador = chamadas.clone();
    let app = Router::new().route(
        "/userinfo",
        get(move |headers: axum::http::HeaderMap| {
            let contador = contador.clone();
            async move {
                contador.fetch_add(1, Ordering::SeqCst);
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                match auth {
                    "Bearer token-bom" => (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "preferred_username": "lumen",
                            "groups": ["lldap_admin", "familia"]
                        })),
                    ),
                    "Bearer token-sem-grupo" => (
                        StatusCode::OK,
                        // Espelha a Authelia real: sem grupos é
                        // `null` explícito, não campo ausente.
                        Json(serde_json::json!({
                            "preferred_username": "maria",
                            "groups": null
                        })),
                    ),
                    "Bearer token-real" => (
                        StatusCode::OK,
                        // Payload literal do userinfo de produção
                        // da conta blau (sub anonimizado).
                        Json(serde_json::json!({
                            "email": "hi+blau@lumen.pink",
                            "email_verified": true,
                            "groups": null,
                            "name": "Blau",
                            "preferred_username": "blau",
                            "rat": 1798142853u64,
                            "sub": "00000000-0000-4000-8000-000000000000",
                            "updated_at": 1798143216u64
                        })),
                    ),
                    "Bearer token-evil" => (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "preferred_username": "../evil"
                        })),
                    ),
                    _ => (
                        StatusCode::UNAUTHORIZED,
                        Json(serde_json::json!({"error": "invalid_token"})),
                    ),
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, chamadas)
}

fn config_com_oidc(addr: SocketAddr) -> (TempDir, Config) {
    let temp_dir = TempDir::new().unwrap();
    let mut config = Config::new_for_test(temp_dir.path());
    config.oidc_userinfo_url = Some(format!("http://{addr}/userinfo"));
    config.oidc_cache_ttl_secs = 60;
    (temp_dir, config)
}

async fn put_dav(app: axum::Router, uri: &str, bearer: &str) -> StatusCode {
    let req = Request::builder()
        .method("PUT")
        .uri(uri)
        .header("Authorization", format!("Bearer {bearer}"))
        .body(Body::from("conteudo oidc"))
        .unwrap();
    app.oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn test_oidc_bearer_valido_vira_pessoa_e_opera() {
    let (addr, _chamadas) = spawn_userinfo_falso().await;
    let (_tmp, config) = config_com_oidc(addr);
    std::fs::create_dir_all(config.user_dir("lumen").join("zotero")).unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let status = put_dav(app, "/dav/zotero/paper.pdf", "token-bom").await;
    assert!(status.is_success(), "PUT com bearer OIDC: {status}");

    let file = db
        .get_file_by_storage_path("users/lumen/zotero/paper.pdf")
        .unwrap()
        .expect("arquivo indexado");
    assert_eq!(file.user_id, "lumen");
}

#[tokio::test]
async fn test_oidc_bearer_invalido_401_sem_fallback() {
    let (addr, _chamadas) = spawn_userinfo_falso().await;
    let (_tmp, config) = config_com_oidc(addr);
    // require_auth segue false: sem a via OIDC, o pedido cairia no
    // default e passaria. Com o bearer apresentado e recusado, é 401.
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let status = put_dav(app, "/dav/zotero/paper.pdf", "token-ruim").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_oidc_userinfo_fora_do_ar_401() {
    // Porta fechada: liga e derruba um listener pra ter um endereço morto.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let (_tmp, config) = config_com_oidc(addr);
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let status = put_dav(app, "/dav/zotero/paper.pdf", "token-bom").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_oidc_desligado_bearer_estranho_ignorado() {
    let temp_dir = TempDir::new().unwrap();
    let config = Config::new_for_test(temp_dir.path());
    std::fs::create_dir_all(config.user_dir("default").join("zotero")).unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    // Sem configuração OIDC, comportamento de hoje: o Bearer estranho
    // é ignorado e vale o fallback default (require_auth desligado).
    let status = put_dav(app, "/dav/zotero/paper.pdf", "qualquer").await;
    assert!(
        status.is_success(),
        "sem porta OIDC, vale o de hoje: {status}"
    );
}

#[tokio::test]
async fn test_oidc_cache_nao_repete_userinfo() {
    let (addr, chamadas) = spawn_userinfo_falso().await;
    let (_tmp, config) = config_com_oidc(addr);
    std::fs::create_dir_all(config.user_dir("lumen").join("zotero")).unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let s1 = put_dav(app.clone(), "/dav/zotero/um.pdf", "token-bom").await;
    let s2 = put_dav(app, "/dav/zotero/dois.pdf", "token-bom").await;
    assert!(s1.is_success() && s2.is_success());
    assert_eq!(
        chamadas.load(Ordering::SeqCst),
        1,
        "segunda requisição com o mesmo token vem do cache"
    );
}

#[tokio::test]
async fn test_oidc_grupos_null_da_authelia_real() {
    // A conta `blau` de produção não tem grupos e a Authelia
    // responde `"groups": null` — a porta tem que aceitar.
    let (addr, _chamadas) = spawn_userinfo_falso().await;
    let (_tmp, config) = config_com_oidc(addr);
    std::fs::create_dir_all(config.user_dir("maria").join("zotero")).unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let status = put_dav(app, "/dav/zotero/dela.pdf", "token-sem-grupo").await;
    assert!(status.is_success(), "grupos null autentica: {status}");
    let file = db
        .get_file_by_storage_path("users/maria/zotero/dela.pdf")
        .unwrap()
        .expect("arquivo da maria indexado");
    assert_eq!(file.user_id, "maria");
}

#[tokio::test]
async fn test_oidc_payload_real_da_producao() {
    let (addr, _chamadas) = spawn_userinfo_falso().await;
    let (_tmp, config) = config_com_oidc(addr);
    std::fs::create_dir_all(config.user_dir("blau").join("zotero")).unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let status = put_dav(app, "/dav/zotero/dela.pdf", "token-real").await;
    assert!(status.is_success(), "payload real autentica: {status}");
}

#[tokio::test]
async fn test_oidc_username_invalido_do_userinfo_401() {
    let (addr, _chamadas) = spawn_userinfo_falso().await;
    let (_tmp, config) = config_com_oidc(addr);
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let status = put_dav(app, "/dav/zotero/paper.pdf", "token-evil").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_oidc_pessoa_passa_onde_token_de_servico_nao_passa() {
    let (addr, _chamadas) = spawn_userinfo_falso().await;
    let (_tmp, config) = config_com_oidc(addr);
    std::fs::create_dir_all(config.user_dir("lumen").join("zotero")).unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    // Escrita WebDAV é onde o token `read` é recusado e a pessoa
    // passa: a identidade OIDC escreve como a usuária do userinfo.
    let status = put_dav(app.clone(), "/dav/zotero/da-pessoa.pdf", "token-bom").await;
    assert!(status.is_success(), "pessoa OIDC escreve: {status}");
    let file = db
        .get_file_by_storage_path("users/lumen/zotero/da-pessoa.pdf")
        .unwrap()
        .expect("arquivo da pessoa indexado");
    assert_eq!(file.user_id, "lumen");

    // Regressão: cria um token de serviço `read` (como pessoa,
    // Remote-User) e confere que ELE segue recusado na escrita.
    let create = Request::builder()
        .method("POST")
        .uri("/api/service-tokens")
        .header("content-type", "application/json")
        .header("Remote-User", "lumen")
        .body(Body::from(
            serde_json::json!({"nome": "regressao", "escopos": ["read"], "validade_dias": 30})
                .to_string(),
        ))
        .unwrap();
    let res = app.clone().oneshot(create).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED, "criação como pessoa");
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let criado: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let token = criado["token"].as_str().expect("token em claro na criação");

    let status = put_dav(app, "/dav/zotero/do-servico.pdf", token).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "token de serviço read segue recusado na escrita"
    );
}

#[tokio::test]
async fn test_oidc_auditoria_registra_acesso() {
    let (addr, _chamadas) = spawn_userinfo_falso().await;
    let (_tmp, config) = config_com_oidc(addr);
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let req = Request::builder()
        .method("GET")
        .uri("/api/files")
        .header("Authorization", "Bearer token-bom")
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let conn = rusqlite::Connection::open(&config.db_path).unwrap();
    let total: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM oidc_access_audit WHERE user_id = 'lumen'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(total, 1, "acesso OIDC auditado");
}
