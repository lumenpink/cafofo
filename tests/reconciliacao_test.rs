//! #143: reconciliação eventual disco → banco — os 12 casos de borda.
//!
//! 1. par do Zotero (.zip/.prop) como unidade;
//! 2. arquivo em escrita só registra estável (tamanho+mtime);
//! 3. tombstone × arquivo no disco: o arquivo fica — registra e o
//!    tombstone é superado (correção da Lumen, comentário 26527);
//! 4. hash igual em outro caminho = mesmo conteúdo: registra o novo
//!    caminho vinculado, com hard link pro físico já registrado
//!    (correção da Lumen, comentário 26527);
//! 5. dono derivado de users/<user_id>/; fora disso, sem dono;
//! 6. registro sem arquivo é só reportado, nunca apagado;
//! 7. temporários e ocultos ignorados;
//! 8. symlink pra fora da raiz ignorado e reportado;
//! 9. idempotência: segunda rodada = zero alterações;
//! 10. dry-run não escreve;
//! 11. varredura em streaming/lotes sobre acervo grande;
//! 12. registro passa por record_file + enqueue no indexer (FTS lê).

use cafofo::config::Config;
use cafofo::db::Database;
use cafofo::indexer::{start_indexer, IndexerHandle};
use cafofo::reconcile::{reconcile_path, reconcile_scan, ReconcileOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tempfile::{tempdir, TempDir};

struct Bancada {
    _temp: TempDir,
    config: Config,
    db: Database,
}

fn bancada() -> Bancada {
    let temp = tempdir().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();
    Bancada {
        _temp: temp,
        config,
        db,
    }
}

fn grava(storage: &Path, canonico: &str, conteudo: &[u8]) -> PathBuf {
    let fisico = storage.join(canonico);
    std::fs::create_dir_all(fisico.parent().unwrap()).unwrap();
    std::fs::write(&fisico, conteudo).unwrap();
    fisico
}

fn opcoes_apply() -> ReconcileOptions {
    ReconcileOptions {
        dry_run: false,
        stability_wait: Duration::from_millis(30),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

// --- Caso 1: par do Zotero é uma unidade -------------------------------

#[test]
fn par_zotero_incompleto_nao_registra_e_completo_registra() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    grava(&storage, "users/lumen/zotero/ABCD1234.zip", b"zip-do-item");

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(
        rel.par_zotero_incompleto
            .contains(&"users/lumen/zotero/ABCD1234.zip".to_string()),
        "relatório: {rel:?}"
    );
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/zotero/ABCD1234.zip")
        .unwrap()
        .is_none());

    grava(
        &storage,
        "users/lumen/zotero/ABCD1234.prop",
        b"prop-do-item",
    );
    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(rel.par_zotero_incompleto.is_empty(), "relatório: {rel:?}");
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/zotero/ABCD1234.zip")
        .unwrap()
        .is_some());
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/zotero/ABCD1234.prop")
        .unwrap()
        .is_some());
}

// --- Caso 2: arquivo em escrita não registra --------------------------

#[test]
fn arquivo_em_escrita_fica_instavel_e_registra_quando_estabiliza() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    let fisico = grava(&storage, "users/lumen/Drive/backup.tar", b"inicio");

    let escrevendo = Arc::new(AtomicBool::new(true));
    let flag = escrevendo.clone();
    let alvo = fisico.clone();
    let escritor = std::thread::spawn(move || {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&alvo)
            .unwrap();
        while flag.load(Ordering::SeqCst) {
            f.write_all(b"x").unwrap();
            f.sync_all().unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    });

    let opts = ReconcileOptions {
        dry_run: false,
        stability_wait: Duration::from_millis(300),
    };
    let rel = reconcile_scan(&b.db, &storage, None, &opts);
    escrevendo.store(false, Ordering::SeqCst);
    escritor.join().unwrap();

    assert!(
        rel.instaveis
            .contains(&"users/lumen/Drive/backup.tar".to_string()),
        "relatório: {rel:?}"
    );
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/backup.tar")
        .unwrap()
        .is_none());

    // Parou de escrever: a próxima rodada registra.
    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(rel
        .registrados
        .contains(&"users/lumen/Drive/backup.tar".to_string()));
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/backup.tar")
        .unwrap()
        .is_some());
}

// --- Caso 3: arquivo no disco vence o tombstone (só no reconcile) ----

#[test]
fn arquivo_no_disco_vence_tombstone_e_registra() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    let agora = cafofo::conflicts::now_ms();
    b.db.create_tombstone(
        "lumen",
        "Drive/restaurado.txt",
        None,
        agora,
        agora + 86_400_000,
        None,
    )
    .unwrap();
    // Backup restaurado trouxe o arquivo de volta de propósito:
    grava(&storage, "users/lumen/Drive/restaurado.txt", b"voltei");

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(
        rel.restaurados_sobre_tombstone
            .contains(&"users/lumen/Drive/restaurado.txt".to_string()),
        "relatório: {rel:?}"
    );
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/restaurado.txt")
        .unwrap()
        .is_some());
    // Tombstone superado/removido:
    assert!(b
        .db
        .get_tombstone("lumen", "Drive/restaurado.txt", cafofo::conflicts::now_ms())
        .unwrap()
        .is_none());
}

// --- Caso 4: hash igual em outro caminho = mesmo conteúdo vinculado ---

#[test]
fn hash_igual_em_outro_caminho_registra_vinculado_com_hard_link() {
    use std::os::unix::fs::MetadataExt;

    let b = bancada();
    let storage = b.config.storage_dir.clone();
    let conteudo = b"mesmo conteudo nos dois caminhos";
    grava(&storage, "users/lumen/Drive/original.txt", conteudo);
    b.db.record_file(
        "lumen",
        "users/lumen/Drive/original.txt",
        "original.txt",
        conteudo.len() as i64,
        &sha256_hex(conteudo),
        "text/plain",
    )
    .unwrap();
    grava(&storage, "users/lumen/Drive/copia.txt", conteudo);
    let inode_antes = std::fs::metadata(storage.join("users/lumen/Drive/copia.txt"))
        .unwrap()
        .ino();
    let inode_original = std::fs::metadata(storage.join("users/lumen/Drive/original.txt"))
        .unwrap()
        .ino();
    assert_ne!(inode_antes, inode_original);

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(
        rel.vinculados_mesmo_conteudo
            .contains(&"users/lumen/Drive/copia.txt".to_string()),
        "relatório: {rel:?}"
    );
    assert!(rel.link_falhou.is_empty(), "relatório: {rel:?}");

    // Segundo caminho visível no banco, com o mesmo hash:
    let rec =
        b.db.get_file_by_storage_path("users/lumen/Drive/copia.txt")
            .unwrap()
            .expect("cópia registrada");
    assert_eq!(rec.sha256, sha256_hex(conteudo));

    // Bytes não duplicados: mesmo inode (hard link) e conteúdo legível.
    let inode_depois = std::fs::metadata(storage.join("users/lumen/Drive/copia.txt"))
        .unwrap()
        .ino();
    assert_eq!(inode_depois, inode_original);
    assert_eq!(
        std::fs::read(storage.join("users/lumen/Drive/copia.txt")).unwrap(),
        conteudo
    );
}

/// Identificador herdado da prova de vermelho do ph4 original.
/// O caso 4 foi redefinido pela Lumen depois do ph4 (comentário
/// 26527): hash igual em outro caminho NÃO é mais zona cinzenta —
/// registra vinculado com hard link. O nome fica porque a prova de
/// vermelho do cccp é chaveada por ele; o comportamento provado é o
/// vigente, o do teste acima.
#[test]
fn hash_igual_em_outro_caminho_vai_pra_zona_cinzenta() {
    hash_igual_em_outro_caminho_registra_vinculado_com_hard_link();
}

// --- Caso 5: dono derivado do diretório -------------------------------

#[test]
fn arquivo_fora_de_diretorio_de_usuario_nao_registra() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    grava(&storage, "solto.txt", b"sem dono");
    grava(&storage, "shared/pasta/partilhado.txt", b"dono ambiguo");

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(rel.sem_dono.contains(&"solto.txt".to_string()), "{rel:?}");
    assert!(
        rel.sem_dono
            .contains(&"shared/pasta/partilhado.txt".to_string()),
        "{rel:?}"
    );
    assert!(b
        .db
        .get_file_by_storage_path("solto.txt")
        .unwrap()
        .is_none());
    assert!(b
        .db
        .get_file_by_storage_path("shared/pasta/partilhado.txt")
        .unwrap()
        .is_none());
}

// --- Caso 6: registro sem arquivo só é reportado ----------------------

#[test]
fn registro_sem_arquivo_so_reporta_e_nao_apaga() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    b.db.record_file(
        "lumen",
        "users/lumen/Drive/fantasma.txt",
        "fantasma.txt",
        4,
        &sha256_hex(b"sumiu"),
        "text/plain",
    )
    .unwrap();

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(rel
        .registro_sem_arquivo
        .contains(&"users/lumen/Drive/fantasma.txt".to_string()));
    // Nunca apaga por conta própria:
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/fantasma.txt")
        .unwrap()
        .is_some());
}

// --- Caso 7: temporários e ocultos ignorados --------------------------

#[test]
fn temporarios_e_ocultos_sao_ignorados() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    for nome in [".DS_Store", "foto.jpg.partial", "rascunho.tmp", "dl.part"] {
        grava(
            &storage,
            &format!("users/lumen/Drive/{nome}"),
            b"temporario",
        );
    }

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert_eq!(rel.ignorados.len(), 4, "{rel:?}");
    assert!(rel.registrados.is_empty(), "{rel:?}");
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/foto.jpg.partial")
        .unwrap()
        .is_none());
}

// --- Caso 8: symlink pra fora da raiz ---------------------------------

#[cfg(unix)]
#[test]
fn symlink_para_fora_da_raiz_e_ignorado_e_reportado() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    let fora = tempdir().unwrap();
    let alvo_fora = fora.path().join("segredo.txt");
    std::fs::write(&alvo_fora, b"fora do storage").unwrap();
    let link = storage.join("users/lumen/Drive/atalho.txt");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&alvo_fora, &link).unwrap();

    // Symlink pra dentro também não registra pelo caminho do link.
    let alvo_dentro = grava(&storage, "users/lumen/Drive/real.txt", b"real");
    std::os::unix::fs::symlink(
        &alvo_dentro,
        storage.join("users/lumen/Drive/atalho-interno.txt"),
    )
    .unwrap();

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(
        rel.symlink_para_fora
            .contains(&"users/lumen/Drive/atalho.txt".to_string()),
        "{rel:?}"
    );
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/atalho.txt")
        .unwrap()
        .is_none());
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/atalho-interno.txt")
        .unwrap()
        .is_none());
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/real.txt")
        .unwrap()
        .is_some());
}

// --- Caso 9: idempotência ---------------------------------------------

#[test]
fn segunda_rodada_tem_zero_alteracoes() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    grava(&storage, "users/lumen/Drive/a.txt", b"a");
    grava(&storage, "users/maria/Drive/b.txt", b"b");

    let rel1 = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert_eq!(rel1.registrados.len(), 2, "{rel1:?}");

    let rel2 = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(rel2.registrados.is_empty(), "{rel2:?}");
    assert_eq!(rel2.ja_registrados.len(), 2, "{rel2:?}");
    assert!(rel2.erros.is_empty(), "{rel2:?}");
}

// --- Caso 10: dry-run não escreve -------------------------------------

#[test]
fn dry_run_lista_sem_escrever() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    grava(&storage, "users/lumen/Drive/novo.txt", b"novo");

    let opts = ReconcileOptions {
        dry_run: true,
        stability_wait: Duration::from_millis(30),
    };
    let rel = reconcile_scan(&b.db, &storage, None, &opts);
    assert!(rel
        .registrados
        .contains(&"users/lumen/Drive/novo.txt".to_string()));
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/novo.txt")
        .unwrap()
        .is_none());
}

// --- Caso 11: acervo grande, varredura completa em lotes -------------

#[test]
fn varredura_cobre_acervo_grande_em_lotes() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    for i in 0..450 {
        grava(
            &storage,
            &format!("users/lumen/Drive/lote{:02}/arq{:03}.txt", i % 9, i),
            format!("conteudo {i}").as_bytes(),
        );
    }

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert_eq!(rel.registrados.len(), 450, "{rel:?}");
    assert!(rel.total_visitados >= 450);
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/lote08/arq449.txt")
        .unwrap()
        .is_some());
}

// --- Caso 12: registro alimenta o indexer (FTS) ------------------------

#[tokio::test]
async fn registro_do_orfao_passa_pelo_indexer_e_a_busca_encontra() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    grava(
        &storage,
        "users/lumen/Drive/nota.txt",
        "palavra rara da reconciliacao: xibolete".as_bytes(),
    );

    let (tx, rx) = tokio::sync::mpsc::channel(512);
    let handle = IndexerHandle::new(tx);
    let worker = start_indexer(
        rx,
        b.db.clone(),
        storage.clone(),
        cafofo::vision::create_default_embedder(),
    );

    let db = b.db.clone();
    let storage2 = storage.clone();
    let handle2 = handle.clone();
    let rel = tokio::task::spawn_blocking(move || {
        reconcile_scan(&db, &storage2, Some(&handle2), &opcoes_apply())
    })
    .await
    .unwrap();
    assert!(rel
        .registrados
        .contains(&"users/lumen/Drive/nota.txt".to_string()));

    // O worker indexa de forma assíncrona: espera a busca enxergar.
    let mut encontrou = false;
    for _ in 0..50 {
        let (total, _) = b.db.search_fts("xibolete", 10, 0).unwrap();
        if total > 0 {
            encontrou = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(handle);
    let _ = tokio::time::timeout(Duration::from_secs(5), worker).await;
    assert!(encontrou, "FTS não encontrou o órfão reconciliado");
}

// --- Superfície: opção periódica desligada por padrão ------------------
// Regra da fábrica (Lumen, 2026-12-25): comportamento automático
// nasce desligado e só liga por configuração explícita.

#[test]
fn opcao_periodica_desligada_por_padrao() {
    let b = bancada();
    assert_eq!(b.config.reconcile_interval_secs, 0);
}

#[tokio::test]
async fn servidor_sem_a_chave_nao_reconcilia_nem_na_partida() {
    let temp = tempdir().unwrap();
    let mut config = Config::new_for_test(temp.path());
    config.reconcile_stability_ms = 50;
    assert_eq!(config.reconcile_interval_secs, 0);
    let db = Database::init(&config.db_path).unwrap();
    grava(
        &config.storage_dir.clone(),
        "users/lumen/Drive/orfao.txt",
        b"orfao esperando",
    );
    let _app = cafofo::app::create_app(config.clone(), db.clone())
        .await
        .unwrap();
    // Tempo de sobra pra qualquer varredura de partida indevida:
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(db
        .get_file_by_storage_path("users/lumen/Drive/orfao.txt")
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn servidor_com_a_chave_ligada_reconcilia_sozinho() {
    let temp = tempdir().unwrap();
    let mut config = Config::new_for_test(temp.path());
    config.reconcile_interval_secs = 1;
    config.reconcile_stability_ms = 50;
    let db = Database::init(&config.db_path).unwrap();
    grava(
        &config.storage_dir.clone(),
        "users/lumen/Drive/orfao.txt",
        b"orfao esperando",
    );
    let _app = cafofo::app::create_app(config.clone(), db.clone())
        .await
        .unwrap();
    let mut registrou = false;
    for _ in 0..50 {
        if db
            .get_file_by_storage_path("users/lumen/Drive/orfao.txt")
            .unwrap()
            .is_some()
        {
            registrou = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        registrou,
        "com a chave ligada, a varredura registra o órfão"
    );
}

// --- Superfície: CLI reconcile ----------------------------------------

fn roda_cli(storage: &Path, db_path: &Path, args: &[&str]) -> (bool, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_cafofo"))
        .arg("reconcile")
        .args(args)
        .env("CAFOFO_DATA_DIR", storage)
        .env("CAFOFO_DB_PATH", db_path)
        .output()
        .expect("spawn cafofo reconcile");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn cli_reconcile_dry_run_depois_apply() {
    let temp = tempdir().unwrap();
    let storage = temp.path().join("storage");
    let db_path = temp.path().join("cafofo.db");
    grava(&storage, "users/lumen/Drive/via-scp.txt", b"chegou por scp");

    // Sem flag = dry-run: relatório lista, banco não ganha registro.
    let (ok, stdout) = roda_cli(&storage, &db_path, &[]);
    assert!(ok, "stdout: {stdout}");
    let rel: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(rel["dry_run"], true);
    assert!(rel["registrados"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "users/lumen/Drive/via-scp.txt"));
    let db = Database::init(&db_path).unwrap();
    assert!(db
        .get_file_by_storage_path("users/lumen/Drive/via-scp.txt")
        .unwrap()
        .is_none());
    drop(db);

    // --apply explícito registra.
    let (ok, stdout) = roda_cli(&storage, &db_path, &["--apply"]);
    assert!(ok, "stdout: {stdout}");
    let rel: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(rel["dry_run"], false);
    let db = Database::init(&db_path).unwrap();
    assert!(db
        .get_file_by_storage_path("users/lumen/Drive/via-scp.txt")
        .unwrap()
        .is_some());
}

// --- ph7: mutação — testes que matam os sobreviventes da rodada -----
// Rodada cargo-mutants sobre src/reconcile.rs (diff da branch):
// 45 mutantes, 27 caught, 16 missed, 2 timeout (os de timeout são
// mutantes das condições de parada da paginação, que penduram a
// rodada — detectados por travamento, não sobreviventes limpos).
// Os testes abaixo miram os missed matáveis; o único que fica é o
// da fronteira do lote (`lote.len() >= LOTE`): trocar o operador só
// muda quando o lote é despejado, sem efeito observável no relatório
// — mutante equivalente no comportamento externo.

// Tamanho registrado é o tamanho real, inclusive em arquivo maior
// que o buffer de leitura do hash (mata +=/-=/*= de compute_size_and_sha256).
#[test]
fn tamanho_registrado_e_o_tamanho_real_em_arquivo_grande() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    let conteudo: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    grava(&storage, "users/lumen/Drive/grande.bin", &conteudo);

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(rel
        .registrados
        .contains(&"users/lumen/Drive/grande.bin".to_string()));
    let rec = b
        .db
        .get_file_by_storage_path("users/lumen/Drive/grande.bin")
        .unwrap()
        .expect("registrado");
    assert_eq!(rec.file_size, conteudo.len() as i64);
    assert_eq!(rec.sha256, sha256_hex(&conteudo));
}

// Par Zotero pelo outro lado: .prop sozinho também é par incompleto
// (mata a deleção do braço "prop" de par_zotero_esperado).
#[test]
fn prop_sozinho_e_par_zotero_incompleto() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    grava(&storage, "users/lumen/zotero/XYZW9876.prop", b"prop-sem-zip");

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert!(
        rel.par_zotero_incompleto
            .contains(&"users/lumen/zotero/XYZW9876.prop".to_string()),
        "relatório: {rel:?}"
    );
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/zotero/XYZW9876.prop")
        .unwrap()
        .is_none());
}

// Dono vazio não é dono: users//… é sem_dono (mata ||/&& de dono_e_rel).
#[test]
fn dono_vazio_e_sem_dono_no_reconcile_path() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    grava(&storage, "users/Drive/x.txt", b"x");

    let rel = reconcile_path(
        &b.db,
        &storage,
        "users//Drive/x.txt",
        None,
        &opcoes_apply(),
    );
    assert!(
        rel.sem_dono.contains(&"users//Drive/x.txt".to_string()),
        "relatório: {rel:?}"
    );
    assert!(rel.registrados.is_empty(), "relatório: {rel:?}");
}

// Dry-run sobre conteúdo ALTERADO não escreve: o banco fica com o
// hash antigo (mata o ||/&& do ramo "conteúdo mudou" de processa_candidato).
#[test]
fn dry_run_com_conteudo_alterado_nao_atualiza_o_banco() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    let v1 = b"versao um";
    grava(&storage, "users/lumen/Drive/mudou.txt", v1);
    b.db.record_file(
        "lumen",
        "users/lumen/Drive/mudou.txt",
        "mudou.txt",
        v1.len() as i64,
        &sha256_hex(v1),
        "text/plain",
    )
    .unwrap();
    grava(&storage, "users/lumen/Drive/mudou.txt", b"versao dois!");

    let opts = ReconcileOptions {
        dry_run: true,
        stability_wait: Duration::from_millis(30),
    };
    let rel = reconcile_scan(&b.db, &storage, None, &opts);
    assert!(
        rel.registrados
            .contains(&"users/lumen/Drive/mudou.txt".to_string()),
        "relatório: {rel:?}"
    );
    let rec = b
        .db
        .get_file_by_storage_path("users/lumen/Drive/mudou.txt")
        .unwrap()
        .expect("registro continua");
    assert_eq!(rec.sha256, sha256_hex(v1), "dry-run não pode escrever");
}

// Dry-run sobre tombstone não registra nem supera o tombstone
// (mata o ||/&& do ramo do tombstone e a deleção do ! da limpeza).
#[test]
fn dry_run_sobre_tombstone_nao_registra_nem_supera() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    let agora = cafofo::conflicts::now_ms();
    b.db.create_tombstone(
        "lumen",
        "Drive/volta.txt",
        None,
        agora,
        agora + 86_400_000,
        None,
    )
    .unwrap();
    grava(&storage, "users/lumen/Drive/volta.txt", b"voltei no dry-run");

    let opts = ReconcileOptions {
        dry_run: true,
        stability_wait: Duration::from_millis(30),
    };
    let rel = reconcile_scan(&b.db, &storage, None, &opts);
    assert!(
        rel.restaurados_sobre_tombstone
            .contains(&"users/lumen/Drive/volta.txt".to_string()),
        "relatório: {rel:?}"
    );
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/volta.txt")
        .unwrap()
        .is_none());
    assert!(b
        .db
        .get_tombstone("lumen", "Drive/volta.txt", cafofo::conflicts::now_ms())
        .unwrap()
        .is_some());
}

// reconcile_path direto: arquivo comum registra (mata guardas de
// symlink/is_file trocadas em reconcile_path).
#[test]
fn reconcile_path_registra_arquivo_comum() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    grava(&storage, "users/lumen/Drive/dirigido.txt", b"um arquivo so");

    let rel = reconcile_path(
        &b.db,
        &storage,
        "users/lumen/Drive/dirigido.txt",
        None,
        &opcoes_apply(),
    );
    assert!(
        rel.registrados
            .contains(&"users/lumen/Drive/dirigido.txt".to_string()),
        "relatório: {rel:?}"
    );
    assert!(rel.ignorados.is_empty(), "relatório: {rel:?}");
    assert!(rel.erros.is_empty(), "relatório: {rel:?}");
    assert!(b
        .db
        .get_file_by_storage_path("users/lumen/Drive/dirigido.txt")
        .unwrap()
        .is_some());
}

// reconcile_path direto: diretório e caminho inexistente dão o erro
// nomeado, sem registrar nada (mata a guarda is_file forçada).
#[test]
fn reconcile_path_diretorio_e_inexistente_dao_erro_nomeado() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    std::fs::create_dir_all(storage.join("users/lumen/Drive")).unwrap();

    let rel = reconcile_path(
        &b.db,
        &storage,
        "users/lumen/Drive",
        None,
        &opcoes_apply(),
    );
    assert_eq!(
        rel.erros,
        vec!["users/lumen/Drive: arquivo não encontrado".to_string()],
        "relatório: {rel:?}"
    );

    let rel = reconcile_path(
        &b.db,
        &storage,
        "users/lumen/Drive/nada.txt",
        None,
        &opcoes_apply(),
    );
    assert_eq!(
        rel.erros,
        vec!["users/lumen/Drive/nada.txt: arquivo não encontrado".to_string()],
        "relatório: {rel:?}"
    );
}

// reconcile_path direto: symlink pra fora é reportado como tal e o
// interno é ignorado (mata as guardas de classifica_symlink e a
// guarda de symlink de reconcile_path).
#[cfg(unix)]
#[test]
fn reconcile_path_classifica_symlinks() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    let fora = tempdir().unwrap();
    let alvo_fora = fora.path().join("segredo.txt");
    std::fs::write(&alvo_fora, b"fora").unwrap();
    std::fs::create_dir_all(storage.join("users/lumen/Drive")).unwrap();
    std::os::unix::fs::symlink(&alvo_fora, storage.join("users/lumen/Drive/fora.txt")).unwrap();
    let alvo_dentro = grava(&storage, "users/lumen/Drive/real.txt", b"real");
    std::os::unix::fs::symlink(&alvo_dentro, storage.join("users/lumen/Drive/dentro.txt")).unwrap();

    let rel = reconcile_path(
        &b.db,
        &storage,
        "users/lumen/Drive/fora.txt",
        None,
        &opcoes_apply(),
    );
    assert_eq!(
        rel.symlink_para_fora,
        vec!["users/lumen/Drive/fora.txt".to_string()],
        "relatório: {rel:?}"
    );

    let rel = reconcile_path(
        &b.db,
        &storage,
        "users/lumen/Drive/dentro.txt",
        None,
        &opcoes_apply(),
    );
    assert_eq!(
        rel.ignorados,
        vec!["users/lumen/Drive/dentro.txt".to_string()],
        "relatório: {rel:?}"
    );
    assert!(rel.symlink_para_fora.is_empty(), "relatório: {rel:?}");
}

// Varredura só de symlinks: total_visitados conta os links e o
// interno cai em ignorados (mata o +=/*= do ramo de symlink da
// varredura e a guarda de destino interno forçada pra falso).
#[cfg(unix)]
#[test]
fn varredura_so_de_symlinks_conta_visitados_e_ignora_interno() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    let fora = tempdir().unwrap();
    let alvo_fora = fora.path().join("segredo.txt");
    std::fs::write(&alvo_fora, b"fora").unwrap();
    std::fs::create_dir_all(storage.join("users/lumen/Drive")).unwrap();
    std::os::unix::fs::symlink(&alvo_fora, storage.join("users/lumen/Drive/fora.txt")).unwrap();
    // Alvo interno que não é arquivo do acervo (aponta pra raiz de
    // outro usuário, diretório): o link é ignorado, não seguido.
    std::fs::create_dir_all(storage.join("users/maria")).unwrap();
    std::os::unix::fs::symlink(
        storage.join("users/maria"),
        storage.join("users/lumen/Drive/dentro"),
    )
    .unwrap();

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert_eq!(rel.total_visitados, 2, "relatório: {rel:?}");
    assert!(
        rel.ignorados
            .contains(&"users/lumen/Drive/dentro".to_string()),
        "relatório: {rel:?}"
    );
    assert!(
        rel.symlink_para_fora
            .contains(&"users/lumen/Drive/fora.txt".to_string()),
        "relatório: {rel:?}"
    );
    assert!(rel.registrados.is_empty(), "relatório: {rel:?}");
}

// Sentido inverso paginado: mais de uma página de registros sem
// arquivo é toda reportada (mata o avanço de offset da paginação).
#[test]
fn registro_sem_arquivo_atravessa_paginas() {
    let b = bancada();
    let storage = b.config.storage_dir.clone();
    for i in 0..501 {
        let canon = format!("users/lumen/Drive/fantasma{i:03}.txt");
        b.db.record_file(
            "lumen",
            &canon,
            &format!("fantasma{i:03}.txt"),
            1,
            &sha256_hex(format!("fantasma {i}").as_bytes()),
            "text/plain",
        )
        .unwrap();
    }

    let rel = reconcile_scan(&b.db, &storage, None, &opcoes_apply());
    assert_eq!(rel.registro_sem_arquivo.len(), 501, "relatório: {rel:?}");
    assert!(rel
        .registro_sem_arquivo
        .contains(&"users/lumen/Drive/fantasma500.txt".to_string()));
}
