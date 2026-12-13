//! #64: gatilho de jardim — debounce de 15 min (configurável) sobre
//! alterações gravadas no servidor, via motor de pipelines existente.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use mocambo::pipelines::{note_server_change, PipelineMode, PipelinesConfig};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

async fn wait_for<F: FnMut() -> bool>(mut check: F, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    check()
}

#[test]
fn test_debounce_config_defaults_e_casamento_recursivo() {
    let cfg = PipelinesConfig::from_toml_str(
        r#"
[[pipelines]]
id = "jardim"
folder = "Base"
mode = "debounce"
endpoint = "http://127.0.0.1:9/rebuild"
"#,
    )
    .unwrap();
    let rule = &cfg.pipelines[0];
    assert_eq!(rule.mode, PipelineMode::Debounce);
    assert_eq!(rule.debounce_secs, 900, "padrão é 15 minutos");
    assert!(rule.command.is_none());

    // Recursivo, qualquer usuária.
    assert_eq!(
        cfg.match_debounce_rules("users/lumen/Base/nota.md").len(),
        1
    );
    assert_eq!(
        cfg.match_debounce_rules("users/lisi/Base/sub/pasta/nota.md")
            .len(),
        1
    );
    // Fora da pasta, lixo temporário e .git não disparam.
    assert!(cfg
        .match_debounce_rules("users/lumen/Outra/nota.md")
        .is_empty());
    assert!(cfg
        .match_debounce_rules("users/lumen/BaseBase/nota.md")
        .is_empty());
    assert!(cfg
        .match_debounce_rules("users/lumen/Base/nota.md.tmp")
        .is_empty());
    assert!(cfg
        .match_debounce_rules("users/lumen/Base/.git/HEAD")
        .is_empty());
    assert!(cfg.match_debounce_rules("shared/x/Base/nota.md").is_empty());
    // Pasta de debounce não é caixa de entrada nem protegida.
    assert!(!cfg.is_pipeline_inbox_path("users/lumen/Base/nota.md"));
    assert!(!cfg.is_protected_dav_path("Base"));
}

#[test]
fn test_coalescencia_um_job_com_next_run_empurrado() {
    let temp = TempDir::new().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    let cfg = PipelinesConfig::from_toml_str(
        r#"
[[pipelines]]
id = "jardim"
folder = "Base"
mode = "debounce"
debounce_secs = 900
endpoint = "http://127.0.0.1:9/rebuild"
"#,
    )
    .unwrap();

    note_server_change(&db, &cfg, "users/lumen/Base/a.md", None);
    let jobs = db.list_pipeline_jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    let first_next = jobs[0].next_run_at;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert!(
        first_next >= now_ms + 899_000 && first_next <= now_ms + 901_000,
        "next_run_at deve ser agora+900s: {first_next} vs {now_ms}"
    );

    std::thread::sleep(Duration::from_millis(30));
    note_server_change(&db, &cfg, "users/lumen/Base/b.md", None);
    let jobs = db.list_pipeline_jobs().unwrap();
    assert_eq!(jobs.len(), 1, "alterações coalescem num job só");
    assert!(jobs[0].next_run_at > first_next, "silêncio reinicia");
    assert_eq!(jobs[0].source_path, "users/lumen/Base/b.md");
    assert_eq!(jobs[0].status, "pending");
}

async fn spawn_receiver(status: StatusCode) -> (String, Arc<Mutex<Vec<Value>>>) {
    let received = Arc::new(Mutex::new(Vec::new()));
    let sink = received.clone();
    let app = Router::new().route(
        "/rebuild",
        post(move |Json(payload): Json<Value>| {
            let sink = sink.clone();
            async move {
                sink.lock().unwrap().push(payload);
                status
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/rebuild"), received)
}

async fn dav(app: &Router, method: &str, uri: &str, body: &'static str) -> StatusCode {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("Remote-User", "lumen")
        .body(Body::from(body))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn test_webdav_put_dispara_webhook_uma_vez_apos_silencio() {
    let (endpoint, received) = spawn_receiver(StatusCode::OK).await;
    let temp = TempDir::new().unwrap();
    let mut config = Config::new_for_test(temp.path());
    config.pipelines = PipelinesConfig::from_toml_str(&format!(
        r#"
[[pipelines]]
id = "jardim"
folder = "Base"
mode = "debounce"
debounce_secs = 2
endpoint = "{endpoint}"
"#
    ))
    .unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    // auto_create provisiona Base/ na primeira requisição.
    assert!(dav(&app, "PROPFIND", "/dav/", "").await.is_success());
    assert!(dav(&app, "PUT", "/dav/Base/nota.md", "# oi")
        .await
        .is_success());
    // Segunda alteração dentro da janela empurra o disparo.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(dav(&app, "PUT", "/dav/Base/outra.md", "# de novo")
        .await
        .is_success());
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert!(
        received.lock().unwrap().is_empty(),
        "não pode disparar antes do silêncio completo"
    );

    let fired = wait_for(
        || !received.lock().unwrap().is_empty(),
        Duration::from_secs(5),
    )
    .await;
    assert!(fired, "webhook deve disparar após o silêncio");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let payloads = received.lock().unwrap().clone();
    assert_eq!(payloads.len(), 1, "uma montagem por janela de silêncio");
    assert_eq!(payloads[0]["event"], json!("folder_quiet"));
    assert_eq!(payloads[0]["pipeline_id"], json!("jardim"));
    assert_eq!(payloads[0]["user_id"], json!("lumen"));
    assert_eq!(payloads[0]["folder"], json!("Base"));
    let jobs = db.list_pipeline_jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].status, "completed");
    // Arquivo continua no lugar e registrado normalmente.
    assert!(config.user_dir("lumen").join("Base/nota.md").is_file());
}

#[tokio::test]
async fn test_delete_dispara_e_falha_nao_quarentena_fonte() {
    let (endpoint, received) = spawn_receiver(StatusCode::INTERNAL_SERVER_ERROR).await;
    let temp = TempDir::new().unwrap();
    let mut config = Config::new_for_test(temp.path());
    config.pipelines = PipelinesConfig::from_toml_str(&format!(
        r#"
[[pipelines]]
id = "jardim"
folder = "Base"
mode = "debounce"
debounce_secs = 1
endpoint = "{endpoint}"
max_attempts = 1
"#
    ))
    .unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    // auto_create provisiona Base/ na primeira requisição.
    assert!(dav(&app, "PROPFIND", "/dav/", "").await.is_success());
    assert!(dav(&app, "PUT", "/dav/Base/fica.md", "fica")
        .await
        .is_success());
    assert!(dav(&app, "PUT", "/dav/Base/sai.md", "sai")
        .await
        .is_success());
    assert!(dav(&app, "DELETE", "/dav/Base/sai.md", "")
        .await
        .is_success());

    let failed = wait_for(
        || {
            db.list_pipeline_jobs()
                .map(|j| j.iter().any(|job| job.status == "failed"))
                .unwrap_or(false)
        },
        Duration::from_secs(6),
    )
    .await;
    assert!(failed, "job deve falhar após esgotar tentativas");
    assert!(!received.lock().unwrap().is_empty());
    // Sem quarentena: a base é a fonte da verdade, nada se move.
    assert!(config.user_dir("lumen").join("Base/fica.md").is_file());
    assert!(!config.user_dir("lumen").join("Base/erro").exists());
}

#[tokio::test]
async fn test_modo_comando_recebe_ambiente_e_pasta() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("disparou.txt");
    let mut config = Config::new_for_test(temp.path());
    config.pipelines = PipelinesConfig::from_toml_str(&format!(
        r#"
[[pipelines]]
id = "jardim"
folder = "Base"
mode = "debounce"
debounce_secs = 1
command = ["sh", "-c", "printf '%s|%s|%s' \"$MOCAMBO_PIPELINE_ID\" \"$MOCAMBO_USER_ID\" \"$MOCAMBO_SOURCE_PATH\" > {}"]
"#,
        marker.display()
    ))
    .unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    // auto_create provisiona Base/ na primeira requisição.
    assert!(dav(&app, "PROPFIND", "/dav/", "").await.is_success());
    assert!(dav(&app, "PUT", "/dav/Base/nota.md", "# oi")
        .await
        .is_success());

    let done = wait_for(|| marker.is_file(), Duration::from_secs(6)).await;
    assert!(done, "comando deve rodar após o silêncio");
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        "jardim|lumen|users/lumen/Base/nota.md"
    );
}
