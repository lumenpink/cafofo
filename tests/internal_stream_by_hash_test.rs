use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use cafofo::app::create_app;
use cafofo::config::Config;
use cafofo::db::{Database, SharePermission};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tower::ServiceExt;

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[tokio::test]
async fn test_internal_by_hash_auth_and_validation() {
    let temp = TempDir::new().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let payload = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let hash = sha256_hex(payload);
    let put = Request::builder()
        .method("PUT")
        .uri("/dav/Drive/aula.bin")
        .header("Remote-User", "lumen")
        .body(Body::from(payload.as_slice()))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put)
        .await
        .unwrap()
        .status()
        .is_success());

    // 1. Sem token -> 401
    let req_no_auth = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{hash}"))
        .header("X-User", "lumen")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_no_auth).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // 2. Token inválido -> 401
    let req_bad_auth = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{hash}"))
        .header("Authorization", "Bearer token-errado")
        .header("X-User", "lumen")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_bad_auth).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // 3. Sem X-User -> 400
    let req_no_user = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{hash}"))
        .header(
            "Authorization",
            format!("Bearer {}", config.internal_api_token),
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_no_user).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    // 4. X-User inválido -> 400
    let req_bad_user = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{hash}"))
        .header(
            "Authorization",
            format!("Bearer {}", config.internal_api_token),
        )
        .header("X-User", "../root")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_bad_user).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    // 5. Fail-closed quando internal_api_token está vazio
    let mut cfg_empty = Config::new_for_test(temp.path());
    cfg_empty.internal_api_token = String::new();
    let app_empty = create_app(cfg_empty, db).await.unwrap();
    let req_empty_cfg = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{hash}"))
        .header("Authorization", "Bearer qualquer")
        .header("X-User", "lumen")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app_empty.oneshot(req_empty_cfg).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn test_internal_by_hash_full_and_partial_range_and_move() {
    let temp = TempDir::new().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let payload = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let hash = sha256_hex(payload);

    let put = Request::builder()
        .method("PUT")
        .uri("/dav/Drive/origem.bin")
        .header("Remote-User", "lumen")
        .body(Body::from(payload.as_slice()))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put)
        .await
        .unwrap()
        .status()
        .is_success());

    // 1. 200 OK com Accept-Ranges: bytes
    let req_full = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{hash}"))
        .header(
            "Authorization",
            format!("Bearer {}", config.internal_api_token),
        )
        .header("X-User", "lumen")
        .body(Body::empty())
        .unwrap();
    let res_full = app.clone().oneshot(req_full).await.unwrap();
    assert_eq!(res_full.status(), StatusCode::OK);
    assert_eq!(
        res_full
            .headers()
            .get("accept-ranges")
            .and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    let full_bytes = to_bytes(res_full.into_body(), 1024).await.unwrap();
    assert_eq!(full_bytes.as_ref(), payload);

    // 2. 206 Partial Content com Range: bytes=4-13 (10 bytes: "456789ABCD")
    let req_range = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{hash}"))
        .header(
            "Authorization",
            format!("Bearer {}", config.internal_api_token),
        )
        .header("X-User", "lumen")
        .header("Range", "bytes=4-13")
        .body(Body::empty())
        .unwrap();
    let res_range = app.clone().oneshot(req_range).await.unwrap();
    assert_eq!(res_range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        res_range
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()),
        Some("bytes 4-13/36")
    );
    let partial_bytes = to_bytes(res_range.into_body(), 1024).await.unwrap();
    assert_eq!(partial_bytes.as_ref(), b"456789ABCD");

    // 3. Isolamento: maria não acessa arquivo exclusivo da lumen -> 404
    let req_maria = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{hash}"))
        .header(
            "Authorization",
            format!("Bearer {}", config.internal_api_token),
        )
        .header("X-User", "maria")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_maria).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // 4. Preservação após MOVE
    let mv = Request::builder()
        .method("MOVE")
        .uri("/dav/Drive/origem.bin")
        .header("Remote-User", "lumen")
        .header("Destination", "http://localhost/dav/Drive/destino.bin")
        .body(Body::empty())
        .unwrap();
    assert!(app.clone().oneshot(mv).await.unwrap().status().is_success());

    let req_after_mv = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{hash}"))
        .header(
            "Authorization",
            format!("Bearer {}", config.internal_api_token),
        )
        .header("X-User", "lumen")
        .header("Range", "bytes=10-15")
        .body(Body::empty())
        .unwrap();
    let res_after_mv = app.clone().oneshot(req_after_mv).await.unwrap();
    assert_eq!(res_after_mv.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        to_bytes(res_after_mv.into_body(), 1024)
            .await
            .unwrap()
            .as_ref(),
        b"ABCDEF"
    );
}

#[tokio::test]
async fn test_internal_by_hash_shared_folder_and_multiuser_dedup() {
    let temp = TempDir::new().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    // 1. Pasta compartilhada "aulas" com maria = ro
    config.ensure_shared_dir("aulas").unwrap();
    db.create_shared_folder("aulas", "Aulas", "lumen").unwrap();
    db.grant_shared_folder_access("aulas", "user", "maria", SharePermission::Ro)
        .unwrap();

    let shared_payload = b"audio aula compartilhada gravacao";
    let shared_hash = sha256_hex(shared_payload);
    let put_shared = Request::builder()
        .method("PUT")
        .uri("/dav/Compartilhados/aulas/aula01.mp3")
        .header("Remote-User", "lumen")
        .body(Body::from(shared_payload.as_slice()))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put_shared)
        .await
        .unwrap()
        .status()
        .is_success());

    let req_maria_shared = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{shared_hash}"))
        .header(
            "Authorization",
            format!("Bearer {}", config.internal_api_token),
        )
        .header("X-User", "maria")
        .body(Body::empty())
        .unwrap();
    let res_maria_shared = app.clone().oneshot(req_maria_shared).await.unwrap();
    assert_eq!(res_maria_shared.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(res_maria_shared.into_body(), 1024)
            .await
            .unwrap()
            .as_ref(),
        shared_payload
    );

    let req_estranha = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{shared_hash}"))
        .header(
            "Authorization",
            format!("Bearer {}", config.internal_api_token),
        )
        .header("X-User", "estranha")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_estranha).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // 2. Deduplicação multiusuária: lumen e maria enviam o mesmo conteúdo; lumen apaga o dela
    let dup_payload = b"conteudo duplicado entre duas usuarias";
    let dup_hash = sha256_hex(dup_payload);
    let put_lumen = Request::builder()
        .method("PUT")
        .uri("/dav/Drive/dup.mp3")
        .header("Remote-User", "lumen")
        .body(Body::from(dup_payload.as_slice()))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put_lumen)
        .await
        .unwrap()
        .status()
        .is_success());

    let put_maria = Request::builder()
        .method("PUT")
        .uri("/dav/Drive/dup.mp3")
        .header("Remote-User", "maria")
        .body(Body::from(dup_payload.as_slice()))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put_maria)
        .await
        .unwrap()
        .status()
        .is_success());

    let del_lumen = Request::builder()
        .method("DELETE")
        .uri("/dav/Drive/dup.mp3")
        .header("Remote-User", "lumen")
        .body(Body::empty())
        .unwrap();
    assert!(app
        .clone()
        .oneshot(del_lumen)
        .await
        .unwrap()
        .status()
        .is_success());

    let req_maria_dup = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{dup_hash}"))
        .header(
            "Authorization",
            format!("Bearer {}", config.internal_api_token),
        )
        .header("X-User", "maria")
        .body(Body::empty())
        .unwrap();
    let res_maria_dup = app.clone().oneshot(req_maria_dup).await.unwrap();
    assert_eq!(res_maria_dup.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(res_maria_dup.into_body(), 1024)
            .await
            .unwrap()
            .as_ref(),
        dup_payload
    );
}
