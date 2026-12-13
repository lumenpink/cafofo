use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::tempdir;
use tokio::net::TcpListener;

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

struct Harness {
    base: String,
    client: reqwest::Client,
    config: Config,
    _temp: tempfile::TempDir,
}

async fn harness() -> Harness {
    let temp = tempdir().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Harness {
        base: format!("http://{}", addr),
        client: reqwest::Client::builder().no_proxy().build().unwrap(),
        config,
        _temp: temp,
    }
}

impl Harness {
    async fn put_sync(
        &self,
        path: &str,
        body: &[u8],
        declared: i64,
        base_sha: Option<&str>,
    ) -> (reqwest::StatusCode, Value) {
        let mut req = self
            .client
            .put(format!("{}/api/sync/files/{}", self.base, path))
            .header("x-mocambo-declared-mtime", declared.to_string())
            .header("x-mocambo-device-id", "tablet")
            .body(body.to_vec());
        if let Some(base) = base_sha {
            req = req.header("x-mocambo-base-sha256", base);
        }
        let res = req.send().await.unwrap();
        let status = res.status();
        (status, res.json().await.unwrap())
    }

    fn current(&self, rel: &str) -> Vec<u8> {
        std::fs::read(self.config.user_dir("default").join(rel)).unwrap()
    }
}

#[tokio::test]
async fn conflito_mais_recente_vence_e_perdedora_fica_no_servidor() {
    let h = harness().await;
    let v1 = b"versao um";
    let (status, body) = h.put_sync("Drive/Base/nota.md", v1, 1_000, None).await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(body["outcome"], "accepted");

    // Edição com base certa: aceita sem conflito.
    let v2 = b"versao dois";
    let (status, body) = h
        .put_sync("Drive/Base/nota.md", v2, 2_000, Some(&sha(v1)))
        .await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(body["outcome"], "accepted");

    // Offline desde v1, editou depois (declarado 3000 > 2000): vence.
    let v3 = b"versao offline mais recente";
    let (status, body) = h
        .put_sync("Drive/Base/nota.md", v3, 3_000, Some(&sha(v1)))
        .await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(body["outcome"], "won");
    let conflict_id = body["conflict_id"].as_i64().unwrap();
    assert_eq!(h.current("Drive/Base/nota.md"), v3);

    // Perdedora baixável, com os dois horários auditáveis.
    let loser = h
        .client
        .get(format!(
            "{}/api/sync/conflicts/{}/loser",
            h.base, conflict_id
        ))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(loser.as_ref(), v2);

    let list: Value = h
        .client
        .get(format!("{}/api/sync/conflicts", h.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let c = &list["conflicts"][0];
    assert_eq!(c["path"], "Drive/Base/nota.md");
    assert_eq!(c["winner_declared_mtime"], 3_000);
    assert_eq!(c["loser_declared_mtime"], 2_000);
    assert!(c["winner_arrived_at"].as_i64().unwrap() > 0);
    assert!(c["loser_arrived_at"].as_i64().unwrap() > 0);
    assert_eq!(c["status"], "pending");

    // Nada de arquivo de conflito na árvore da usuária.
    let dir = h.config.user_dir("default").join("Drive/Base");
    let names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, vec!["nota.md".to_string()]);

    // Tela web lista o conflito.
    let page = h
        .client
        .get(format!("{}/conflitos", h.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("Conflitos"));
    assert!(page.contains("/api/sync/conflicts"));
}

#[tokio::test]
async fn conflito_mais_antigo_perde_restaurar_e_descartar() {
    let h = harness().await;
    let v1 = b"base";
    h.put_sync("Drive/nota.md", v1, 1_000, None).await;
    let v2 = b"atual mais recente";
    h.put_sync("Drive/nota.md", v2, 5_000, Some(&sha(v1))).await;

    // Chegou editado antes (declarado 2000 < 5000): perde, atual intacto.
    let velha = b"edicao velha offline";
    let (status, body) = h
        .put_sync("Drive/nota.md", velha, 2_000, Some(&sha(v1)))
        .await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT);
    assert_eq!(body["outcome"], "lost");
    let conflict_id = body["conflict_id"].as_i64().unwrap();
    assert_eq!(h.current("Drive/nota.md"), v2);

    // Restaurar: perdedora volta; vencedora vira nova perdedora pendente.
    let res = h
        .client
        .post(format!(
            "{}/api/sync/conflicts/{}/restore",
            h.base, conflict_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    assert_eq!(h.current("Drive/nota.md"), velha);
    let list: Value = h
        .client
        .get(format!("{}/api/sync/conflicts", h.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pending: Vec<&Value> = list["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["status"] == "pending")
        .collect();
    assert_eq!(pending.len(), 1);
    let new_id = pending[0]["id"].as_i64().unwrap();
    let loser = h
        .client
        .get(format!("{}/api/sync/conflicts/{}/loser", h.base, new_id))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(loser.as_ref(), v2);

    // Descartar apaga a cópia.
    let res = h
        .client
        .post(format!("{}/api/sync/conflicts/{}/discard", h.base, new_id))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let res = h
        .client
        .get(format!("{}/api/sync/conflicts/{}/loser", h.base, new_id))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn webdav_put_com_base_adjudica_pela_mesma_regra() {
    let h = harness().await;
    let v1 = b"base dav";
    h.put_sync("Drive/dav.md", v1, 1_000, None).await;
    let v2 = b"atual dav";
    h.put_sync("Drive/dav.md", v2, 5_000, Some(&sha(v1))).await;

    let res = h
        .client
        .put(format!("{}/dav/Drive/dav.md", h.base))
        .header("x-mocambo-declared-mtime", "2000")
        .header("x-mocambo-base-sha256", sha(v1))
        .body(b"velha via dav".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(h.current("Drive/dav.md"), v2);
}
