use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use mocambo::offload::{decide, KeepReason, LocalEntry, DEFAULT_RETENTION_DAYS};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::tempdir;
use tokio::net::TcpListener;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn entry(path: &str, age_days: i64, now: i64) -> LocalEntry {
    LocalEntry {
        path: path.to_string(),
        sha256: "hash".to_string(),
        created_at_ms: now - age_days * DAY_MS,
    }
}

#[test]
fn motor_remocao_guardas_e_motivos() {
    assert_eq!(DEFAULT_RETENTION_DAYS, 90);
    let now = 200 * DAY_MS;
    let pins = vec!["Drive/Base".to_string()];

    // Vencido e confirmado no servidor: remove.
    let d = decide(
        &entry("Fotos/velha.jpg", 91, now),
        now,
        90,
        &pins,
        true,
        false,
        false,
    );
    assert!(d.remove);
    assert_eq!(d.reason, None);

    // Vencido sem confirmação: não apaga, motivo registrado.
    let d = decide(
        &entry("Fotos/velha.jpg", 91, now),
        now,
        90,
        &pins,
        false,
        false,
        false,
    );
    assert!(!d.remove);
    assert_eq!(d.reason, Some(KeepReason::NotConfirmedOnServer));

    // Pasta fixada nunca entra, mesmo vencida e confirmada.
    let d = decide(
        &entry("Drive/Base/nota.md", 365, now),
        now,
        90,
        &pins,
        true,
        false,
        false,
    );
    assert!(!d.remove);
    assert_eq!(d.reason, Some(KeepReason::PinnedFolder));

    // Dentro do prazo: mantém (15 dias não remove mais: padrão é 90).
    let d = decide(
        &entry("Fotos/nova.jpg", 15, now),
        now,
        90,
        &pins,
        true,
        false,
        false,
    );
    assert!(!d.remove);
    assert_eq!(d.reason, Some(KeepReason::TooRecent));

    // Prazo configurável por dispositivo: 30 dias remove aos 31.
    let d = decide(
        &entry("Fotos/media.jpg", 31, now),
        now,
        30,
        &pins,
        true,
        false,
        false,
    );
    assert!(d.remove);
}

async fn spawn() -> (tempfile::TempDir, Config, Database, String) {
    let temp = tempdir().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (temp, config, db, format!("http://{}", addr))
}

#[tokio::test]
async fn api_retencao_por_dispositivo_e_manifesto() {
    let (_temp, _config, _db, base) = spawn().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // Sem configuração: padrão 90.
    let v: Value = client
        .get(format!("{}/api/sync/retention?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["retention_days"], 90);

    let res = client
        .put(format!("{}/api/sync/retention", base))
        .json(&json!({"device_id": "tablet", "retention_days": 30}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);

    let v: Value = client
        .get(format!("{}/api/sync/retention?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["retention_days"], 30);
    // Outro dispositivo não herda.
    let v: Value = client
        .get(format!("{}/api/sync/retention?device_id=celular", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["retention_days"], 90);

    // Valor inválido é 400.
    let res = client
        .put(format!("{}/api/sync/retention", base))
        .json(&json!({"device_id": "tablet", "retention_days": 0}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::BAD_REQUEST);

    // Manifesto traz o prazo do dispositivo.
    let manifest: Value = client
        .get(format!("{}/api/sync/manifest?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest["retention_days"], 30);
}

#[tokio::test]
async fn check_so_confirma_com_arquivo_fisico_integro() {
    let (_temp, config, db, base) = spawn().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let bytes = b"conteudo integro da foto";
    let hash = hex::encode(Sha256::digest(bytes));
    let physical = config.storage_dir.join("users/default/Fotos/foto.jpg");
    std::fs::create_dir_all(physical.parent().unwrap()).unwrap();
    std::fs::write(&physical, bytes).unwrap();
    db.record_file(
        "default",
        "users/default/Fotos/foto.jpg",
        "foto.jpg",
        bytes.len() as i64,
        &hash,
        "image/jpeg",
    )
    .unwrap();

    let res = client
        .head(format!("{}/api/files/check/{}", base, hash))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);

    // Conteúdo adulterado: registro existe, hash não confere -> 404,
    // o dispositivo não pode apagar a cópia local.
    std::fs::write(&physical, b"conteudo adulterado!!!!!").unwrap();
    let res = client
        .head(format!("{}/api/files/check/{}", base, hash))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::NOT_FOUND);

    // Arquivo físico ausente com registro órfão -> 404.
    std::fs::remove_file(&physical).unwrap();
    let res = client
        .head(format!("{}/api/files/check/{}", base, hash))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::NOT_FOUND);
}
