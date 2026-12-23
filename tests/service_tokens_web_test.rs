// Contrato da administração web de tokens de serviço pós-#125
// (docs/dev/tokens-de-servico-web.md): as rotas e a página são as
// da crate cara-cracha (módulo tokens) sobre a MESMA loja da CLI,
// nas formas do contrato comum (nome/escopos/validade_dias),
// exibição única do token em claro, escopo por usuária, recusa de
// identidade de token de serviço, catálogo conferido contra os
// escopos reais e guarda de proxy confiável sobre os cabeçalhos
// Remote-*.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use mocambo::service_tokens::{hash_token, ServiceTokenScope};
use serde_json::Value;
use std::net::SocketAddr;
use tempfile::TempDir;
use tower::ServiceExt;

struct Fixture {
    _dir: TempDir,
    db: Database,
    app: axum::Router,
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let config = Config::new_for_test(dir.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config, db.clone()).await.unwrap();
    Fixture { _dir: dir, db, app }
}

async fn body_json(res: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn req_as(method: &str, uri: &str, user: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("Remote-User", user)
        .body(Body::empty())
        .unwrap()
}

fn create_req(user: &str, payload: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/api/service-tokens")
        .header("Remote-User", user)
        .header("Content-Type", "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap()
}

#[tokio::test]
async fn test_tokens_page_served_with_form_and_single_display_warning() {
    let fx = fixture().await;

    let res = fx
        .app
        .clone()
        .oneshot(req_as("GET", "/tokens", "lumen"))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Tokens de serviço"), "página sem o título");
    assert!(
        html.contains("/api/service-tokens"),
        "página não fala com a API de tokens"
    );
    assert!(
        html.contains("não será exibido de novo"),
        "página sem o aviso de exibição única"
    );
    // As opções de escopo nascem do catálogo do Mocambo.
    assert!(
        html.contains("value=\"read\"") && html.contains("value=\"rw\""),
        "página sem os escopos do catálogo"
    );

    // A página principal linka a de tokens, ao lado da de conflitos.
    let res = fx
        .app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body = axum::body::to_bytes(res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let home = String::from_utf8_lossy(&body);
    assert!(
        home.contains("href=\"/tokens\""),
        "home sem link pros tokens"
    );
}

#[tokio::test]
async fn test_create_list_revoke_flow_single_store_and_audit() {
    let fx = fixture().await;

    // Token semeado direto no banco (o mesmo gesto da CLI).
    let seed = fx
        .db
        .create_service_token("lumen", "semente-cli", ServiceTokenScope::Read, &[], None)
        .unwrap();

    // Criar pela web, na forma do contrato comum.
    let res = fx
        .app
        .clone()
        .oneshot(create_req(
            "lumen",
            serde_json::json!({"nome": "web-rw", "escopos": ["rw"], "validade_dias": 30}),
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let created = body_json(res).await;
    let raw = created["token"]
        .as_str()
        .expect("token em claro na criação")
        .to_string();
    assert!(raw.starts_with("moca_svc_"), "token fora do formato: {raw}");
    let id = created["id"].as_str().expect("id na criação").to_string();
    assert_eq!(created["escopos"], serde_json::json!(["rw"]));
    assert_eq!(created["dona"], "lumen");

    // O token criado verifica (a loja é a mesma da CLI).
    let verified = fx
        .db
        .verify_service_token(&raw)
        .expect("token web deve verificar no banco");
    assert_eq!(verified.user_id, "lumen");
    assert_eq!(verified.id, id);
    assert_eq!(verified.scope, ServiceTokenScope::Rw);

    // Listar pela web: os dois tokens, só metadados.
    let res = fx
        .app
        .clone()
        .oneshot(req_as("GET", "/api/service-tokens", "lumen"))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let list = body_json(res).await;
    let items = list.as_array().expect("lista é um array");
    let names: Vec<&str> = items.iter().filter_map(|t| t["nome"].as_str()).collect();
    assert!(
        names.contains(&"web-rw"),
        "lista sem o token web: {names:?}"
    );
    assert!(
        names.contains(&"semente-cli"),
        "lista sem o token da CLI (loja única): {names:?}"
    );
    let serialized = list.to_string();
    assert!(
        !serialized.contains(&raw),
        "listagem vazou o token em claro"
    );
    assert!(
        !serialized.contains(&seed.token),
        "listagem vazou o token da CLI em claro"
    );
    assert!(
        !serialized.contains(&hash_token(&raw)),
        "listagem vazou o hash do token"
    );
    for item in items {
        assert!(item.get("token").is_none(), "item da lista com campo token");
    }

    // Auditoria da criação registrada no trilho existente.
    let audit = fx.db.list_service_token_audit(&id).unwrap();
    assert!(
        audit
            .iter()
            .any(|e| e.route.contains("POST /api/service-tokens")),
        "criação web sem auditoria: {audit:?}"
    );

    // Revogar pela web.
    let res = fx
        .app
        .clone()
        .oneshot(req_as(
            "DELETE",
            &format!("/api/service-tokens/{id}"),
            "lumen",
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // O uso seguinte não verifica mais.
    assert!(
        fx.db.verify_service_token(&raw).is_none(),
        "token revogado pela web ainda verifica"
    );
    let infos = fx.db.list_service_tokens("lumen").unwrap();
    let info = infos
        .iter()
        .find(|t| t.id == id)
        .expect("token na lista do banco");
    assert!(info.revoked, "banco não marcou revogado");

    // Auditoria da revogação.
    let audit = fx.db.list_service_token_audit(&id).unwrap();
    assert!(
        audit
            .iter()
            .any(|e| e.route.contains("DELETE /api/service-tokens")),
        "revogação web sem auditoria: {audit:?}"
    );
}

#[tokio::test]
async fn test_create_validation_and_teto() {
    let fx = fixture().await;

    // Nome vazio é 400, com o código do núcleo.
    let res = fx
        .app
        .clone()
        .oneshot(create_req(
            "lumen",
            serde_json::json!({"nome": "  ", "escopos": ["read"], "validade_dias": 30}),
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let erro = body_json(res).await;
    assert_eq!(erro["erro"], "ERR_TOKEN_NOME_VAZIO");

    // Escopo fora do catálogo é 400.
    let res = fx
        .app
        .clone()
        .oneshot(create_req(
            "lumen",
            serde_json::json!({"nome": "x", "escopos": ["admin"], "validade_dias": 30}),
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Validade acima do teto do risco (365) é 400; zero idem.
    for dias in [366, 0] {
        let res = fx
            .app
            .clone()
            .oneshot(create_req(
                "lumen",
                serde_json::json!({"nome": "x", "escopos": ["read"], "validade_dias": dias}),
            ))
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::BAD_REQUEST,
            "validade_dias={dias} devia ser 400"
        );
    }

    // Sem validade_dias não há criação: o núcleo não tem default.
    let res = fx
        .app
        .clone()
        .oneshot(create_req(
            "lumen",
            serde_json::json!({"nome": "x", "escopos": ["read"]}),
        ))
        .await
        .unwrap();
    assert!(
        res.status().is_client_error(),
        "criação sem validade_dias devia falhar, foi {}",
        res.status()
    );
    assert_eq!(fx.db.list_service_tokens("lumen").unwrap().len(), 0);
}

#[tokio::test]
async fn test_catalog_matches_real_scopes() {
    let fx = fixture().await;

    let res = fx
        .app
        .clone()
        .oneshot(req_as("GET", "/api/service-tokens/catalog", "lumen"))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let catalogo = body_json(res).await;
    assert_eq!(catalogo["service"], "mocambo");
    let escopos = catalogo["escopos"].as_array().expect("escopos é array");
    let ids: Vec<&str> = escopos.iter().filter_map(|e| e["id"].as_str()).collect();
    assert_eq!(ids, vec!["read", "rw"], "catálogo fora dos escopos reais");
    let read = escopos.iter().find(|e| e["id"] == "read").unwrap();
    assert_eq!(read["risco"], "leitura");
    assert_eq!(read["restricoes"], serde_json::json!(["grupo"]));
    let rw = escopos.iter().find(|e| e["id"] == "rw").unwrap();
    assert_eq!(rw["risco"], "escrita");
    assert_eq!(rw["restricoes"], serde_json::json!(["grupo"]));

    // Sem sessão humana, o catálogo não responde.
    let res = fx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/service-tokens/catalog")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_admin_routes_refuse_service_token_identity() {
    let fx = fixture().await;
    let seed = fx
        .db
        .create_service_token("lumen", "porteiro", ServiceTokenScope::Rw, &[], None)
        .unwrap();
    let bearer = format!("Bearer {}", seed.token);

    for (method, uri) in [
        ("GET", "/api/service-tokens"),
        ("POST", "/api/service-tokens"),
        ("DELETE", "/api/service-tokens/qualquer"),
        ("GET", "/api/service-tokens/catalog"),
    ] {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("Authorization", &bearer);
        let body = if method == "POST" {
            builder = builder.header("Content-Type", "application/json");
            Body::from(
                serde_json::json!({"nome": "cunhado", "escopos": ["read"], "validade_dias": 30})
                    .to_string(),
            )
        } else {
            Body::empty()
        };
        let res = fx
            .app
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} com identidade-token devia ser 403, foi {}",
            res.status()
        );
    }

    // Token inválido nas rotas de gestão: 401, sem cair pra sessão.
    let res = fx
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/service-tokens")
                .header("Authorization", "Bearer moca_svc_lixo")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // E nenhum token foi cunhado pela tentativa.
    let infos = fx.db.list_service_tokens("lumen").unwrap();
    assert_eq!(infos.len(), 1, "token cunhou token: {infos:?}");
}

#[tokio::test]
async fn test_remote_user_from_untrusted_proxy_is_refused() {
    let fx = fixture().await;

    // Remote-User chegando de uma origem fora dos proxies
    // confiáveis: a guarda herdada do #110 recusa com 403, como o
    // extract_identity faz nas demais rotas.
    let mut req = req_as("GET", "/api/service-tokens", "lumen");
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(SocketAddr::from((
            [203, 0, 113, 9],
            44444,
        ))));
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::FORBIDDEN,
        "Remote-User de proxy não confiável devia ser 403"
    );
}

#[tokio::test]
async fn test_tokens_are_scoped_to_the_session_user() {
    let fx = fixture().await;
    let dela = fx
        .db
        .create_service_token("lumen", "da-lumen", ServiceTokenScope::Rw, &[], None)
        .unwrap();

    // Maria não vê os tokens da Lumen.
    let res = fx
        .app
        .clone()
        .oneshot(req_as("GET", "/api/service-tokens", "maria"))
        .await
        .unwrap();
    let list = body_json(res).await;
    assert_eq!(list.as_array().map(|a| a.len()), Some(0));

    // Nem revoga: id de outra usuária é 404, e o token segue válido.
    let res = fx
        .app
        .clone()
        .oneshot(req_as(
            "DELETE",
            &format!("/api/service-tokens/{}", dela.id),
            "maria",
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(
        fx.db.verify_service_token(&dela.token).is_some(),
        "revogação cruzada derrubou o token"
    );

    // Id inexistente da própria usuária também é 404.
    let res = fx
        .app
        .clone()
        .oneshot(req_as("DELETE", "/api/service-tokens/nao-existe", "lumen"))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_web_created_rw_token_authenticates_webdav_basic() {
    // Servidor real, no molde do windows_webdav_test (#63): o
    // WebClient só fala Basic, então a prova é HTTP de verdade.
    let dir = TempDir::new().unwrap();
    let mut config = Config::new_for_test(dir.path());
    config.require_auth = true;
    let db = Database::init(&config.db_path).unwrap();
    let user_root = config.user_dir("lumen");
    let app = create_app(config, db).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Criar pela rota web, com a identidade humana (Remote-User).
    let created: Value = http
        .post(format!("{base}/api/service-tokens"))
        .header("Remote-User", "lumen")
        .json(&serde_json::json!({"nome": "drive-windows", "escopos": ["rw"], "validade_dias": 30}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw = created["token"].as_str().unwrap().to_string();

    // O gesto do #63: token como senha Basic num PUT WebDAV.
    let content = "arquivo que subiu com o token criado na web";
    let res = http
        .put(format!("{base}/dav/via-token-web.txt"))
        .basic_auth("lumen", Some(&raw))
        .body(content)
        .send()
        .await
        .unwrap();
    assert!(
        res.status().is_success(),
        "PUT WebDAV com token web devia pousar, foi {}",
        res.status()
    );
    let on_disk = user_root.join("via-token-web.txt");
    assert_eq!(std::fs::read_to_string(&on_disk).unwrap(), content);
}
