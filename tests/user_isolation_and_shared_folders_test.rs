use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use cafofo::app::create_app;
use cafofo::config::Config;
use cafofo::db::{Database, SharePermission};
use serde_json::{json, Value};
use std::net::SocketAddr;
use tempfile::TempDir;
use tower::ServiceExt;

#[tokio::test]
async fn test_user_isolation_across_webdav_and_web_ui() {
    let temp_dir = TempDir::new().unwrap();
    let config = Config::new_for_test(temp_dir.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    // 1. lumen grava Drive/segredo.txt
    let put_lumen = Request::builder()
        .method("PUT")
        .uri("/dav/Drive/segredo.txt")
        .header("Remote-User", "lumen")
        .body(Body::from("segredo da lumen"))
        .unwrap();
    let res_lumen = app.clone().oneshot(put_lumen).await.unwrap();
    assert!(res_lumen.status().is_success());

    // 2. maria grava Drive/segredo.txt com outro conteúdo
    let put_maria = Request::builder()
        .method("PUT")
        .uri("/dav/Drive/segredo.txt")
        .header("Remote-User", "maria")
        .body(Body::from("segredo da maria"))
        .unwrap();
    let res_maria = app.clone().oneshot(put_maria).await.unwrap();
    assert!(res_maria.status().is_success());

    // 3. Verifica arquivos físicos isolados em users/<user_id>/
    let lumen_disk = config.storage_dir.join("users/lumen/Drive/segredo.txt");
    let maria_disk = config.storage_dir.join("users/maria/Drive/segredo.txt");
    assert_eq!(
        std::fs::read_to_string(&lumen_disk).unwrap(),
        "segredo da lumen"
    );
    assert_eq!(
        std::fs::read_to_string(&maria_disk).unwrap(),
        "segredo da maria"
    );

    // 4. Verifica storage_path canônico no SQLite
    let rec_lumen = db
        .get_file_by_storage_path("users/lumen/Drive/segredo.txt")
        .unwrap()
        .expect("registro da lumen deve existir");
    assert_eq!(rec_lumen.user_id, "lumen");

    let rec_maria = db
        .get_file_by_storage_path("users/maria/Drive/segredo.txt")
        .unwrap()
        .expect("registro da maria deve existir");
    assert_eq!(rec_maria.user_id, "maria");

    // 5. GET via WebDAV retorna o arquivo da respectiva usuária
    let get_lumen = Request::builder()
        .method("GET")
        .uri("/dav/Drive/segredo.txt")
        .header("Remote-User", "lumen")
        .body(Body::empty())
        .unwrap();
    let body_lumen = to_bytes(
        app.clone().oneshot(get_lumen).await.unwrap().into_body(),
        1024,
    )
    .await
    .unwrap();
    assert_eq!(body_lumen.as_ref(), b"segredo da lumen");

    let get_maria = Request::builder()
        .method("GET")
        .uri("/dav/Drive/segredo.txt")
        .header("Remote-User", "maria")
        .body(Body::empty())
        .unwrap();
    let body_maria = to_bytes(
        app.clone().oneshot(get_maria).await.unwrap().into_body(),
        1024,
    )
    .await
    .unwrap();
    assert_eq!(body_maria.as_ref(), b"segredo da maria");

    // 6. GET /raw e /api/files respeitam o escopo da usuária
    let raw_maria = Request::builder()
        .method("GET")
        .uri("/raw/Drive/segredo.txt")
        .header("Remote-User", "maria")
        .body(Body::empty())
        .unwrap();
    let raw_res = app.clone().oneshot(raw_maria).await.unwrap();
    assert_eq!(raw_res.status(), StatusCode::OK);
    let raw_bytes = to_bytes(raw_res.into_body(), 1024).await.unwrap();
    assert_eq!(raw_bytes.as_ref(), b"segredo da maria");

    // 7. Terceira usuária não vê arquivos de lumen nem de maria
    let list_ana = Request::builder()
        .method("GET")
        .uri("/api/files?path=/Drive")
        .header("Remote-User", "ana")
        .body(Body::empty())
        .unwrap();
    let list_res = app.clone().oneshot(list_ana).await.unwrap();
    assert_eq!(list_res.status(), StatusCode::OK);
    let list_json: Vec<Value> =
        serde_json::from_slice(&to_bytes(list_res.into_body(), 4096).await.unwrap()).unwrap();
    assert!(list_json.is_empty());
}

#[tokio::test]
async fn test_shared_folders_acl_ro_rw_and_groups() {
    let temp_dir = TempDir::new().unwrap();
    let config = Config::new_for_test(temp_dir.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    // Cria pasta compartilhada "familia" via API como lumen
    let create_req = Request::builder()
        .method("POST")
        .uri("/api/shared-folders")
        .header("Remote-User", "lumen")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "slug": "familia",
                "display_name": "Família"
            }))
            .unwrap(),
        ))
        .unwrap();
    let create_res = app.clone().oneshot(create_req).await.unwrap();
    assert_eq!(create_res.status(), StatusCode::CREATED);

    // Concede ro para maria e rw para o grupo equipe
    db.grant_shared_folder_access("familia", "user", "maria", SharePermission::Ro)
        .unwrap();
    db.grant_shared_folder_access("familia", "group", "equipe", SharePermission::Rw)
        .unwrap();

    // 1. lumen (rw) escreve em /dav/Compartilhados/familia/nota.txt
    let put_shared = Request::builder()
        .method("PUT")
        .uri("/dav/Compartilhados/familia/nota.txt")
        .header("Remote-User", "lumen")
        .body(Body::from("nota compartilhada"))
        .unwrap();
    let put_res = app.clone().oneshot(put_shared).await.unwrap();
    assert!(put_res.status().is_success());

    let shared_disk = config.storage_dir.join("shared/familia/nota.txt");
    assert_eq!(
        std::fs::read_to_string(&shared_disk).unwrap(),
        "nota compartilhada"
    );
    let rec = db
        .get_file_by_storage_path("shared/familia/nota.txt")
        .unwrap()
        .expect("arquivo compartilhado deve estar no SQLite");
    assert_eq!(rec.storage_path, "shared/familia/nota.txt");

    // 2. maria (ro) vê Compartilhados no PROPFIND /dav/ e consegue ler, mas não escrever/apagar
    let propfind_root = Request::builder()
        .method("PROPFIND")
        .uri("/dav/")
        .header("Remote-User", "maria")
        .header("Depth", "1")
        .body(Body::empty())
        .unwrap();
    let prop_res = app.clone().oneshot(propfind_root).await.unwrap();
    assert!(prop_res.status().is_success());
    let prop_xml =
        String::from_utf8_lossy(&to_bytes(prop_res.into_body(), 64 * 1024).await.unwrap())
            .to_string();
    assert!(prop_xml.contains("Compartilhados"));

    let get_maria = Request::builder()
        .method("GET")
        .uri("/dav/Compartilhados/familia/nota.txt")
        .header("Remote-User", "maria")
        .body(Body::empty())
        .unwrap();
    let get_maria_res = app.clone().oneshot(get_maria).await.unwrap();
    assert_eq!(get_maria_res.status(), StatusCode::OK);

    let put_maria_ro = Request::builder()
        .method("PUT")
        .uri("/dav/Compartilhados/familia/tentativa.txt")
        .header("Remote-User", "maria")
        .body(Body::from("nao deveria"))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(put_maria_ro).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let del_maria_ro = Request::builder()
        .method("DELETE")
        .uri("/dav/Compartilhados/familia/nota.txt")
        .header("Remote-User", "maria")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(del_maria_ro).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let mkcol_maria_ro = Request::builder()
        .method("MKCOL")
        .uri("/dav/Compartilhados/familia/sub")
        .header("Remote-User", "maria")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(mkcol_maria_ro).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    // 3. ana via grupo equipe (rw) consegue gravar em familia
    let put_ana = Request::builder()
        .method("PUT")
        .uri("/dav/Compartilhados/familia/grupo.txt")
        .header("Remote-User", "ana")
        .header("Remote-Groups", "usuarios, equipe")
        .body(Body::from("ok via grupo"))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put_ana)
        .await
        .unwrap()
        .status()
        .is_success());

    // 4. estranha sem ACL recebe 403 e não vê familia
    let get_estranha = Request::builder()
        .method("GET")
        .uri("/dav/Compartilhados/familia/nota.txt")
        .header("Remote-User", "estranha")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(get_estranha).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    // 5. Proteção das pastas virtuais raiz contra DELETE / MOVE
    let del_virtual_root = Request::builder()
        .method("DELETE")
        .uri("/dav/Compartilhados")
        .header("Remote-User", "lumen")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone()
            .oneshot(del_virtual_root)
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    let del_share_root = Request::builder()
        .method("DELETE")
        .uri("/dav/Compartilhados/familia")
        .header("Remote-User", "lumen")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(del_share_root).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn test_trusted_proxy_cidrs_rejects_untrusted_headers() {
    let temp_dir = TempDir::new().unwrap();
    let config = Config::new_for_test(temp_dir.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config, db).await.unwrap();

    // IP externo fora de trusted_proxy_cidrs com Remote-User -> 403 Forbidden
    let mut req_dav = Request::builder()
        .method("PUT")
        .uri("/dav/Drive/spoof.txt")
        .header("Remote-User", "lumen")
        .body(Body::from("spoofed"))
        .unwrap();
    req_dav
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 10], 50000))));
    let res_dav = app.clone().oneshot(req_dav).await.unwrap();
    assert_eq!(res_dav.status(), StatusCode::FORBIDDEN);

    let mut req_api = Request::builder()
        .method("GET")
        .uri("/api/files?path=/")
        .header("Remote-User", "lumen")
        .body(Body::empty())
        .unwrap();
    req_api
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 10], 50001))));
    let res_api = app.clone().oneshot(req_api).await.unwrap();
    assert_eq!(res_api.status(), StatusCode::FORBIDDEN);

    // IP confiável (127.0.0.1) é aceito normalmente
    let mut req_ok = Request::builder()
        .method("PUT")
        .uri("/dav/Drive/trusted.txt")
        .header("Remote-User", "lumen")
        .body(Body::from("ok"))
        .unwrap();
    req_ok
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50002))));
    let res_ok = app.clone().oneshot(req_ok).await.unwrap();
    assert!(res_ok.status().is_success());
}

#[tokio::test]
async fn test_rename_and_remove_directory_updates_sqlite_prefix() {
    let temp_dir = TempDir::new().unwrap();
    let config = Config::new_for_test(temp_dir.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let mkcol = Request::builder()
        .method("MKCOL")
        .uri("/dav/Drive/pasta_a")
        .header("Remote-User", "lumen")
        .body(Body::empty())
        .unwrap();
    assert!(app
        .clone()
        .oneshot(mkcol)
        .await
        .unwrap()
        .status()
        .is_success());

    let put = Request::builder()
        .method("PUT")
        .uri("/dav/Drive/pasta_a/sub.txt")
        .header("Remote-User", "lumen")
        .body(Body::from("conteudo indexado prefixo"))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put)
        .await
        .unwrap()
        .status()
        .is_success());

    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // MOVE diretório pasta_a -> pasta_b
    let mv = Request::builder()
        .method("MOVE")
        .uri("/dav/Drive/pasta_a")
        .header("Remote-User", "lumen")
        .header("Destination", "http://localhost/dav/Drive/pasta_b")
        .body(Body::empty())
        .unwrap();
    let mv_res = app.clone().oneshot(mv).await.unwrap();
    assert!(mv_res.status().is_success());

    assert!(db
        .get_file_by_storage_path("users/lumen/Drive/pasta_a/sub.txt")
        .unwrap()
        .is_none());
    assert!(db
        .get_file_by_storage_path("users/lumen/Drive/pasta_b/sub.txt")
        .unwrap()
        .is_some());

    // DELETE diretório pasta_b deve remover registros descendentes
    let del = Request::builder()
        .method("DELETE")
        .uri("/dav/Drive/pasta_b")
        .header("Remote-User", "lumen")
        .body(Body::empty())
        .unwrap();
    assert!(app
        .clone()
        .oneshot(del)
        .await
        .unwrap()
        .status()
        .is_success());

    assert!(db
        .get_file_by_storage_path("users/lumen/Drive/pasta_b/sub.txt")
        .unwrap()
        .is_none());
}
