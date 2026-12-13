//! Drive Linux FUSE (#61): núcleo testável sem montar — árvore do
//! manifesto, cache integral de pasta fixada, sob demanda, fila
//! offline, conflito e tombstone; e o cliente HTTP contra o
//! servidor real. A montagem FUSE em si não roda aqui (sem
//! `/dev/fuse` no ambiente), declarado na spec.

use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use mocambo::drive::{
    sha256_hex, DriveConfig, DriveCore, DriveError, HttpRemote, Remote, RemoteFile, RemoteManifest,
    UploadOutcome,
};
use std::collections::HashMap;
use std::sync::Mutex;
use tempfile::tempdir;
use tokio::net::TcpListener;

#[derive(Clone)]
struct FakeFile {
    bytes: Vec<u8>,
    mtime: i64,
}

#[derive(Default)]
struct FakeState {
    files: HashMap<String, FakeFile>,
    pinned: Vec<String>,
    tombstones: Vec<String>,
    online: bool,
    downloads: Vec<String>,
}

/// Servidor falso com a mesma semântica declarada: manifesto,
/// download, upload adjudicado por horário declarado (#60) e
/// tombstone (#67). Offline = todo método erra.
struct FakeRemote {
    state: Mutex<FakeState>,
}

impl FakeRemote {
    fn new() -> Self {
        Self {
            state: Mutex::new(FakeState {
                online: true,
                ..Default::default()
            }),
        }
    }
    fn put(&self, path: &str, bytes: &[u8], mtime: i64) {
        self.state.lock().unwrap().files.insert(
            path.to_string(),
            FakeFile {
                bytes: bytes.to_vec(),
                mtime,
            },
        );
    }
    fn pin(&self, path: &str) {
        self.state.lock().unwrap().pinned.push(path.to_string());
    }
    fn set_online(&self, online: bool) {
        self.state.lock().unwrap().online = online;
    }
    fn tombstone(&self, path: &str) {
        let mut s = self.state.lock().unwrap();
        s.files.remove(path);
        s.tombstones.push(path.to_string());
    }
    fn content(&self, path: &str) -> Option<Vec<u8>> {
        self.state
            .lock()
            .unwrap()
            .files
            .get(path)
            .map(|f| f.bytes.clone())
    }
    fn downloads(&self) -> Vec<String> {
        self.state.lock().unwrap().downloads.clone()
    }
}

impl Remote for FakeRemote {
    fn manifest(&self) -> Result<RemoteManifest, String> {
        let s = self.state.lock().unwrap();
        if !s.online {
            return Err("offline".into());
        }
        let files = s
            .files
            .iter()
            .map(|(path, f)| RemoteFile {
                path: path.clone(),
                sha256: sha256_hex(&f.bytes),
                size: f.bytes.len() as i64,
                mtime: f.mtime,
                pinned: mocambo::sync::is_pinned(path, &s.pinned),
                favorite: false,
            })
            .collect();
        Ok(RemoteManifest {
            pinned: s.pinned.clone(),
            files,
            tombstones: s.tombstones.clone(),
        })
    }
    fn download(&self, path: &str) -> Result<Vec<u8>, String> {
        let mut s = self.state.lock().unwrap();
        if !s.online {
            return Err("offline".into());
        }
        s.downloads.push(path.to_string());
        s.files
            .get(path)
            .map(|f| f.bytes.clone())
            .ok_or_else(|| "404".to_string())
    }
    fn upload(
        &self,
        path: &str,
        bytes: &[u8],
        base_sha256: Option<&str>,
        declared_mtime: i64,
    ) -> Result<UploadOutcome, String> {
        let mut s = self.state.lock().unwrap();
        if !s.online {
            return Err("offline".into());
        }
        if s.tombstones.iter().any(|t| t == path) {
            return Ok(UploadOutcome::Tombstoned);
        }
        if let Some(existing) = s.files.get(path) {
            let diverged = base_sha256 != Some(sha256_hex(&existing.bytes).as_str());
            if diverged && declared_mtime < existing.mtime {
                return Ok(UploadOutcome::Lost {
                    sha256: sha256_hex(&existing.bytes),
                });
            }
        }
        s.files.insert(
            path.to_string(),
            FakeFile {
                bytes: bytes.to_vec(),
                mtime: declared_mtime,
            },
        );
        Ok(UploadOutcome::Stored {
            sha256: sha256_hex(bytes),
        })
    }
    fn delete_everywhere(&self, path: &str) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        if !s.online {
            return Err("offline".into());
        }
        s.files.remove(path);
        if !s.tombstones.iter().any(|t| t == path) {
            s.tombstones.push(path.to_string());
        }
        Ok(())
    }
    fn ack_tombstones(&self, paths: &[String]) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        if !s.online {
            return Err("offline".into());
        }
        s.tombstones.retain(|t| !paths.contains(t));
        Ok(())
    }
}

fn open_drive(remote: FakeRemote, cache: &std::path::Path) -> DriveCore<FakeRemote> {
    DriveCore::open(
        remote,
        DriveConfig {
            cache_dir: cache.to_path_buf(),
            device_id: "notebook".into(),
            refresh_ttl_ms: 0,
        },
    )
    .unwrap()
}

#[test]
fn arvore_do_manifesto_e_cache_integral_so_da_fixada() {
    let dir = tempdir().unwrap();
    let remote = FakeRemote::new();
    remote.pin("Drive/Base");
    remote.put("Drive/Base/nota.md", b"nota integral", 1_000);
    remote.put("Drive/Base/sub/outra.md", b"outra", 1_000);
    remote.put("Drive/Fotos/foto.jpg", b"jpeg-sob-demanda", 1_000);
    let drive = open_drive(remote, dir.path());
    drive.refresh(true);

    // Árvore completa visível sem baixar o sob-demanda.
    let root = drive.list("").unwrap();
    assert_eq!(root.len(), 1);
    assert_eq!(root[0].name, "Drive");
    assert!(root[0].is_dir);
    let drive_dir = drive.list("Drive").unwrap();
    let names: Vec<&str> = drive_dir.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, vec!["Base", "Fotos"]);
    let fotos = drive.list("Drive/Fotos").unwrap();
    assert_eq!(fotos[0].name, "foto.jpg");
    assert!(!fotos[0].pinned);
    assert!(!fotos[0].cached, "sob demanda não baixa na listagem");
    assert!(
        !drive
            .remote()
            .downloads()
            .contains(&"Drive/Fotos/foto.jpg".to_string()),
        "refresh não baixa sob-demanda"
    );

    // Fixada: cache integral já no refresh, leitura não baixa de novo.
    let nota = drive.stat("Drive/Base/nota.md").unwrap();
    assert!(nota.pinned && nota.cached);
    assert_eq!(
        drive.read("Drive/Base/nota.md", 0, 100).unwrap(),
        b"nota integral"
    );
    assert_eq!(
        drive.read("Drive/Base/sub/outra.md", 0, 100).unwrap(),
        b"outra"
    );

    // Sob demanda: baixa na primeira leitura e fica em cache.
    assert_eq!(drive.read("Drive/Fotos/foto.jpg", 5, 3).unwrap(), b"sob");
    assert!(drive.stat("Drive/Fotos/foto.jpg").unwrap().cached);
}

#[test]
fn offline_fixada_le_escreve_e_fila_sobe_quando_volta() {
    let dir = tempdir().unwrap();
    let remote = FakeRemote::new();
    remote.pin("Drive/Base");
    remote.put("Drive/Base/nota.md", b"versao servidor", 1_000);
    remote.put("Drive/Fotos/foto.jpg", b"foto", 1_000);
    let drive = open_drive(remote, dir.path());
    drive.refresh(true);

    // Sem rede: refresh não derruba a árvore (snapshot), fixada lê,
    // sob-demanda sem cache é NotCached, escrita vai para a fila.
    drive.remote().set_online(false);
    drive.refresh(true);
    assert_eq!(
        drive.read("Drive/Base/nota.md", 0, 100).unwrap(),
        b"versao servidor"
    );
    assert_eq!(
        drive.read("Drive/Fotos/foto.jpg", 0, 100),
        Err(DriveError::NotCached)
    );
    drive
        .write("Drive/Base/nota.md", 0, b"editada offline por dias")
        .unwrap();
    drive.create("Drive/Base/nova.md").unwrap();
    drive
        .write("Drive/Base/nova.md", 0, b"nasceu offline")
        .unwrap();
    drive.flush();
    assert_eq!(drive.pending_count(), 2, "fila segura offline");
    assert_eq!(
        drive.read("Drive/Base/nota.md", 0, 100).unwrap(),
        b"editada offline por dias"
    );

    // Rede volta: refresh esvazia a fila com a regra do servidor.
    drive.remote().set_online(true);
    drive.refresh(true);
    assert_eq!(drive.pending_count(), 0);
    assert_eq!(
        drive.remote().content("Drive/Base/nota.md").unwrap(),
        b"editada offline por dias"
    );
    assert_eq!(
        drive.remote().content("Drive/Base/nova.md").unwrap(),
        b"nasceu offline"
    );
}

#[test]
fn conflito_lost_traz_vencedora_e_tombstone_apaga_cache() {
    let dir = tempdir().unwrap();
    let remote = FakeRemote::new();
    remote.pin("Drive/Base");
    remote.put("Drive/Base/nota.md", b"base", 1_000);
    remote.put("Drive/Base/apagada.md", b"vai sumir", 1_000);
    let drive = open_drive(remote, dir.path());
    drive.refresh(true);

    // Outro dispositivo editou mais tarde e apagou a outra em todos.
    drive.remote().put(
        "Drive/Base/nota.md",
        b"vencedora do servidor",
        9_999_999_999_999,
    );
    drive.remote().tombstone("Drive/Base/apagada.md");

    // Edição local com horário declarado antigo perde (#60): cache
    // volta a ser a vencedora, sem arquivo de conflito na árvore.
    drive
        .write("Drive/Base/nota.md", 0, b"perdedora local")
        .unwrap();
    drive.flush();
    assert_eq!(drive.pending_count(), 0);
    assert_eq!(
        drive.read("Drive/Base/nota.md", 0, 100).unwrap(),
        b"vencedora do servidor"
    );

    // Tombstone (#67): some da árvore e do cache, sem ressuscitar.
    drive.refresh(true);
    assert_eq!(
        drive.stat("Drive/Base/apagada.md"),
        Err(DriveError::NotFound)
    );
    assert_eq!(
        drive.read("Drive/Base/apagada.md", 0, 10),
        Err(DriveError::NotFound)
    );
}

#[test]
fn rename_mkdir_unlink_truncate_com_fila() {
    let dir = tempdir().unwrap();
    let remote = FakeRemote::new();
    remote.pin("Drive/Base");
    remote.put("Drive/Base/nota.md", b"conteudo original", 1_000);
    let drive = open_drive(remote, dir.path());
    drive.refresh(true);

    drive.mkdir("Drive/Base/Pasta Nova").unwrap();
    drive
        .rename("Drive/Base/nota.md", "Drive/Base/Pasta Nova/renomeada.md")
        .unwrap();
    drive.flush();
    assert_eq!(drive.pending_count(), 0);
    assert_eq!(
        drive
            .remote()
            .content("Drive/Base/Pasta Nova/renomeada.md")
            .unwrap(),
        b"conteudo original"
    );
    assert!(drive.remote().content("Drive/Base/nota.md").is_none());

    // Truncate + escrita parcial.
    drive
        .truncate("Drive/Base/Pasta Nova/renomeada.md", 8)
        .unwrap();
    drive
        .write("Drive/Base/Pasta Nova/renomeada.md", 8, b" editado")
        .unwrap();
    drive.flush();
    assert_eq!(
        drive
            .remote()
            .content("Drive/Base/Pasta Nova/renomeada.md")
            .unwrap(),
        b"conteudo editado"
    );

    // Unlink é apagar em todos (tombstone), rmdir só pasta local vazia.
    drive.unlink("Drive/Base/Pasta Nova/renomeada.md").unwrap();
    drive.flush();
    assert!(drive
        .remote()
        .content("Drive/Base/Pasta Nova/renomeada.md")
        .is_none());
    drive.rmdir("Drive/Base/Pasta Nova").unwrap();
    assert_eq!(
        drive.stat("Drive/Base/Pasta Nova"),
        Err(DriveError::NotFound)
    );

    // Erros de semântica.
    assert_eq!(drive.mkdir("Drive/Base"), Err(DriveError::Exists));
    assert_eq!(drive.unlink("Drive/Base"), Err(DriveError::IsDir));
    assert_eq!(
        drive.read("../etc/passwd", 0, 1),
        Err(DriveError::InvalidPath)
    );
}

#[tokio::test]
async fn cliente_http_contra_servidor_real() {
    let temp = tempdir().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config.clone(), db.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let base = format!("http://{}", addr);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // Semeia pelo WebDAV genérico e fixa a pasta para o dispositivo.
    for dir in ["Drive/Base", "Drive/Fotos"] {
        let res = client
            .request(
                reqwest::Method::from_bytes(b"MKCOL").unwrap(),
                format!("{}/dav/{}", base, dir),
            )
            .send()
            .await
            .unwrap();
        assert!(res.status().is_success(), "MKCOL {dir}: {}", res.status());
    }
    for (path, body) in [
        ("Drive/Base/nota.md", "nota do servidor"),
        ("Drive/Fotos/foto.jpg", "foto sob demanda"),
    ] {
        let res = client
            .put(format!("{}/dav/{}", base, path))
            .body(body)
            .send()
            .await
            .unwrap();
        assert!(
            res.status().is_success(),
            "PUT dav {path}: {}",
            res.status()
        );
    }
    let res = client
        .put(format!("{}/api/sync/pinned", base))
        .json(&serde_json::json!({"device_id": "notebook", "path": "Drive/Base"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);

    let cache = tempdir().unwrap();
    let remote = HttpRemote::new(&base, "", "notebook").unwrap();
    let drive = DriveCore::open(
        remote,
        DriveConfig {
            cache_dir: cache.path().to_path_buf(),
            device_id: "notebook".into(),
            refresh_ttl_ms: 0,
        },
    )
    .unwrap();
    // DriveCore é síncrono (callbacks FUSE): fora do runtime async.
    let drive = tokio::task::spawn_blocking(move || {
        drive.refresh(true);
        assert!(drive.stat("Drive/Base/nota.md").unwrap().cached);
        assert!(!drive.stat("Drive/Fotos/foto.jpg").unwrap().cached);
        assert_eq!(
            drive.read("Drive/Base/nota.md", 0, 100).unwrap(),
            b"nota do servidor"
        );
        assert_eq!(
            drive.read("Drive/Fotos/foto.jpg", 0, 100).unwrap(),
            b"foto sob demanda"
        );
        drive
            .write("Drive/Base/nota.md", 0, b"editada pela montagem")
            .unwrap();
        drive.flush();
        assert_eq!(drive.pending_count(), 0);
        drive.unlink("Drive/Fotos/foto.jpg").unwrap();
        drive.flush();
        assert_eq!(drive.pending_count(), 0);
        drive
    })
    .await
    .unwrap();
    drop(drive);

    let res = client
        .get(format!("{}/dav/Drive/Base/nota.md", base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.text().await.unwrap(), "editada pela montagem");
    // Quem apagou já sabe; o tombstone espera os outros dispositivos.
    let manifest: serde_json::Value = client
        .get(format!("{}/api/sync/manifest?device_id=tablet", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tombstones = manifest["tombstones"].as_array().unwrap();
    assert!(
        tombstones
            .iter()
            .any(|t| t["path"] == "Drive/Fotos/foto.jpg"),
        "unlink na montagem gera tombstone: {manifest}"
    );
}
