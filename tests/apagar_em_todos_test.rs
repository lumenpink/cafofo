use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use mocambo::sync::{plan_sync, ManifestEntry, OfflineQueue, PendingChange, PendingOp, SyncAction};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::tempdir;
use tokio::net::TcpListener;

fn entry(path: &str, sha: &str) -> ManifestEntry {
    ManifestEntry {
        path: path.to_string(),
        sha256: sha.to_string(),
        size: 10,
        mtime: 1_000,
    }
}

#[test]
fn plano_tombstone_apaga_local_e_nao_ressuscita() {
    let local = vec![entry("Fotos/apagada.jpg", "l1")];
    let mut q = OfflineQueue::default();
    q.enqueue(PendingChange {
        op: PendingOp::Upsert,
        path: "Fotos/apagada.jpg".into(),
        base_sha256: Some("l1".into()),
        declared_mtime: 500,
        queued_at: 500,
    });
    let tombstones = vec!["Fotos/apagada.jpg".to_string()];
    let plan = plan_sync(&local, &[], &[], &q, &tombstones);
    assert!(plan.contains(&SyncAction::DeleteLocal {
        path: "Fotos/apagada.jpg".into()
    }));
    assert!(!plan.contains(&SyncAction::Upload {
        path: "Fotos/apagada.jpg".into()
    }));
}

#[tokio::test]
async fn apagar_em_todos_com_tombstone_e_anti_ressurreicao() {
    let temp = tempdir().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{}", addr);
    let path = "Fotos/apagada.jpg";
    let bytes = b"foto que vai sumir de todos";
    let hash = hex::encode(Sha256::digest(bytes));

    // Sobe pelo sync e favorita (favorito não protege dela mesma).
    let res = client
        .put(format!("{}/api/sync/files/{}", base, path))
        .header("x-mocambo-declared-mtime", "1000")
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let res = client
        .put(format!("{}/api/sync/favorites", base))
        .json(&json!({"path": path}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);

    // Sem confirmação de escopo: não apaga.
    let res = client
        .delete(format!("{}/api/sync/files/{}", base, path))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(config
        .storage_dir
        .join("users/default/Fotos/apagada.jpg")
        .exists());

    // Com confirm=all: some do servidor, favorito cai, tombstone nasce.
    let res = client
        .delete(format!(
            "{}/api/sync/files/{}?confirm=all&device_id=celular",
            base, path
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let v: Value = res.json().await.unwrap();
    assert_eq!(v["scope"], "server_and_all_devices");
    assert!(v["tombstone_expires_at"].as_i64().unwrap() > 0);
    assert!(!config
        .storage_dir
        .join("users/default/Fotos/apagada.jpg")
        .exists());
    assert!(db.get_file_by_hash(&hash).unwrap().is_none());
    let v: Value = client
        .get(format!("{}/api/sync/favorites", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["favorites"], json!([]));

    // Dispositivo que apagou não recebe pendente; o offline, sim.
    let v: Value = client
        .get(format!("{}/api/sync/tombstones?device_id=celular", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["tombstones"], json!([]));
    let v: Value = client
        .get(format!("{}/api/sync/tombstones?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["tombstones"][0]["path"], path);
    // Manifesto do tablet também traz o tombstone pendente.
    let manifest: Value = client
        .get(format!("{}/api/sync/manifest?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest["tombstones"][0]["path"], path);

    // Tablet offline volta e tenta ressuscitar com edição antiga: 410.
    let res = client
        .put(format!("{}/api/sync/files/{}", base, path))
        .header("x-mocambo-declared-mtime", "1000")
        .header("x-mocambo-base-sha256", &hash)
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::GONE);
    assert!(!config
        .storage_dir
        .join("users/default/Fotos/apagada.jpg")
        .exists());
    // WebDAV genérico também não ressuscita.
    let res = client
        .put(format!("{}/dav/{}", base, path))
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::GONE);
    // Dedup para o caminho apagado também não religa.
    let res = client
        .post(format!("{}/api/files/dedup", base))
        .json(&json!({"sha256": hash, "storage_path": path, "file_name": "apagada.jpg"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::GONE);

    // Tablet apaga local e confirma: sai da lista dele.
    let res = client
        .post(format!("{}/api/sync/tombstones/ack", base))
        .json(&json!({"device_id": "tablet", "paths": [path]}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let v: Value = client
        .get(format!("{}/api/sync/tombstones?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["tombstones"], json!([]));
    // Mas a retenção continua: outro dispositivo ainda recebe.
    let v: Value = client
        .get(format!("{}/api/sync/tombstones?device_id=notebook", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["tombstones"][0]["path"], path);

    // Recriação intencional declarada depois da exclusão: aceita e
    // limpa o tombstone.
    let future = (v["tombstones"][0]["deleted_at"].as_i64().unwrap() + 60_000).to_string();
    let res = client
        .put(format!("{}/api/sync/files/{}", base, path))
        .header("x-mocambo-declared-mtime", future)
        .body(b"foto nova com o mesmo nome".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let v: Value = client
        .get(format!("{}/api/sync/tombstones?device_id=notebook", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["tombstones"], json!([]));
}
