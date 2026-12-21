use axum::body::Body;
use axum::http::{Request, StatusCode};
use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use std::fs;
use tempfile::TempDir;
use tower::ServiceExt;

#[tokio::test]
async fn test_web_ui_html_endpoint() {
    let temp_dir = TempDir::new().unwrap();
    let config = Config::new_for_test(temp_dir.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config, db).await.unwrap();

    // GET /
    let res = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(res.status(), StatusCode::OK);
    let content_type = res
        .headers()
        .get("content-type")
        .expect("content-type header")
        .to_str()
        .unwrap();
    assert!(content_type.contains("text/html"));

    let csp = res
        .headers()
        .get("content-security-policy")
        .expect("CSP header presente")
        .to_str()
        .unwrap();
    assert!(csp.contains("default-src"));

    let body = axum::body::to_bytes(res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body_str = String::from_utf8_lossy(&body);
    assert!(body_str.contains("Mocambo"));
    assert!(body_str.contains("id=\"search-input\""));
    assert!(body_str.contains("id=\"file-grid\""));

    // GET /ui
    let res_ui = app
        .oneshot(Request::builder().uri("/ui").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(res_ui.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_api_files_and_raw_streaming() {
    let temp_dir = TempDir::new().unwrap();
    let config = Config::new_for_test(temp_dir.path());
    let db = Database::init(&config.db_path).unwrap();

    // Criar arquivos e pastas de teste
    let user_root = config.user_dir("default");
    let subfolder = user_root.join("documentos");
    fs::create_dir_all(&subfolder).unwrap();
    fs::write(
        user_root.join("manifesto.txt"),
        b"Soberania de dados e privacidade",
    )
    .unwrap();
    fs::write(subfolder.join("relatorio.pdf"), b"%PDF-1.4 mock content").unwrap();

    let app = create_app(config, db).await.unwrap();

    // GET /api/files?path=/
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/files?path=/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(json.is_array());
    let list = json.as_array().unwrap();
    assert!(list
        .iter()
        .any(|item| item["name"] == "documentos" && item["is_dir"] == true));
    assert!(list
        .iter()
        .any(|item| item["name"] == "manifesto.txt" && item["is_dir"] == false));

    // GET /raw/manifesto.txt
    let res_raw = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/raw/manifesto.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(res_raw.status(), StatusCode::OK);
    let raw_bytes = axum::body::to_bytes(res_raw.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(raw_bytes.as_ref(), b"Soberania de dados e privacidade");

    // Path traversal block test
    let res_traversal = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/raw/../etc/passwd")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert!(
        res_traversal.status() == StatusCode::BAD_REQUEST
            || res_traversal.status() == StatusCode::FORBIDDEN
            || res_traversal.status() == StatusCode::NOT_FOUND
    );

    // Mutação: Pasta requisitada via raw streaming deve ser rejeitada com 403 Forbidden
    let res_dir_raw = app
        .oneshot(
            Request::builder()
                .uri("/raw/documentos")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(res_dir_raw.status(), StatusCode::FORBIDDEN);
}

// --- #95: metadados visíveis e preview de texto na navegação web ---

#[tokio::test]
async fn test_web_ui_mostra_metadados_completos_95() {
    let temp_dir = TempDir::new().unwrap();
    let config = Config::new_for_test(temp_dir.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config, db).await.unwrap();

    let res = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&body);

    // O cartão de cada item renderiza o "modificado em" que a API
    // já manda: campo modified formatado como data legível.
    assert!(
        html.contains("formatModified"),
        "a página deve formatar o modified dos itens (#95)"
    );
    assert!(
        html.contains("item.modified"),
        "o cartão deve usar item.modified (#95)"
    );
    assert!(
        html.contains("toLocaleString"),
        "a data de modificação deve ser legível (#95)"
    );
    // Download sempre à mão no modal, para qualquer tipo.
    assert!(
        html.contains("modal-download"),
        "o modal de preview deve oferecer download via /raw (#95)"
    );
}

#[tokio::test]
async fn test_web_ui_preview_de_texto_95() {
    let temp_dir = TempDir::new().unwrap();
    let config = Config::new_for_test(temp_dir.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config, db).await.unwrap();

    let res = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&body);

    // Preview simples de texto/Markdown: busca o conteúdo de /raw
    // como texto e mostra escapado num <pre>, sem interpretar HTML.
    assert!(
        html.contains("text/markdown"),
        "o preview deve reconhecer Markdown (#95)"
    );
    assert!(
        html.contains(".text()"),
        "o preview de texto busca o conteúdo de /raw como texto (#95)"
    );
    assert!(
        html.contains("<pre"),
        "o preview de texto mostra o conteúdo num <pre> escapado (#95)"
    );
}
