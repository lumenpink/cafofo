//! Reconciliação eventual disco → banco (#143).
//!
//! A indexação normal é por evento (WebDAV/pipelines). Este módulo é
//! o caminho de volta: varre o storage, registra em `files` o que
//! está no disco sem registro — pelo mesmo caminho dos uploads
//! (`record_file_with_metadata` + `enqueue` no indexer) — e reporta
//! o que não se resolve sozinho. Nunca apaga registro nem arquivo.
//!
//! Superfícies: o comando manual `cafofo reconcile [--dry-run|--apply]`
//! (o desenho principal; sem flag é dry-run) e a varredura periódica
//! opcional do servidor (`CAFOFO_RECONCILE_INTERVAL_SECS`, desligada
//! por padrão). Watcher em tempo real foi recusado: escrita direta no
//! disco é rara (correção de rumo da Lumen, comentário 26519 do #143).
//!
//! Casos de borda (comentários 26519/26527 do #143):
//! par do Zotero é unidade; arquivo em escrita só registra estável;
//! arquivo no disco vence tombstone (restaura e supera o tombstone —
//! só aqui; o anti-ressurreição de uploads do #67 não muda); hash
//! igual em outro caminho vincula o mesmo conteúdo com hard link,
//! como no WebDAV; dono sai de `users/<user_id>/`; registro sem
//! arquivo é só reportado; temporários/ocultos e symlinks não
//! registram; rodadas repetidas são idempotentes.

use crate::db::Database;
use crate::indexer::{IndexTask, IndexerHandle};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tracing::info;

/// Tamanho do lote da varredura: candidatos são coletados, a janela
/// de estabilidade passa uma vez por lote e cada lote é processado
/// antes de seguir a caminhada (streaming, progresso em log).
const LOTE: usize = 200;

/// Página da conferência de registros sem arquivo no disco.
const PAGINA_AUSENTES: usize = 500;

#[derive(Debug, Clone)]
pub struct ReconcileOptions {
    /// `true`: só lista o que faria; não escreve no banco, não cria
    /// hard link, não supera tombstone.
    pub dry_run: bool,
    /// Janela entre as duas leituras da checagem de estabilidade
    /// (tamanho + mtime) dentro da rodada.
    pub stability_wait: Duration,
}

impl Default for ReconcileOptions {
    fn default() -> Self {
        Self {
            dry_run: true,
            stability_wait: Duration::from_millis(1000),
        }
    }
}

/// Relatório de uma rodada de reconciliação. Cada categoria é uma
/// lista de caminhos canônicos (`users/<user_id>/…` ou relativos à
/// raiz do storage, quando nem dono têm).
#[derive(Debug, Clone, Default, Serialize)]
pub struct ReconcileReport {
    pub dry_run: bool,
    pub total_visitados: usize,
    /// Registrados nesta rodada (novos ou com conteúdo atualizado).
    pub registrados: Vec<String>,
    /// Já estavam registrados com o mesmo conteúdo.
    pub ja_registrados: Vec<String>,
    /// Mesmo conteúdo de um registro em outro caminho: caminho novo
    /// registrado e físico vinculado por hard link.
    pub vinculados_mesmo_conteudo: Vec<String>,
    /// O hard link do vínculo falhou; a cópia foi mantida e o caminho
    /// registrado mesmo assim.
    pub link_falhou: Vec<String>,
    /// Arquivo presente no disco com tombstone ativo: registrado e
    /// tombstone superado (o estado atual vence).
    pub restaurados_sobre_tombstone: Vec<String>,
    /// Tamanho/mtime mudaram entre as duas leituras: fica pra
    /// próxima rodada.
    pub instaveis: Vec<String>,
    /// `.zip`/`.prop` sob `zotero/` sem o par completo no disco.
    pub par_zotero_incompleto: Vec<String>,
    /// Fora de `users/<user_id>/`: dono não derivável do caminho.
    pub sem_dono: Vec<String>,
    /// Registro no banco sem arquivo no disco (só reportado).
    pub registro_sem_arquivo: Vec<String>,
    /// Temporários, ocultos e symlinks internos.
    pub ignorados: Vec<String>,
    /// Symlink cujo destino resolve pra fora da raiz do storage.
    pub symlink_para_fora: Vec<String>,
    /// Falhas de leitura/hash/banco, como `caminho: erro`.
    pub erros: Vec<String>,
}

impl ReconcileReport {
    fn novo(opts: &ReconcileOptions) -> Self {
        Self {
            dry_run: opts.dry_run,
            ..Self::default()
        }
    }

    /// Quantas alterações a rodada fez (ou faria, em dry-run).
    pub fn alteracoes(&self) -> usize {
        self.registrados.len()
            + self.vinculados_mesmo_conteudo.len()
            + self.restaurados_sobre_tombstone.len()
    }
}

type Snapshot = (u64, SystemTime);

fn snapshot(path: &Path) -> Option<Snapshot> {
    let md = std::fs::metadata(path).ok()?;
    Some((md.len(), md.modified().ok()?))
}

fn compute_size_and_sha256(path: &Path) -> Option<(i64, String)> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    let mut total = 0i64;
    loop {
        let n = file.read(&mut buffer).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        total += n as i64;
    }
    Some((total, hex::encode(hasher.finalize())))
}

fn canonico(storage_dir: &Path, fisico: &Path) -> Option<String> {
    let rel = fisico.strip_prefix(storage_dir).ok()?;
    let partes: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if partes.is_empty() {
        None
    } else {
        Some(partes.join("/"))
    }
}

/// (user_id, rel) a partir do canônico `users/<user_id>/<rel>`.
fn dono_e_rel(canonico: &str) -> Option<(&str, &str)> {
    let resto = canonico.strip_prefix("users/")?;
    let (user, rel) = resto.split_once('/')?;
    if user.is_empty() || rel.is_empty() {
        return None;
    }
    Some((user, rel))
}

fn eh_temporario_ou_oculto(nome: &str) -> bool {
    if nome.starts_with('.') {
        return true;
    }
    let lower = nome.to_ascii_lowercase();
    lower.ends_with(".partial") || lower.ends_with(".tmp") || lower.ends_with(".part")
}

/// Extensão do par Zotero, se o arquivo é `.zip`/`.prop` diretamente
/// sob um diretório `zotero/`: devolve a extensão esperada do par.
fn par_zotero_esperado(fisico: &Path) -> Option<&'static str> {
    let pai = fisico.parent()?.file_name()?.to_string_lossy();
    if !pai.eq_ignore_ascii_case("zotero") {
        return None;
    }
    match fisico
        .extension()?
        .to_string_lossy()
        .to_ascii_lowercase()
        .as_str()
    {
        "zip" => Some("prop"),
        "prop" => Some("zip"),
        _ => None,
    }
}

struct Candidato {
    canonico: String,
    fisico: PathBuf,
    antes: Snapshot,
}

/// Classificação prévia (sem ler conteúdo): devolve `true` se o
/// caminho já foi resolvido numa categoria do relatório e não é
/// candidato a registro.
fn pre_classifica(fisico: &Path, canonico: &str, report: &mut ReconcileReport) -> bool {
    let nome = fisico
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if eh_temporario_ou_oculto(&nome) {
        report.ignorados.push(canonico.to_string());
        return true;
    }
    if dono_e_rel(canonico).is_none() {
        report.sem_dono.push(canonico.to_string());
        return true;
    }
    if let Some(outra_ext) = par_zotero_esperado(fisico) {
        if !fisico.with_extension(outra_ext).is_file() {
            report.par_zotero_incompleto.push(canonico.to_string());
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn registra(
    db: &Database,
    indexer: Option<&IndexerHandle>,
    user_id: &str,
    canonico: &str,
    fisico: &Path,
    size: i64,
    sha256: &str,
    report: &mut ReconcileReport,
) -> bool {
    let file_name = fisico
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let mime = mime_guess::from_path(fisico)
        .first_or_octet_stream()
        .to_string();
    match db.record_file_with_metadata(
        user_id, canonico, &file_name, size, sha256, &mime, None, None,
    ) {
        Ok(()) => {
            // Mesmo caminho dos uploads: registro primeiro, enqueue
            // depois (o worker exige o registro prévio em `files`).
            if let Some(idx) = indexer {
                idx.enqueue(IndexTask {
                    storage_path: canonico.to_string(),
                    rel_path: PathBuf::from(canonico),
                });
            }
            true
        }
        Err(e) => {
            report.erros.push(format!("{canonico}: {e}"));
            false
        }
    }
}

/// Processa um candidato já estável (tamanho+mtime conferidos).
#[allow(clippy::too_many_arguments)]
fn processa_candidato(
    db: &Database,
    storage_dir: &Path,
    indexer: Option<&IndexerHandle>,
    opts: &ReconcileOptions,
    cand: &Candidato,
    report: &mut ReconcileReport,
) {
    let canonico = &cand.canonico;
    let Some((user_id, rel)) = dono_e_rel(canonico) else {
        return; // já classificado em sem_dono
    };

    let (size, sha256) = match compute_size_and_sha256(&cand.fisico) {
        Some(v) => v,
        None => {
            report
                .erros
                .push(format!("{canonico}: leitura/hash falhou"));
            return;
        }
    };

    // Já registrado neste caminho?
    match db.get_file_by_storage_path(canonico) {
        Ok(Some(rec)) => {
            if rec.sha256 == sha256 {
                report.ja_registrados.push(canonico.clone());
            } else {
                // Conteúdo mudou no disco: atualiza pelo mesmo caminho.
                if opts.dry_run
                    || registra(
                        db,
                        indexer,
                        user_id,
                        canonico,
                        &cand.fisico,
                        size,
                        &sha256,
                        report,
                    )
                {
                    report.registrados.push(canonico.clone());
                }
            }
            return;
        }
        Ok(None) => {}
        Err(e) => {
            report.erros.push(format!("{canonico}: {e}"));
            return;
        }
    }

    // Arquivo no disco vence tombstone ativo (só na reconciliação):
    // registra e supera o tombstone — backup restaurado pode trazer
    // o arquivo de volta de propósito.
    let agora = crate::conflicts::now_ms();
    match db.get_tombstone(user_id, rel, agora) {
        Ok(Some(_)) => {
            if opts.dry_run
                || registra(
                    db,
                    indexer,
                    user_id,
                    canonico,
                    &cand.fisico,
                    size,
                    &sha256,
                    report,
                )
            {
                if !opts.dry_run {
                    let _ = db.clear_tombstone(user_id, rel);
                }
                report.restaurados_sobre_tombstone.push(canonico.clone());
            }
            return;
        }
        Ok(None) => {}
        Err(e) => {
            report.erros.push(format!("{canonico}: {e}"));
            return;
        }
    }

    // Mesmo conteúdo já registrado em outro caminho: vincula, como
    // no WebDAV — registra o caminho novo e troca a cópia física por
    // hard link pro físico já registrado, sem duplicar bytes.
    match db.get_file_by_hash(&sha256) {
        Ok(Some(outro)) => {
            let outro_limpo = outro
                .storage_path
                .trim_start_matches('/')
                .trim_start_matches("dav/")
                .trim_start_matches('/')
                .to_string();
            if outro_limpo != *canonico {
                if !opts.dry_run {
                    let outro_fisico = storage_dir.join(&outro_limpo);
                    let link_ok = outro_fisico.is_file()
                        && std::fs::remove_file(&cand.fisico)
                            .and_then(|()| std::fs::hard_link(&outro_fisico, &cand.fisico))
                            .is_ok();
                    if !link_ok {
                        report.link_falhou.push(canonico.clone());
                    }
                    if !registra(
                        db,
                        indexer,
                        user_id,
                        canonico,
                        &cand.fisico,
                        size,
                        &sha256,
                        report,
                    ) {
                        return;
                    }
                }
                report.vinculados_mesmo_conteudo.push(canonico.clone());
                return;
            }
        }
        Ok(None) => {}
        Err(e) => {
            report.erros.push(format!("{canonico}: {e}"));
            return;
        }
    }

    // Órfão comum: registra.
    if opts.dry_run
        || registra(
            db,
            indexer,
            user_id,
            canonico,
            &cand.fisico,
            size,
            &sha256,
            report,
        )
    {
        report.registrados.push(canonico.clone());
    }
}

fn processa_lote(
    db: &Database,
    storage_dir: &Path,
    indexer: Option<&IndexerHandle>,
    opts: &ReconcileOptions,
    lote: &mut Vec<Candidato>,
    report: &mut ReconcileReport,
) {
    if lote.is_empty() {
        return;
    }
    // Janela de estabilidade do lote: tamanho+mtime têm de ser os
    // mesmos nas duas leituras, senão o arquivo está em escrita
    // (scp/rsync em curso) e fica pra próxima rodada.
    if !opts.stability_wait.is_zero() {
        std::thread::sleep(opts.stability_wait);
    }
    for cand in lote.drain(..) {
        match snapshot(&cand.fisico) {
            Some(depois) if depois == cand.antes => {
                processa_candidato(db, storage_dir, indexer, opts, &cand, report);
            }
            _ => report.instaveis.push(cand.canonico.clone()),
        }
    }
    info!(
        "reconciliação: {} visitados, {} registrados, {} já registrados, {} vinculados, {} instáveis",
        report.total_visitados,
        report.registrados.len(),
        report.ja_registrados.len(),
        report.vinculados_mesmo_conteudo.len(),
        report.instaveis.len()
    );
}

/// Reconcilia um único arquivo (canônico relativo à raiz do storage).
/// É o núcleo por arquivo da varredura; fica público pra rodada
/// dirigida e pros testes.
pub fn reconcile_path(
    db: &Database,
    storage_dir: &Path,
    canonico: &str,
    indexer: Option<&IndexerHandle>,
    opts: &ReconcileOptions,
) -> ReconcileReport {
    let mut report = ReconcileReport::novo(opts);
    let fisico = storage_dir.join(canonico);
    report.total_visitados = 1;

    match std::fs::symlink_metadata(&fisico) {
        Ok(md) if md.file_type().is_symlink() => {
            classifica_symlink(storage_dir, &fisico, canonico, &mut report);
            return report;
        }
        Ok(md) if md.is_file() => {}
        _ => {
            report
                .erros
                .push(format!("{canonico}: arquivo não encontrado"));
            return report;
        }
    }

    if pre_classifica(&fisico, canonico, &mut report) {
        return report;
    }
    let Some(antes) = snapshot(&fisico) else {
        report
            .erros
            .push(format!("{canonico}: leitura de metadados falhou"));
        return report;
    };
    let mut lote = vec![Candidato {
        canonico: canonico.to_string(),
        fisico,
        antes,
    }];
    processa_lote(db, storage_dir, indexer, opts, &mut lote, &mut report);
    report
}

fn classifica_symlink(
    storage_dir: &Path,
    fisico: &Path,
    canonico: &str,
    report: &mut ReconcileReport,
) {
    let raiz = std::fs::canonicalize(storage_dir).unwrap_or_else(|_| storage_dir.to_path_buf());
    match std::fs::canonicalize(fisico) {
        Ok(destino) if destino.starts_with(&raiz) => {
            report.ignorados.push(canonico.to_string());
        }
        _ => report.symlink_para_fora.push(canonico.to_string()),
    }
}

/// Varredura completa do storage, em streaming: pilha de diretórios,
/// `read_dir` nível a nível e processamento em lotes — a árvore
/// inteira nunca está em memória. Ao fim, confere o sentido inverso:
/// registros do banco sem arquivo no disco (paginado, só reporta).
pub fn reconcile_scan(
    db: &Database,
    storage_dir: &Path,
    indexer: Option<&IndexerHandle>,
    opts: &ReconcileOptions,
) -> ReconcileReport {
    let mut report = ReconcileReport::novo(opts);
    let raiz_canonica =
        std::fs::canonicalize(storage_dir).unwrap_or_else(|_| storage_dir.to_path_buf());

    let mut pilha: VecDeque<PathBuf> = VecDeque::new();
    pilha.push_back(storage_dir.to_path_buf());
    let mut lote: Vec<Candidato> = Vec::with_capacity(LOTE);

    while let Some(dir) = pilha.pop_front() {
        let entradas = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) => {
                report.erros.push(format!(
                    "{}: {e}",
                    canonico(storage_dir, &dir).unwrap_or_default()
                ));
                continue;
            }
        };
        for entrada in entradas {
            let entrada = match entrada {
                Ok(e) => e,
                Err(_) => continue,
            };
            let fisico = entrada.path();
            let tipo = match entrada.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            let Some(canon) = canonico(storage_dir, &fisico) else {
                continue;
            };
            if tipo.is_symlink() {
                report.total_visitados += 1;
                // Symlink nunca é seguido nem registrado pelo link:
                // pra fora da raiz é reportado; interno é ignorado.
                match std::fs::canonicalize(&fisico) {
                    Ok(destino) if destino.starts_with(&raiz_canonica) => {
                        report.ignorados.push(canon);
                    }
                    _ => report.symlink_para_fora.push(canon),
                }
                continue;
            }
            if tipo.is_dir() {
                // Diretório oculto (ex.: metadados de ferramentas)
                // não faz parte do acervo.
                let nome = entrada.file_name().to_string_lossy().into_owned();
                if !nome.starts_with('.') {
                    pilha.push_back(fisico);
                }
                continue;
            }
            if !tipo.is_file() {
                continue;
            }
            report.total_visitados += 1;
            if pre_classifica(&fisico, &canon, &mut report) {
                continue;
            }
            let Some(antes) = snapshot(&fisico) else {
                report.erros.push(format!("{canon}: metadados falharam"));
                continue;
            };
            lote.push(Candidato {
                canonico: canon,
                fisico,
                antes,
            });
            if lote.len() >= LOTE {
                processa_lote(db, storage_dir, indexer, opts, &mut lote, &mut report);
            }
        }
    }
    processa_lote(db, storage_dir, indexer, opts, &mut lote, &mut report);

    // Sentido inverso: registro sem arquivo — só reporta, nunca apaga.
    let mut offset = 0usize;
    loop {
        let pagina = match db.list_file_paths_paged(PAGINA_AUSENTES, offset) {
            Ok(p) => p,
            Err(e) => {
                report.erros.push(format!("listagem do banco: {e}"));
                break;
            }
        };
        let cheia = pagina.len() == PAGINA_AUSENTES;
        for bruto in pagina {
            let limpo = bruto.trim_start_matches('/').to_string();
            if !storage_dir.join(&limpo).is_file() {
                report.registro_sem_arquivo.push(limpo);
            }
        }
        if !cheia {
            break;
        }
        offset += PAGINA_AUSENTES;
    }

    info!(
        "reconciliação concluída (dry_run={}): {} visitados, {} registrados, {} já registrados, {} vinculados, {} restaurados sobre tombstone, {} sem arquivo",
        report.dry_run,
        report.total_visitados,
        report.registrados.len(),
        report.ja_registrados.len(),
        report.vinculados_mesmo_conteudo.len(),
        report.restaurados_sobre_tombstone.len(),
        report.registro_sem_arquivo.len()
    );
    report
}
