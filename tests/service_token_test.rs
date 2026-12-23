use axum::body::Body;
use axum::http::{Request, StatusCode};
use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::{Database, SharePermission};
use mocambo::service_tokens::{ServiceTokenScope, SERVICE_TOKEN_PREFIX};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tower::ServiceExt;

fn sha256_hex(content: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content);
    hex::encode(hasher.finalize())
}

struct Fixture {
    _temp: TempDir,
    _config: Config,
    db: Database,
    app: axum::Router,
    token: String,
    token_id: String,
    blau_hash: String,
    lumen_hash: String,
}

async fn seed_file(
    config: &Config,
    db: &Database,
    user_id: &str,
    storage_path: &str,
    physical: std::path::PathBuf,
    content: &str,
) -> String {
    if let Some(parent) = physical.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&physical, content).unwrap();
    let hash = sha256_hex(content.as_bytes());
    let file_name = storage_path.rsplit('/').next().unwrap();
    db.record_file(
        user_id,
        storage_path,
        file_name,
        content.len() as i64,
        &hash,
        "text/plain",
    )
    .unwrap();
    let record = db
        .get_file_by_storage_path(storage_path)
        .unwrap()
        .expect("arquivo semeado deve existir");
    db.index_file_content(record.id, storage_path, file_name, content)
        .unwrap();
    let _ = config;
    hash
}

async fn fixture() -> Fixture {
    let temp = TempDir::new().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();

    let created = db
        .create_service_token("blau", "blau-leitura", ServiceTokenScope::Read, &[], None)
        .unwrap();

    let blau_content = "documento azul da blau sobre o mocambo";
    let blau_hash = seed_file(
        &config,
        &db,
        "blau",
        "users/blau/notas/azul.txt",
        config.user_dir("blau").join("notas/azul.txt"),
        blau_content,
    )
    .await;

    let lumen_content = "documento azul secreto da lumen";
    let lumen_hash = seed_file(
        &config,
        &db,
        "lumen",
        "users/lumen/notas/azul.txt",
        config.user_dir("lumen").join("notas/azul.txt"),
        lumen_content,
    )
    .await;

    db.create_shared_folder("cofre", "Cofre", "lumen").unwrap();
    db.grant_shared_folder_access("cofre", "user", "blau", SharePermission::Ro)
        .unwrap();
    seed_file(
        &config,
        &db,
        "lumen",
        "shared/cofre/azul.txt",
        config.shared_dir("cofre").join("azul.txt"),
        "documento azul compartilhado no cofre",
    )
    .await;

    let app = create_app(config.clone(), db.clone()).await.unwrap();

    Fixture {
        _temp: temp,
        _config: config,
        db,
        app,
        token: created.token,
        token_id: created.id,
        blau_hash,
        lumen_hash,
    }
}

async fn body_json(res: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[tokio::test]
async fn test_create_and_verify_service_token() {
    let temp = TempDir::new().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();

    let created = db
        .create_service_token(
            "blau",
            "blau-leitura",
            ServiceTokenScope::Read,
            &["leitoras".to_string()],
            None,
        )
        .unwrap();

    assert!(
        created.token.starts_with(SERVICE_TOKEN_PREFIX),
        "token deve ter prefixo {SERVICE_TOKEN_PREFIX}: {}",
        created.token
    );
    assert!(created.token.len() > SERVICE_TOKEN_PREFIX.len() + 32);

    let verified = db
        .verify_service_token(&created.token)
        .expect("token recém-criado deve verificar");
    assert_eq!(verified.id, created.id);
    assert_eq!(verified.user_id, "blau");
    assert_eq!(verified.scope, ServiceTokenScope::Read);
    assert_eq!(verified.groups, vec!["leitoras".to_string()]);

    assert!(db.verify_service_token("moca_svc_inexistente").is_none());
    assert!(db.verify_service_token("outro-formato").is_none());

    let listed = db.list_service_tokens("blau").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, created.id);
    assert_eq!(listed[0].name, "blau-leitura");
    assert!(!listed[0].revoked);
}

#[tokio::test]
async fn test_expired_and_revoked_token_do_not_verify() {
    let temp = TempDir::new().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();

    // Validade zero é recusada na criação pelo núcleo da crate
    // (#125): não existe token já-nascido expirado pela borda.
    assert!(
        db.create_service_token("blau", "invalido", ServiceTokenScope::Read, &[], Some(0))
            .is_err(),
        "criar com validade 0 devia ser recusado"
    );

    // Expiração: um token cuja validade passa deixa de verificar.
    let expired = db
        .create_service_token("blau", "expirado", ServiceTokenScope::Read, &[], None)
        .unwrap();
    {
        let conn = rusqlite::Connection::open(&config.db_path).unwrap();
        conn.execute(
            "UPDATE cara_cracha_tokens SET expira_em = 1 WHERE id = ?1",
            rusqlite::params![expired.id],
        )
        .unwrap();
    }
    assert!(
        db.verify_service_token(&expired.token).is_none(),
        "token expirado não pode verificar"
    );

    let created = db
        .create_service_token("blau", "revogavel", ServiceTokenScope::Read, &[], None)
        .unwrap();
    assert!(db.verify_service_token(&created.token).is_some());

    let revoked = db.revoke_service_token("blau", &created.id).unwrap();
    assert!(revoked);
    assert!(
        db.verify_service_token(&created.token).is_none(),
        "token revogado não pode verificar"
    );

    let listed = db.list_service_tokens("blau").unwrap();
    let info = listed.iter().find(|t| t.id == created.id).unwrap();
    assert!(info.revoked);
}

#[tokio::test]
async fn test_create_above_teto_is_refused() {
    // Regra comum 4 via núcleo da crate (#125): leitura/escrita
    // têm teto de 365 dias; a borda (aqui, a Database) propaga a
    // recusa em vez de cunhar token acima do teto.
    let temp = TempDir::new().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();

    assert!(
        db.create_service_token("blau", "longo", ServiceTokenScope::Rw, &[], Some(366))
            .is_err(),
        "criar com 366 dias devia ser recusado pelo teto"
    );
    assert!(db.list_service_tokens("blau").unwrap().is_empty());
}

#[tokio::test]
async fn test_legacy_tokens_migrate_on_init() {
    // Migração zero do #125: um banco só com as tabelas legadas do
    // #49/#110 (service_tokens/service_token_audit) e tokens vivos
    // nelas. Ao abrir com o código novo, os tokens passam a viver
    // na loja da crate e seguem válidos — mesmo valor, escopo e
    // grupos — e a abertura seguinte não duplica nada.
    use mocambo::service_tokens::hash_token;

    let temp = TempDir::new().unwrap();
    let config = Config::new_for_test(temp.path());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    let legado_claro = "moca_svc_tokenlegado0123456789abcdef0123456789abcdef01234567";
    let revogado_claro = "moca_svc_tokenrevogado0123456789abcdef0123456789abcdef012345";
    {
        let conn = rusqlite::Connection::open(&config.db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE service_tokens (
                 id TEXT PRIMARY KEY,
                 user_id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 scope TEXT NOT NULL,
                 groups TEXT NOT NULL DEFAULT '',
                 token_hash TEXT NOT NULL UNIQUE,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 revoked INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE service_token_audit (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 token_id TEXT NOT NULL,
                 route TEXT NOT NULL,
                 target TEXT,
                 created_at INTEGER NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO service_tokens
                 (id, user_id, name, scope, groups, token_hash, created_at, expires_at, revoked)
             VALUES ('legado1', 'blau', 'legado', 'rw', 'leitoras,admins', ?1, ?2, ?3, 0)",
            rusqlite::params![hash_token(legado_claro), now - 1000, now + 86_400],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO service_tokens
                 (id, user_id, name, scope, groups, token_hash, created_at, expires_at, revoked)
             VALUES ('legado2', 'blau', 'legado-revogado', 'read', '', ?1, ?2, ?3, 1)",
            rusqlite::params![hash_token(revogado_claro), now - 1000, now + 86_400],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO service_token_audit (token_id, route, target, created_at)
             VALUES ('legado1', 'GET /api/files', 'users/blau/x.txt', ?1)",
            rusqlite::params![now - 500],
        )
        .unwrap();
    }

    let db = Database::init(&config.db_path).unwrap();
    let verified = db
        .verify_service_token(legado_claro)
        .expect("token legado deve seguir válido após a troca");
    assert_eq!(verified.id, "legado1");
    assert_eq!(verified.user_id, "blau");
    assert_eq!(verified.scope, ServiceTokenScope::Rw);
    assert_eq!(
        verified.groups,
        vec!["leitoras".to_string(), "admins".to_string()],
        "grupos do legado viram restrições do tipo grupo"
    );
    assert!(
        db.verify_service_token(revogado_claro).is_none(),
        "token legado revogado não pode renascer na migração"
    );

    let listed = db.list_service_tokens("blau").unwrap();
    assert_eq!(listed.len(), 2, "os dois legados listados: {listed:?}");
    let audit = db.list_service_token_audit("legado1").unwrap();
    assert!(
        audit.iter().any(|e| e.route == "GET /api/files"),
        "auditoria legada copiada: {audit:?}"
    );

    // Reabrir não duplica nem ressuscita nada.
    let db2 = Database::init(&config.db_path).unwrap();
    assert_eq!(db2.list_service_tokens("blau").unwrap().len(), 2);
    assert!(db2.verify_service_token(legado_claro).is_some());
    assert!(db2.verify_service_token(revogado_claro).is_none());
}

#[tokio::test]
async fn test_listed_info_maps_scope_and_groups_faithfully() {
    // ph7 do #125: a mutação trocou `==` por `!=` nas duas
    // comparações de `para_info` (src/tokens.rs) e nenhum teste
    // percebeu — a listagem não tinha os campos conferidos. Este
    // teste fixa os dois lados: escopo read lista como Read e rw
    // como Rw; restrição que não é do tipo grupo NÃO entra na
    // lista de grupos da CLI.
    use cara_cracha::tokens::{Restricao, TipoRestricao};

    let temp = TempDir::new().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();

    db.create_service_token("blau", "so-le", ServiceTokenScope::Read, &[], None)
        .unwrap();
    db.create_service_token(
        "blau",
        "le-e-escreve",
        ServiceTokenScope::Rw,
        &["leitoras".to_string()],
        None,
    )
    .unwrap();

    let listed = db.list_service_tokens("blau").unwrap();
    let por_nome = |nome: &str| {
        listed
            .iter()
            .find(|t| t.name == nome)
            .unwrap_or_else(|| panic!("token {nome} na listagem: {listed:?}"))
    };
    assert_eq!(por_nome("so-le").scope, ServiceTokenScope::Read);
    assert_eq!(por_nome("le-e-escreve").scope, ServiceTokenScope::Rw);
    assert_eq!(
        por_nome("le-e-escreve").groups,
        vec!["leitoras".to_string()]
    );

    // O filtro de grupos de `para_info`, direto no tradutor: o
    // catálogo do Mocambo só aceita restrição do tipo grupo, então
    // um token com restrição de recurso não nasce pelo serviço —
    // mas se um dia a loja tiver um (outra origem, catálogo
    // ampliado), ele não pode vazar pra lista de grupos da CLI.
    use cara_cracha::tokens::InfoToken;
    let info = InfoToken {
        id: "abc".to_string(),
        dona: "blau".to_string(),
        nome: "com-recurso".to_string(),
        escopos: vec!["read".to_string()],
        restricoes: vec![
            Restricao {
                tipo: TipoRestricao::Grupo,
                valor: "editoras".to_string(),
            },
            Restricao {
                tipo: TipoRestricao::Recurso,
                valor: "pasta/protegida".to_string(),
            },
        ],
        criado_em: 1,
        expira_em: 2,
        ultimo_uso: None,
        revogado: false,
    };
    let traduzido = mocambo::tokens::para_info(&info);
    assert_eq!(traduzido.scope, ServiceTokenScope::Read);
    assert_eq!(
        traduzido.groups,
        vec!["editoras".to_string()],
        "restrição de recurso não é grupo"
    );
}

#[test]
fn test_migrar_legado_counts_only_newly_migrated() {
    // ph7 do #125, segundo sobrevivente: a rodada escopada em
    // src/tokens.rs trocou `migrados += 1` por `*=` em
    // `migrar_legado` e o contador ficou em 0 pra sempre sem
    // nenhum teste perceber — ninguém conferia o retorno da
    // função. Este teste fixa a contagem: migra os válidos,
    // pula o de escopo desconhecido e, na segunda passada,
    // não remigra nada.
    use cara_cracha::tokens::sqlite::LojaSqlite;

    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("legado.db");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE service_tokens (
                 id TEXT PRIMARY KEY,
                 user_id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 scope TEXT NOT NULL,
                 groups TEXT NOT NULL DEFAULT '',
                 token_hash TEXT NOT NULL UNIQUE,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 revoked INTEGER NOT NULL DEFAULT 0
             );",
        )
        .unwrap();
        for (id, scope) in [("t1", "rw"), ("t2", "read"), ("t3", "admin")] {
            conn.execute(
                "INSERT INTO service_tokens
                     (id, user_id, name, scope, groups, token_hash, created_at, expires_at, revoked)
                 VALUES (?1, 'blau', ?1, ?2, '', ?3, ?4, ?5, 0)",
                rusqlite::params![id, scope, format!("hash-{id}"), now - 100, now + 86_400],
            )
            .unwrap();
        }
    }

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let mut loja = LojaSqlite::abrir(&db_path).unwrap();
    assert_eq!(
        mocambo::tokens::migrar_legado(&conn, &mut loja).unwrap(),
        2,
        "dois tokens válidos migram; o de escopo desconhecido é pulado"
    );
    assert_eq!(
        mocambo::tokens::migrar_legado(&conn, &mut loja).unwrap(),
        0,
        "segunda passada é idempotente: nada remigra"
    );
}

#[tokio::test]
async fn test_search_with_service_token_respects_scope() {
    let fx = fixture().await;

    let req = Request::builder()
        .method("GET")
        .uri("/api/search?q=azul")
        .header("Authorization", format!("Bearer {}", fx.token))
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let data = body_json(res).await;
    assert_eq!(
        data["total"], 2,
        "busca da blau deve achar o arquivo dela e o compartilhado, não o da lumen: {data}"
    );
    let paths: Vec<&str> = data["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["storage_path"].as_str())
        .collect();
    assert!(paths.contains(&"users/blau/notas/azul.txt"));
    assert!(paths.contains(&"shared/cofre/azul.txt"));
    assert!(!paths.contains(&"users/lumen/notas/azul.txt"));
}

#[tokio::test]
async fn test_raw_and_check_with_service_token() {
    let fx = fixture().await;

    // Raw do próprio arquivo: 200
    let req = Request::builder()
        .method("GET")
        .uri("/raw/notas/azul.txt")
        .header("Authorization", format!("Bearer {}", fx.token))
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // Check do próprio hash: 200
    let req = Request::builder()
        .method("GET")
        .uri(format!("/api/files/check/{}", fx.blau_hash))
        .header("Authorization", format!("Bearer {}", fx.token))
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // Check do hash da lumen, fora do escopo: 404, sem vazar existência
    let req = Request::builder()
        .method("GET")
        .uri(format!("/api/files/check/{}", fx.lumen_hash))
        .header("Authorization", format!("Bearer {}", fx.token))
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_invalid_service_token_is_401_without_fallback() {
    let fx = fixture().await;

    for uri in ["/api/search?q=azul", "/raw/notas/azul.txt", "/api/files"] {
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .header("Authorization", "Bearer moca_svc_tokeninvalido")
            .body(Body::empty())
            .unwrap();
        let res = fx.app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::UNAUTHORIZED,
            "token inválido em {uri} deve ser 401, sem fallback anônimo"
        );
    }
}

#[tokio::test]
async fn test_write_routes_reject_service_token_with_403() {
    let fx = fixture().await;
    let auth = format!("Bearer {}", fx.token);

    // Dedup (escrita)
    let payload = json!({
        "sha256": fx.blau_hash,
        "storage_path": "/dav/Drive/copia.txt",
        "file_name": "copia.txt"
    });
    let req = Request::builder()
        .method("POST")
        .uri("/api/files/dedup")
        .header("content-type", "application/json")
        .header("Authorization", &auth)
        .body(Body::from(serde_json::to_vec(&payload).unwrap()))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "dedup com token read");

    // Criar share (escrita)
    let payload = json!({ "storage_path": "users/blau/notas/azul.txt" });
    let req = Request::builder()
        .method("POST")
        .uri("/api/shares")
        .header("content-type", "application/json")
        .header("Authorization", &auth)
        .body(Body::from(serde_json::to_vec(&payload).unwrap()))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "share com token read");

    // Criar pasta compartilhada (escrita)
    let payload = json!({ "slug": "nova", "display_name": "Nova" });
    let req = Request::builder()
        .method("POST")
        .uri("/api/shared-folders")
        .header("content-type", "application/json")
        .header("Authorization", &auth)
        .body(Body::from(serde_json::to_vec(&payload).unwrap()))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::FORBIDDEN,
        "shared-folder com token read"
    );

    // WebDAV PUT (escrita, fora do escopo read)
    let req = Request::builder()
        .method("PUT")
        .uri("/dav/notas/novo.txt")
        .header("Authorization", &auth)
        .body(Body::from("tentativa de escrita"))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "WebDAV com token read");

    // S3 PUT (escrita, fora do escopo read)
    let req = Request::builder()
        .method("PUT")
        .uri("/s3/bucket/chave.txt")
        .header("Authorization", &auth)
        .body(Body::from("tentativa de escrita"))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "S3 com token read");
}

#[tokio::test]
async fn test_service_token_access_is_audited() {
    let fx = fixture().await;

    let req = Request::builder()
        .method("GET")
        .uri("/api/search?q=azul")
        .header("Authorization", format!("Bearer {}", fx.token))
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let req = Request::builder()
        .method("GET")
        .uri("/raw/notas/azul.txt")
        .header("Authorization", format!("Bearer {}", fx.token))
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let audit = fx.db.list_service_token_audit(&fx.token_id).unwrap();
    assert!(
        audit.len() >= 2,
        "acessos com token devem ser auditados: {audit:?}"
    );
    assert!(audit.iter().any(|e| e.route.contains("search")));
    assert!(audit.iter().any(|e| e.route.contains("raw")));
    for entry in &audit {
        assert!(
            !entry.route.contains(&fx.token)
                && !entry.target.as_deref().unwrap_or("").contains(&fx.token),
            "auditoria nunca pode conter o token"
        );
    }
}

#[tokio::test]
async fn test_no_token_behavior_unchanged_with_require_auth() {
    // Rotas que antes não extraíam identidade (check, sources, S3, revoke
    // de share) mantêm o comportamento sem token mesmo com require_auth:
    // a guarda do token de serviço só age quando o token é apresentado.
    let temp = TempDir::new().unwrap();
    let mut config = Config::new_for_test(temp.path());
    config.require_auth = true;
    let db = Database::init(&config.db_path).unwrap();

    let content = "documento azul sem token";
    let hash = seed_file(
        &config,
        &db,
        "lumen",
        "users/lumen/notas/azul.txt",
        config.user_dir("lumen").join("notas/azul.txt"),
        content,
    )
    .await;

    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let req = Request::builder()
        .method("GET")
        .uri(format!("/api/files/check/{hash}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "check sem token");

    let req = Request::builder()
        .method("GET")
        .uri("/api/files/sources")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "sources sem token");

    let req = Request::builder()
        .method("PUT")
        .uri("/s3/bucket/chave.txt")
        .body(Body::from("conteudo s3"))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "S3 PUT sem token");

    let req = Request::builder()
        .method("DELETE")
        .uri("/api/shares/token-inexistente")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::NOT_FOUND,
        "revoke share sem token"
    );

    // Com token inválido apresentado, continua fail-closed.
    let req = Request::builder()
        .method("GET")
        .uri(format!("/api/files/check/{hash}"))
        .header("Authorization", "Bearer moca_svc_tokeninvalido")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::UNAUTHORIZED,
        "check com token inválido"
    );
}

// --- Escopo rw (ticket #51) ---

async fn rw_token(fx: &Fixture) -> String {
    fx.db
        .create_service_token("blau", "blau-rw", ServiceTokenScope::Rw, &[], None)
        .unwrap()
        .token
}

#[tokio::test]
async fn test_rw_token_verifies_with_rw_scope() {
    let fx = fixture().await;
    let token = rw_token(&fx).await;
    let verified = fx.db.verify_service_token(&token).unwrap();
    assert_eq!(verified.scope, ServiceTokenScope::Rw);
    assert_eq!(
        "rw".parse::<ServiceTokenScope>().unwrap(),
        ServiceTokenScope::Rw
    );
}

#[tokio::test]
async fn test_webdav_write_with_rw_token() {
    let fx = fixture().await;
    let auth = format!("Bearer {}", rw_token(&fx).await);

    let req = Request::builder()
        .method("PUT")
        .uri("/dav/notas/novo.txt")
        .header("Authorization", &auth)
        .body(Body::from("escrito pela blau"))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert!(
        res.status().is_success(),
        "PUT WebDAV com token rw: {}",
        res.status()
    );

    let req = Request::builder()
        .method("GET")
        .uri("/raw/notas/novo.txt")
        .header("Authorization", &auth)
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"escrito pela blau");

    let req = Request::builder()
        .method("DELETE")
        .uri("/dav/notas/novo.txt")
        .header("Authorization", &auth)
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert!(
        res.status().is_success(),
        "DELETE WebDAV com token rw: {}",
        res.status()
    );
}

#[tokio::test]
async fn test_webdav_write_in_ro_shared_folder_is_refused() {
    let fx = fixture().await;
    let auth = format!("Bearer {}", rw_token(&fx).await);

    // "cofre" é compartilhada com a blau em modo ro na fixture.
    let req = Request::builder()
        .method("PUT")
        .uri("/dav/Compartilhados/cofre/invasao.txt")
        .header("Authorization", &auth)
        .body(Body::from("nao deveria gravar"))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::FORBIDDEN,
        "PUT em pasta ro com token rw deve ser recusado"
    );
}

#[tokio::test]
async fn test_api_writes_with_rw_token() {
    let fx = fixture().await;
    let auth = format!("Bearer {}", rw_token(&fx).await);

    // Dedup no próprio espaço
    let payload = json!({
        "sha256": fx.blau_hash,
        "storage_path": "/dav/notas/copia.txt",
        "file_name": "copia.txt"
    });
    let req = Request::builder()
        .method("POST")
        .uri("/api/files/dedup")
        .header("content-type", "application/json")
        .header("Authorization", &auth)
        .body(Body::from(serde_json::to_vec(&payload).unwrap()))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED, "dedup com token rw");

    // Criar pasta compartilhada
    let payload = json!({ "slug": "da-blau", "display_name": "Da Blau" });
    let req = Request::builder()
        .method("POST")
        .uri("/api/shared-folders")
        .header("content-type", "application/json")
        .header("Authorization", &auth)
        .body(Body::from(serde_json::to_vec(&payload).unwrap()))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::CREATED,
        "criar pasta compartilhada com token rw"
    );

    // Grant de ACL na pasta recém-criada (blau é dona rw)
    let payload = json!({
        "subject_type": "user",
        "subject_id": "lumen",
        "permission": "ro"
    });
    let req = Request::builder()
        .method("POST")
        .uri("/api/shared-folders/da-blau/acl")
        .header("content-type", "application/json")
        .header("Authorization", &auth)
        .body(Body::from(serde_json::to_vec(&payload).unwrap()))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "grant ACL com token rw");

    // Listar compartilhadas
    let req = Request::builder()
        .method("GET")
        .uri("/api/shared-folders")
        .header("Authorization", &auth)
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "listar com token rw");
    let data = body_json(res).await;
    let slugs: Vec<&str> = data
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["slug"].as_str())
        .collect();
    assert!(slugs.contains(&"cofre"));
    assert!(slugs.contains(&"da-blau"));
}

#[tokio::test]
async fn test_revoke_share_with_rw_token_respects_owner() {
    let fx = fixture().await;
    let auth = format!("Bearer {}", rw_token(&fx).await);

    let mk_share = |id: &str, token: &str, owner: &str| mocambo::db::ShareRecord {
        id: id.to_string(),
        token: token.to_string(),
        user_id: owner.to_string(),
        storage_path: format!("users/{owner}/notas/azul.txt"),
        fuxico_slug: format!("slug-{id}"),
        fuxico_url: format!("https://fuxico.exemplo/{id}"),
        created_at: 0,
        expires_at: None,
        status: "active".to_string(),
    };
    fx.db
        .create_share(&mk_share("share-blau", "moca_tok_blau", "blau"))
        .unwrap();
    fx.db
        .create_share(&mk_share("share-lumen", "moca_tok_lumen", "lumen"))
        .unwrap();

    let req = Request::builder()
        .method("DELETE")
        .uri("/api/shares/moca_tok_lumen")
        .header("Authorization", &auth)
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::FORBIDDEN,
        "revogar share de outra usuária com token rw"
    );

    let req = Request::builder()
        .method("DELETE")
        .uri("/api/shares/moca_tok_blau")
        .header("Authorization", &auth)
        .body(Body::empty())
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "revogar share própria com token rw"
    );
}

#[tokio::test]
async fn test_s3_still_refuses_rw_token() {
    let fx = fixture().await;
    let auth = format!("Bearer {}", rw_token(&fx).await);

    let req = Request::builder()
        .method("PUT")
        .uri("/s3/bucket/chave.txt")
        .header("Authorization", &auth)
        .body(Body::from("tentativa s3"))
        .unwrap();
    let res = fx.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "S3 com token rw");
}
