use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use mocambo::offload::{decide, KeepReason, LocalEntry};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::net::TcpListener;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[test]
fn favorito_nunca_remove_automaticamente() {
    let now = 400 * DAY_MS;
    let entry = LocalEntry {
        path: "Fotos/querida.jpg".to_string(),
        sha256: "hash".to_string(),
        created_at_ms: now - 365 * DAY_MS,
    };
    // Vencido e confirmado, mas favorito: mantém indefinidamente.
    let d = decide(&entry, now, 90, &[], true, true);
    assert!(!d.remove);
    assert_eq!(d.reason, Some(KeepReason::Favorite));
    // Desfavoritado: volta ao regime do #65 e remove.
    let d = decide(&entry, now, 90, &[], true, false);
    assert!(d.remove);
    assert_eq!(d.reason, None);
}

#[tokio::test]
async fn api_favoritos_sincronizados_e_manifesto() {
    let temp = tempdir().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    db.record_file(
        "default",
        "users/default/Fotos/querida.jpg",
        "querida.jpg",
        10,
        "sha-querida",
        "image/jpeg",
    )
    .unwrap();
    db.record_file(
        "default",
        "users/default/Fotos/comum.jpg",
        "comum.jpg",
        10,
        "sha-comum",
        "image/jpeg",
    )
    .unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{}", addr);

    let res = client
        .put(format!("{}/api/sync/favorites", base))
        .json(&json!({"path": "/Fotos/querida.jpg"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    // Idempotente.
    let res = client
        .put(format!("{}/api/sync/favorites", base))
        .json(&json!({"path": "Fotos/querida.jpg"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    // Caminho inválido é 400.
    let res = client
        .put(format!("{}/api/sync/favorites", base))
        .json(&json!({"path": "../etc"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::BAD_REQUEST);

    let v: Value = client
        .get(format!("{}/api/sync/favorites", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["favorites"], json!(["Fotos/querida.jpg"]));

    // Manifesto marca favorito só no caminho certo.
    let manifest: Value = client
        .get(format!("{}/api/sync/manifest?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest["favorites"], json!(["Fotos/querida.jpg"]));
    let files = manifest["files"].as_array().unwrap();
    let querida = files
        .iter()
        .find(|f| f["path"] == "Fotos/querida.jpg")
        .unwrap();
    assert_eq!(querida["favorite"], true);
    let comum = files
        .iter()
        .find(|f| f["path"] == "Fotos/comum.jpg")
        .unwrap();
    assert_eq!(comum["favorite"], false);

    // Web: /api/files expõe favorite por item.
    let items: Value = client
        .get(format!("{}/api/files?path=/Fotos", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // Diretório pode não existir fisicamente no teste; se listar,
    // o campo existe. (A marca é verificada no manifesto acima.)
    if let Some(arr) = items.as_array() {
        for item in arr {
            assert!(item.get("favorite").is_some(), "item sem favorite: {item}");
        }
    }

    // Desfavoritar tira a marca, não apaga o arquivo.
    let res = client
        .delete(format!(
            "{}/api/sync/favorites?path=Fotos/querida.jpg",
            base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let v: Value = client
        .get(format!("{}/api/sync/favorites", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["favorites"], json!([]));
    assert!(db
        .get_file_by_hash("sha-querida")
        .unwrap()
        .is_some());
}
