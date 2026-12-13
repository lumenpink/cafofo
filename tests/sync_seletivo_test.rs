use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use mocambo::sync::{
    is_pinned, normalize_rel_path, plan_sync, ManifestEntry, OfflineQueue, PendingChange,
    PendingOp, SyncAction,
};
use serde_json::{json, Value};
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
fn normalize_e_prefixo_por_componente() {
    assert_eq!(
        normalize_rel_path("/Drive/Base/").as_deref(),
        Some("Drive/Base")
    );
    assert_eq!(normalize_rel_path("../etc"), None);
    assert_eq!(normalize_rel_path("Drive/../etc"), None);
    assert_eq!(normalize_rel_path(""), None);
    let pins = vec!["Drive/Base".to_string()];
    assert!(is_pinned("Drive/Base/nota.md", &pins));
    assert!(is_pinned("Drive/Base", &pins));
    assert!(!is_pinned("Drive/Base2/nota.md", &pins));
    assert!(!is_pinned("Drive/Outra/nota.md", &pins));
}

#[test]
fn fila_offline_persiste_coalesce_e_cancela() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("queue.json");
    let mut q = OfflineQueue::load(&file).unwrap();
    // Offline por dias: queued_at antigo continua válido.
    q.enqueue(PendingChange {
        op: PendingOp::Upsert,
        path: "Drive/Base/nota.md".into(),
        base_sha256: Some("aaa".into()),
        declared_mtime: 100,
        queued_at: 100,
    });
    q.enqueue(PendingChange {
        op: PendingOp::Upsert,
        path: "Drive/Base/nota.md".into(),
        base_sha256: Some("bbb".into()),
        declared_mtime: 200,
        queued_at: 200,
    });
    assert_eq!(q.pending().len(), 1);
    assert_eq!(q.pending()[0].base_sha256.as_deref(), Some("aaa"));
    assert_eq!(q.pending()[0].declared_mtime, 200);
    // Criar e apagar offline, sem base no servidor: cancela.
    q.enqueue(PendingChange {
        op: PendingOp::Upsert,
        path: "Drive/Base/nova.md".into(),
        base_sha256: None,
        declared_mtime: 300,
        queued_at: 300,
    });
    q.enqueue(PendingChange {
        op: PendingOp::Delete,
        path: "Drive/Base/nova.md".into(),
        base_sha256: None,
        declared_mtime: 400,
        queued_at: 400,
    });
    assert_eq!(q.pending().len(), 1);
    q.save(&file).unwrap();
    let reloaded = OfflineQueue::load(&file).unwrap();
    assert_eq!(reloaded.pending().len(), 1);
    assert_eq!(reloaded.pending()[0].path, "Drive/Base/nota.md");
}

#[test]
fn plano_download_ondemand_upload_delete_conflito() {
    let pins = vec!["Drive/Base".to_string()];
    let remote = vec![
        entry("Drive/Base/falta.md", "r1"),
        entry("Drive/Base/editada.md", "r2"),
        entry("Drive/Base/colide.md", "r3"),
        entry("Drive/Fotos/foto.jpg", "r4"),
    ];
    let local = vec![
        entry("Drive/Base/editada.md", "l2"),
        entry("Drive/Base/colide.md", "l3"),
        entry("Drive/Base/nova-local.md", "l5"),
    ];
    let mut q = OfflineQueue::default();
    q.enqueue(PendingChange {
        op: PendingOp::Upsert,
        path: "Drive/Base/editada.md".into(),
        base_sha256: Some("r2".into()),
        declared_mtime: 500,
        queued_at: 500,
    });
    q.enqueue(PendingChange {
        op: PendingOp::Upsert,
        path: "Drive/Base/colide.md".into(),
        base_sha256: Some("base-antiga".into()),
        declared_mtime: 600,
        queued_at: 600,
    });
    q.enqueue(PendingChange {
        op: PendingOp::Delete,
        path: "Drive/Base/apagada.md".into(),
        base_sha256: Some("r9".into()),
        declared_mtime: 700,
        queued_at: 700,
    });
    let plan = plan_sync(&local, &remote, &pins, &q, &[]);
    assert!(plan.contains(&SyncAction::Download {
        path: "Drive/Base/falta.md".into()
    }));
    assert!(plan.contains(&SyncAction::OnDemand {
        path: "Drive/Fotos/foto.jpg".into()
    }));
    assert!(plan.contains(&SyncAction::Upload {
        path: "Drive/Base/editada.md".into()
    }));
    assert!(plan.contains(&SyncAction::Upload {
        path: "Drive/Base/nova-local.md".into()
    }));
    assert!(plan.contains(&SyncAction::DeleteRemote {
        path: "Drive/Base/apagada.md".into()
    }));
    assert!(plan.contains(&SyncAction::Conflict {
        path: "Drive/Base/colide.md".into()
    }));
    // Nada de baixar o que é sob demanda.
    assert!(!plan.contains(&SyncAction::Download {
        path: "Drive/Fotos/foto.jpg".into()
    }));
}

#[tokio::test]
async fn api_pastas_fixadas_e_manifesto() {
    let temp = tempdir().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    db.record_file(
        "default",
        "users/default/Drive/Base/nota.md",
        "nota.md",
        10,
        "sha-nota",
        "text/markdown",
    )
    .unwrap();
    db.record_file(
        "default",
        "users/default/Drive/Base2/outra.md",
        "outra.md",
        10,
        "sha-outra",
        "text/markdown",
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
        .put(format!("{}/api/sync/pinned", base))
        .json(&json!({"device_id": "tablet", "path": "/Drive/Base/"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);

    let res = client
        .put(format!("{}/api/sync/pinned", base))
        .json(&json!({"device_id": "tablet", "path": "../etc"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::BAD_REQUEST);

    let pinned: Value = client
        .get(format!("{}/api/sync/pinned?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pinned["pinned"], json!(["Drive/Base"]));
    // Outro dispositivo não herda a escolha.
    let pinned2: Value = client
        .get(format!("{}/api/sync/pinned?device_id=celular", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pinned2["pinned"], json!([]));

    let manifest: Value = client
        .get(format!("{}/api/sync/manifest?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let files = manifest["files"].as_array().unwrap();
    let nota = files
        .iter()
        .find(|f| f["path"] == "Drive/Base/nota.md")
        .unwrap();
    assert_eq!(nota["pinned"], true);
    assert_eq!(nota["sha256"], "sha-nota");
    let outra = files
        .iter()
        .find(|f| f["path"] == "Drive/Base2/outra.md")
        .unwrap();
    assert_eq!(outra["pinned"], false);

    let res = client
        .delete(format!(
            "{}/api/sync/pinned?device_id=tablet&path=Drive/Base",
            base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let pinned: Value = client
        .get(format!("{}/api/sync/pinned?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pinned["pinned"], json!([]));
}
