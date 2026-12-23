use axum::body::{to_bytes, Body};
use axum::extract::Query;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use cafofo::app::create_app;
use cafofo::config::Config;
use cafofo::db::Database;
use cafofo::pipelines::PipelinesConfig;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

#[derive(Debug, Deserialize)]
struct ConvertQuery {
    preset: String,
    filename: String,
}

fn build_ustar_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = Vec::new();
    for (name, data) in entries {
        let mut header = [0u8; 512];
        let name_bytes = name.as_bytes();
        header[..name_bytes.len().min(100)]
            .copy_from_slice(&name_bytes[..name_bytes.len().min(100)]);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_str = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size_str.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let checksum: u32 = header.iter().map(|&b| b as u32).sum();
        let chk_str = format!("{:06o}\0 ", checksum);
        header[148..156].copy_from_slice(chk_str.as_bytes());
        archive.extend_from_slice(&header);
        archive.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            archive.extend(std::iter::repeat_n(0u8, 512 - rem));
        }
    }
    archive.extend(std::iter::repeat_n(0u8, 1024));
    archive
}

async fn wait_for_condition<F>(mut check: F) -> bool
where
    F: FnMut() -> bool,
{
    for _ in 0..80 {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

#[tokio::test]
async fn test_pipeline_auto_provision_and_403_protection() {
    let temp = TempDir::new().unwrap();
    let mut config = Config::new_for_test(temp.path());
    let toml_cfg = r#"
[[pipelines]]
id = "gralha-ingest"
folder = "Gralha"
mode = "ingest_ref"
endpoint = "http://127.0.0.1:9/ingest"
auto_create = true

[[pipelines]]
id = "talha-to-jpg"
folder = "Talha/to-jpg"
mode = "transform"
endpoint = "http://127.0.0.1:9/convert"
preset = "to-jpg"
auto_create = true

[[pipelines]]
id = "talha-pdf-to-jpg"
folder = "Talha/pdf-to-jpg"
mode = "transform"
endpoint = "http://127.0.0.1:9/convert"
preset = "pdf-to-jpg"
auto_create = true
"#;
    config.pipelines = PipelinesConfig::from_toml_str(toml_cfg).unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db).await.unwrap();

    // Dispara listagem da raiz para acionar auto-provisionamento da usuária lumen
    let prop_req = Request::builder()
        .method("PROPFIND")
        .uri("/dav/")
        .header("Remote-User", "lumen")
        .header("Depth", "1")
        .body(Body::empty())
        .unwrap();
    let prop_res = app.clone().oneshot(prop_req).await.unwrap();
    assert!(prop_res.status().is_success());

    let lumen_root = config.user_dir("lumen");
    assert!(lumen_root.join("Gralha/acervo").is_dir());
    assert!(lumen_root.join("Gralha/erro").is_dir());
    assert!(lumen_root.join("Talha/to-jpg/saida").is_dir());
    assert!(lumen_root.join("Talha/to-jpg/processados").is_dir());
    assert!(lumen_root.join("Talha/to-jpg/erro").is_dir());
    assert!(lumen_root.join("Talha/pdf-to-jpg/saida").is_dir());

    // Proteção 403 em DELETE e MOVE de pastas-raiz de pipeline e ancestrais
    for protected in ["/dav/Gralha", "/dav/Talha", "/dav/Talha/to-jpg"] {
        let del_req = Request::builder()
            .method("DELETE")
            .uri(protected)
            .header("Remote-User", "lumen")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(del_req).await.unwrap().status(),
            StatusCode::FORBIDDEN,
            "DELETE em {protected} deve retornar 403"
        );

        let mv_req = Request::builder()
            .method("MOVE")
            .uri(protected)
            .header("Remote-User", "lumen")
            .header("Destination", "http://localhost/dav/Drive/roubado")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(mv_req).await.unwrap().status(),
            StatusCode::FORBIDDEN,
            "MOVE em {protected} deve retornar 403"
        );
    }
}

#[tokio::test]
async fn test_pipeline_ingest_ref_and_hash_streaming() {
    let received_ingests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let received_clone = received_ingests.clone();

    let mock_gralha = Router::new().route(
        "/api/internal/ingest",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let received = received_clone.clone();
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth != "Bearer test-internal-token" {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                received.lock().unwrap().push(body);
                (StatusCode::ACCEPTED, Json(json!({ "accepted": true }))).into_response()
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, mock_gralha).await.unwrap();
    });

    let temp = TempDir::new().unwrap();
    let mut config = Config::new_for_test(temp.path());
    let toml_cfg = format!(
        r#"
[[pipelines]]
id = "gralha-ingest"
folder = "Gralha"
mode = "ingest_ref"
endpoint = "http://{}/api/internal/ingest"
auth_token = "test-internal-token"
archive_subdir = "acervo"
auto_create = true
"#,
        mock_addr
    );
    config.pipelines = PipelinesConfig::from_toml_str(&toml_cfg).unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let audio_bytes = b"ID3-mock-mp3-audio-payload-for-gralha-ingest-test";
    let expected_sha = hex::encode(Sha256::digest(audio_bytes));

    let put_req = Request::builder()
        .method("PUT")
        .uri("/dav/Gralha/aula01.mp3")
        .header("Remote-User", "lumen")
        .body(Body::from(audio_bytes.as_slice()))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put_req)
        .await
        .unwrap()
        .status()
        .is_success());

    let done = wait_for_condition(|| !received_ingests.lock().unwrap().is_empty()).await;
    assert!(
        done,
        "worker deve despachar ingest_ref para o mock do gralha"
    );

    {
        let calls = received_ingests.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["user_id"], "lumen");
        assert_eq!(calls[0]["sha256"], expected_sha);
        assert_eq!(calls[0]["filename"], "aula01.mp3");
        assert!(calls[0]["file_id"].as_i64().is_some());
    }

    // Caixa de entrada vazia, arquivo arquivado em Gralha/acervo/
    let inbox_path = config.user_dir("lumen").join("Gralha/aula01.mp3");
    let acervo_path = config.user_dir("lumen").join("Gralha/acervo/aula01.mp3");
    assert!(!inbox_path.exists());
    assert_eq!(std::fs::read(&acervo_path).unwrap(), audio_bytes);

    // Integração com #47: streaming por hash devolve 200 OK com o áudio arquivado
    let get_by_hash = Request::builder()
        .method("GET")
        .uri(format!("/api/internal/files/by-hash/{expected_sha}"))
        .header(
            "Authorization",
            format!("Bearer {}", config.internal_api_token),
        )
        .header("X-User", "lumen")
        .body(Body::empty())
        .unwrap();
    let stream_res = app.clone().oneshot(get_by_hash).await.unwrap();
    assert_eq!(stream_res.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(stream_res.into_body(), 1024)
            .await
            .unwrap()
            .as_ref(),
        audio_bytes
    );
}

#[tokio::test]
async fn test_pipeline_transform_move_single_tar_retry_and_quarantine() {
    let attempts_map: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let retry_counter = Arc::new(AtomicUsize::new(0));
    let attempts_clone = attempts_map.clone();
    let retry_clone = retry_counter.clone();

    let mock_talha = Router::new().route(
        "/v1/convert",
        post(move |Query(q): Query<ConvertQuery>, body: Body| {
            let attempts = attempts_clone.clone();
            let retry_cnt = retry_clone.clone();
            async move {
                let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
                *attempts
                    .lock()
                    .unwrap()
                    .entry(q.filename.clone())
                    .or_insert(0) += 1;

                if q.preset == "to-jpg" {
                    if q.filename.contains("corrompida") {
                        return (StatusCode::UNPROCESSABLE_ENTITY, "arquivo heic corrompido")
                            .into_response();
                    }
                    if q.filename.contains("flaky") && retry_cnt.fetch_add(1, Ordering::SeqCst) == 0
                    {
                        return (StatusCode::SERVICE_UNAVAILABLE, "ocupado").into_response();
                    }
                    let stem = q
                        .filename
                        .rsplit_once('.')
                        .map(|(s, _)| s)
                        .unwrap_or(&q.filename);
                    let mut out = b"JPEG_CONVERTED:".to_vec();
                    out.extend_from_slice(&bytes);
                    return (
                        StatusCode::OK,
                        [
                            ("content-type", "image/jpeg"),
                            ("x-output-mode", "single"),
                            ("x-output-filename", &format!("{stem}.jpg")),
                        ],
                        out,
                    )
                        .into_response();
                }

                if q.preset == "pdf-to-jpg" {
                    let tar_bytes = build_ustar_archive(&[
                        ("pagina_01.jpg", b"JPG_PAGE_1"),
                        ("pagina_02.jpg", b"JPG_PAGE_2"),
                    ]);
                    return (
                        StatusCode::OK,
                        [
                            ("content-type", "application/x-tar"),
                            ("x-output-mode", "tar"),
                            ("x-output-filename", "apostila.tar"),
                        ],
                        tar_bytes,
                    )
                        .into_response();
                }

                (StatusCode::NOT_FOUND, "preset desconhecido").into_response()
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, mock_talha).await.unwrap();
    });

    let temp = TempDir::new().unwrap();
    let mut config = Config::new_for_test(temp.path());
    let toml_cfg = format!(
        r#"
[[pipelines]]
id = "talha-to-jpg"
folder = "Talha/to-jpg"
mode = "transform"
endpoint = "http://{addr}/v1/convert"
preset = "to-jpg"
on_success = "archive"
auto_create = true
max_attempts = 3

[[pipelines]]
id = "talha-pdf-to-jpg"
folder = "Talha/pdf-to-jpg"
mode = "transform"
endpoint = "http://{addr}/v1/convert"
preset = "pdf-to-jpg"
on_success = "archive"
auto_create = true
max_attempts = 3
"#,
        addr = mock_addr
    );
    config.pipelines = PipelinesConfig::from_toml_str(&toml_cfg).unwrap();
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();

    let lumen_root = config.user_dir("lumen");

    // 1. Lixo de SO e arquivo 0 bytes devem ser ignorados
    for junk in [".DS_Store", "desktop.ini", "vazio.heic"] {
        let put_junk = Request::builder()
            .method("PUT")
            .uri(format!("/dav/Talha/to-jpg/{junk}"))
            .header("Remote-User", "lumen")
            .body(Body::from(if junk == "vazio.heic" {
                Vec::new()
            } else {
                b"junk_secret_token".to_vec()
            }))
            .unwrap();
        assert!(app
            .clone()
            .oneshot(put_junk)
            .await
            .unwrap()
            .status()
            .is_success());
    }

    // 2. Disparo via MOVE (Drive/foto.heic -> Talha/to-jpg/foto.heic)
    let put_drive = Request::builder()
        .method("PUT")
        .uri("/dav/Drive/foto.heic")
        .header("Remote-User", "lumen")
        .body(Body::from("HEIC_RAW_BYTES"))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put_drive)
        .await
        .unwrap()
        .status()
        .is_success());

    let mv_to_pipeline = Request::builder()
        .method("MOVE")
        .uri("/dav/Drive/foto.heic")
        .header("Remote-User", "lumen")
        .header("Destination", "http://localhost/dav/Talha/to-jpg/foto.heic")
        .body(Body::empty())
        .unwrap();
    assert!(app
        .clone()
        .oneshot(mv_to_pipeline)
        .await
        .unwrap()
        .status()
        .is_success());

    let saida_jpg = lumen_root.join("Talha/to-jpg/saida/foto.jpg");
    let proc_heic = lumen_root.join("Talha/to-jpg/processados/foto.heic");
    assert!(
        wait_for_condition(|| saida_jpg.exists() && proc_heic.exists()).await,
        "MOVE deve acionar conversão single e arquivar original"
    );
    assert_eq!(
        std::fs::read(&saida_jpg).unwrap(),
        b"JPEG_CONVERTED:HEIC_RAW_BYTES"
    );
    assert!(db
        .get_file_by_storage_path("users/lumen/Talha/to-jpg/saida/foto.jpg")
        .unwrap()
        .is_some());

    // 3. Sem sobrescrever colisão em segunda conversão com mesmo nome
    let put_second = Request::builder()
        .method("PUT")
        .uri("/dav/Talha/to-jpg/foto.heic")
        .header("Remote-User", "lumen")
        .body(Body::from("HEIC_SECOND_VERSION"))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put_second)
        .await
        .unwrap()
        .status()
        .is_success());
    assert!(
        wait_for_condition(|| {
            std::fs::read_dir(lumen_root.join("Talha/to-jpg/saida"))
                .unwrap()
                .count()
                >= 2
        })
        .await,
        "segunda conversão não deve sobrescrever foto.jpg existente"
    );

    // 4. Modo tar (1 -> N) para pdf-to-jpg
    let put_pdf = Request::builder()
        .method("PUT")
        .uri("/dav/Talha/pdf-to-jpg/apostila.pdf")
        .header("Remote-User", "lumen")
        .body(Body::from("%PDF-1.4 fake"))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put_pdf)
        .await
        .unwrap()
        .status()
        .is_success());

    let page1 = lumen_root.join("Talha/pdf-to-jpg/saida/apostila/pagina_01.jpg");
    let page2 = lumen_root.join("Talha/pdf-to-jpg/saida/apostila/pagina_02.jpg");
    assert!(
        wait_for_condition(|| page1.exists() && page2.exists()).await,
        "saída tar deve extrair múltiplos arquivos para saida/<stem>/"
    );
    assert_eq!(std::fs::read(&page1).unwrap(), b"JPG_PAGE_1");
    assert_eq!(std::fs::read(&page2).unwrap(), b"JPG_PAGE_2");
    assert!(db
        .get_file_by_storage_path("users/lumen/Talha/pdf-to-jpg/saida/apostila/pagina_01.jpg")
        .unwrap()
        .is_some());

    // 5. Quarentena em erro definitivo 422 -> erro/ + .erro.txt
    let put_err = Request::builder()
        .method("PUT")
        .uri("/dav/Talha/to-jpg/corrompida.heic")
        .header("Remote-User", "lumen")
        .body(Body::from("bad-heic"))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put_err)
        .await
        .unwrap()
        .status()
        .is_success());

    let erro_file = lumen_root.join("Talha/to-jpg/erro/corrompida.heic");
    let erro_report = lumen_root.join("Talha/to-jpg/erro/corrompida.heic.erro.txt");
    assert!(
        wait_for_condition(|| erro_file.exists() && erro_report.exists()).await,
        "erro 422 deve mover para erro/ e gravar .erro.txt"
    );
    assert!(std::fs::read_to_string(&erro_report)
        .unwrap()
        .contains("422"));

    // 6. Retry automático em 503 transitório (1a falha, 2a sucesso)
    let put_flaky = Request::builder()
        .method("PUT")
        .uri("/dav/Talha/to-jpg/flaky.heic")
        .header("Remote-User", "lumen")
        .body(Body::from("flaky-heic"))
        .unwrap();
    assert!(app
        .clone()
        .oneshot(put_flaky)
        .await
        .unwrap()
        .status()
        .is_success());

    let flaky_out = lumen_root.join("Talha/to-jpg/saida/flaky.jpg");
    assert!(
        wait_for_condition(|| flaky_out.exists()).await,
        "erro 503 deve sofrer retry e concluir na 2a tentativa"
    );
    assert_eq!(retry_counter.load(Ordering::SeqCst), 2);

    // 7. Lixo de SO não foi indexado no FTS5 nem despachado
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!attempts_map.lock().unwrap().contains_key(".DS_Store"));
    assert!(!attempts_map.lock().unwrap().contains_key("desktop.ini"));
    assert!(!attempts_map.lock().unwrap().contains_key("vazio.heic"));
    let (_, fts_hits) = db.search_fts("junk_secret_token", 10, 0).unwrap();
    assert!(fts_hits.is_empty());
}
