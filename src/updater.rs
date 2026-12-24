//! Updater soberano (#12, segunda fatia): manifesto da Banca v1,
//! `check-update`, `update` atômico e checagem de startup.
//!
//! Contrato em `docs/specs/12-xdg-config-updater.md`. Tudo é
//! exercitável sem a Banca ao vivo: a base pode ser `file://`
//! (espelho local), e os testes usam fixtures em disco.

use crate::user_config::{config_path, state_path, Channel, UserConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type UpResult<T> = Result<T, Box<dyn std::error::Error>>;

pub const DEFAULT_BASE_URL: &str = "https://banca.2lp.in/downloads/cafofo";
pub const PLATFORMS: [&str; 3] = ["linux-amd64", "linux-arm64", "windows-amd64"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub platform: String,
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub project: String,
    pub channel: Channel,
    pub version: String,
    pub published_at: String,
    pub artifacts: Vec<Artifact>,
}

impl Manifest {
    pub fn parse(raw: &str) -> UpResult<Self> {
        let manifest: Manifest = serde_json::from_str(raw)?;
        if manifest.schema_version != 1 {
            return Err(format!(
                "schema_version de manifesto não suportado: {} (esperado 1)",
                manifest.schema_version
            )
            .into());
        }
        if manifest.project != "cafofo" {
            return Err(format!("manifesto de outro projeto: {}", manifest.project).into());
        }
        Ok(manifest)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn artifact_for(&self, platform: &str) -> Option<&Artifact> {
        self.artifacts.iter().find(|a| a.platform == platform)
    }
}

/// Estado persistido em `$XDG_STATE_HOME/cafofo/update_check.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheck {
    pub checked_at_unix: u64,
    pub channel: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub pinned: bool,
}

impl UpdateCheck {
    pub fn load(path: &Path) -> UpResult<Self> {
        Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
    }

    pub fn load_opt(path: &Path) -> Option<Self> {
        Self::load(path).ok()
    }

    /// Gravação atômica: temporário no mesmo diretório + rename.
    pub fn save(&self, path: &Path) -> UpResult<()> {
        let dir = path.parent().ok_or("caminho de estado sem diretório pai")?;
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(".update_check.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Confere tamanho e sha256 do artefato **antes** de qualquer escrita.
pub fn verify_artifact(bytes: &[u8], artifact: &Artifact) -> UpResult<()> {
    if bytes.len() as u64 != artifact.size {
        return Err(format!(
            "tamanho divergente para {}: esperado {}, recebido {}",
            artifact.name,
            artifact.size,
            bytes.len()
        )
        .into());
    }
    let digest = sha256_hex(bytes);
    if digest != artifact.sha256.to_ascii_lowercase() {
        return Err(format!(
            "sha256 divergente para {}: esperado {}, calculado {}",
            artifact.name, artifact.sha256, digest
        )
        .into());
    }
    Ok(())
}

fn parse_version(raw: &str) -> (Vec<u64>, Option<u64>) {
    let sem_build = raw.split('+').next().unwrap_or("");
    let mut partes = sem_build.split('-');
    let core_raw = partes.next().unwrap_or("");
    let core: Vec<u64> = core_raw
        .split('.')
        .map(|p| p.parse::<u64>().unwrap_or(0))
        .collect();
    // Sufixo CCCP: `-dev.<n>` (o nightly da CI acrescenta
    // `-dev.<data>.<hash>` depois do build; o primeiro `dev.` manda).
    let mut dev: Option<u64> = None;
    for parte in partes {
        let resto = parte
            .strip_prefix("dev.")
            .or_else(|| parte.strip_prefix("dev"));
        if let Some(resto) = resto {
            if let Some(n) = resto.split('.').next().and_then(|n| n.parse::<u64>().ok()) {
                dev = Some(n);
                break;
            }
        }
    }
    (core, dev)
}

/// Ordem: núcleo numérico; `-dev.<n>` antes da release do mesmo
/// núcleo, entre devs pelo `<n>`; build (`+...`) ignorado.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let (core_a, dev_a) = parse_version(a);
    let (core_b, dev_b) = parse_version(b);
    let len = core_a.len().max(core_b.len());
    for i in 0..len {
        let x = core_a.get(i).copied().unwrap_or(0);
        let y = core_b.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    match (dev_a, dev_b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    }
}

pub fn current_platform() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-amd64",
        ("linux", "aarch64") => "linux-arm64",
        ("windows", "x86_64") => "windows-amd64",
        _ => "unknown",
    }
}

pub fn manifest_url(base: &str, channel: Channel) -> String {
    format!("{}/{}.json", base.trim_end_matches('/'), channel.as_str())
}

fn resolve_url(base: &str, url: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file://") {
        url.to_string()
    } else {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            url.trim_start_matches('/')
        )
    }
}

/// Busca bytes de uma URL http(s) ou de um espelho local (`file://`
/// ou caminho). Timeout curto: checagem nunca pode pendurar a CLI.
pub fn fetch_bytes(source: &str, timeout: Duration) -> UpResult<Vec<u8>> {
    if source.starts_with("http://") || source.starts_with("https://") {
        let client = reqwest::blocking::Client::builder()
            .timeout(timeout)
            .build()?;
        let response = client.get(source).send()?.error_for_status()?;
        Ok(response.bytes()?.to_vec())
    } else {
        let path = source.strip_prefix("file://").unwrap_or(source);
        Ok(std::fs::read(path)?)
    }
}

pub struct CheckRequest {
    pub base_url: String,
    pub channel: Channel,
    pub force: bool,
    pub current_version: String,
    pub config: UserConfig,
    pub state_path: PathBuf,
    pub now_unix: u64,
}

pub fn fetch_manifest(base_url: &str, channel: Channel, timeout: Duration) -> UpResult<Manifest> {
    let bytes = fetch_bytes(&manifest_url(base_url, channel), timeout)?;
    let manifest = Manifest::parse(&String::from_utf8(bytes)?)?;
    if manifest.channel != channel {
        return Err(format!(
            "manifesto do canal {} servido como {}",
            channel.as_str(),
            manifest.channel.as_str()
        )
        .into());
    }
    Ok(manifest)
}

/// Checa o canal, grava `update_check.json` e devolve o estado.
/// Pinado sem `--force`: registra, mas nunca marca update.
pub fn check_update(req: &CheckRequest) -> UpResult<UpdateCheck> {
    let manifest = fetch_manifest(&req.base_url, req.channel, Duration::from_secs(30))?;
    let blocked = req.config.updates_blocked(req.force);
    let update_available =
        !blocked && compare_versions(&manifest.version, &req.current_version) == Ordering::Greater;
    let check = UpdateCheck {
        checked_at_unix: req.now_unix,
        channel: req.channel.as_str().to_string(),
        current_version: req.current_version.clone(),
        latest_version: Some(manifest.version),
        update_available,
        pinned: req.config.is_pinned(),
    };
    check.save(&req.state_path)?;
    Ok(check)
}

pub enum UpdateOutcome {
    Updated { version: String, backup: PathBuf },
    AlreadyCurrent { version: String },
}

pub struct UpdateRequest {
    pub base_url: String,
    pub channel: Channel,
    pub force: bool,
    pub current_version: String,
    pub config: UserConfig,
    pub target: PathBuf,
}

/// Baixa, confere (tamanho + sha256) e instala atomicamente.
pub fn run_update(req: &UpdateRequest) -> UpResult<UpdateOutcome> {
    if req.config.updates_blocked(req.force) {
        return Err(
            "atualização bloqueada por pin (use `cafofo config unpin` ou `--force`)".into(),
        );
    }
    let manifest = fetch_manifest(&req.base_url, req.channel, Duration::from_secs(30))?;
    if compare_versions(&manifest.version, &req.current_version) != Ordering::Greater {
        return Ok(UpdateOutcome::AlreadyCurrent {
            version: req.current_version.clone(),
        });
    }
    let artifact = manifest
        .artifact_for(current_platform())
        .ok_or_else(|| format!("manifesto sem artefato para {}", current_platform()))?;
    let bytes = fetch_bytes(
        &resolve_url(&req.base_url, &artifact.url),
        Duration::from_secs(300),
    )?;
    let backup = install_update(&bytes, artifact, &req.target)?;
    Ok(UpdateOutcome::Updated {
        version: manifest.version,
        backup,
    })
}

/// Instalação atômica: temporário no mesmo diretório, chmod +x,
/// backup do atual, rename e sanidade (`--version`); falha depois do
/// backup restaura o backup (rollback).
pub fn install_update(bytes: &[u8], artifact: &Artifact, target: &Path) -> UpResult<PathBuf> {
    verify_artifact(bytes, artifact)?;
    let dir = target
        .parent()
        .ok_or("destino de instalação sem diretório pai")?;
    std::fs::create_dir_all(dir)?;
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "cafofo".to_string());
    let backup = dir.join(format!("{file_name}.bak"));
    let had_previous = target.exists();
    if had_previous {
        std::fs::copy(target, &backup)?;
    }

    let tmp = dir.join(format!(".{file_name}.tmp-{}", std::process::id()));
    let install = (|| -> UpResult<()> {
        std::fs::write(&tmp, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&tmp, target)?;
        let status = std::process::Command::new(target).arg("--version").output();
        match status {
            Ok(out) if out.status.success() => Ok(()),
            Ok(out) => Err(format!(
                "binário instalado falhou no --version (status {})",
                out.status
            )
            .into()),
            Err(e) => Err(format!("binário instalado não executou: {e}").into()),
        }
    })();

    if let Err(e) = install {
        let _ = std::fs::remove_file(&tmp);
        if had_previous {
            // Rollback: restaura o binário anterior.
            let _ = std::fs::rename(&backup, target)
                .or_else(|_| std::fs::copy(&backup, target).map(|_| ()));
        } else {
            let _ = std::fs::remove_file(target);
        }
        return Err(e);
    }
    Ok(backup)
}

/// Gera o manifesto de um canal a partir dos binários puros
/// `cafofo-<versão>-<plataforma>` presentes em `dir`.
pub fn build_manifest(
    channel: Channel,
    version: &str,
    dir: &Path,
    base_url: &str,
    published_at: &str,
) -> UpResult<Manifest> {
    let prefix = format!("cafofo-{version}-");
    let mut artifacts: Vec<Artifact> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(platform) = name.strip_prefix(&prefix) else {
            continue;
        };
        if !PLATFORMS.contains(&platform) {
            continue;
        }
        let bytes = std::fs::read(entry.path())?;
        artifacts.push(Artifact {
            platform: platform.to_string(),
            url: format!(
                "{}/{}/{}",
                base_url.trim_end_matches('/'),
                channel.as_str(),
                name
            ),
            sha256: sha256_hex(&bytes),
            size: bytes.len() as u64,
            name,
        });
    }
    artifacts.sort_by(|a, b| a.platform.cmp(&b.platform));
    if artifacts.is_empty() {
        return Err(format!("nenhum artefato {prefix}<plataforma> em {}", dir.display()).into());
    }
    Ok(Manifest {
        schema_version: 1,
        project: "cafofo".to_string(),
        channel,
        version: version.to_string(),
        published_at: published_at.to_string(),
        artifacts,
    })
}

/// Destino da instalação: `~/.local/bin/cafofo`
/// (`CAFOFO_INSTALL_PATH` sobrescreve, para testes e espelhos).
pub fn install_path(env: &HashMap<String, String>) -> PathBuf {
    if let Some(raw) = env.get("CAFOFO_INSTALL_PATH") {
        if !raw.trim().is_empty() {
            return PathBuf::from(raw.trim());
        }
    }
    let home = env.get("HOME").map(String::as_str).unwrap_or("");
    PathBuf::from(home).join(".local/bin/cafofo")
}

pub fn base_url_from(env: &HashMap<String, String>, flag: Option<&str>) -> String {
    if let Some(raw) = flag {
        return raw.to_string();
    }
    if let Some(raw) = env.get("CAFOFO_UPDATE_BASE_URL") {
        if !raw.trim().is_empty() {
            return raw.trim().to_string();
        }
    }
    DEFAULT_BASE_URL.to_string()
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// RFC 3339 UTC a partir do relógio do sistema (para o manifesto).
pub fn rfc3339_now() -> String {
    let secs = now_unix();
    let days = (secs / 86_400) as i64;
    let rest = secs % 86_400;
    // Algoritmo civil-from-days (Howard Hinnant, domínio público).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// Checagem de startup (#12 item 4): thread destacada, não-bloqueante,
/// alerta discreto só em stderr, silêncio se pinado ou dentro do
/// intervalo. Com `auto_update`, aplica para o próximo arranque.
pub fn startup_check_async() {
    let env = crate::user_config::process_env();
    let config = match UserConfig::load(&config_path(&env)) {
        Ok(c) => c,
        Err(_) => return,
    };
    if !config.auto_check && !config.auto_update {
        return;
    }
    if config.is_pinned() {
        return;
    }
    let state = state_path(&env);
    let now = now_unix();
    if let Some(last) = UpdateCheck::load_opt(&state) {
        let interval_secs = config.check_interval_hours.saturating_mul(3600);
        if now.saturating_sub(last.checked_at_unix) < interval_secs {
            return;
        }
    }
    std::thread::spawn(move || {
        let req = CheckRequest {
            base_url: base_url_from(&env, None),
            channel: config.channel,
            force: false,
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            config: config.clone(),
            state_path: state,
            now_unix: now,
        };
        // Timeout curto via fetch do manifesto já embutido no fluxo:
        // erros são engolidos de propósito (startup nunca quebra).
        let Ok(check) = check_update(&req) else {
            return;
        };
        if !check.update_available {
            return;
        }
        let latest = check.latest_version.clone().unwrap_or_default();
        let resultado = if config.auto_update {
            let update = UpdateRequest {
                base_url: req.base_url.clone(),
                channel: req.channel,
                force: false,
                current_version: req.current_version.clone(),
                config: config.clone(),
                target: install_path(&env),
            };
            run_update(&update).ok()
        } else {
            None
        };
        eprintln!("{}", aviso_atualizacao(resultado.as_ref(), &latest));
    });
}

/// Texto do aviso de startup quando há atualização no canal: função
/// pura e testável — a thread destacada só imprime o que ela decide.
/// `Updated` confirma a aplicação em segundo plano; qualquer outro
/// desfecho (sem auto_update, já atual, erro) anuncia a disponibilidade.
pub fn aviso_atualizacao(resultado: Option<&UpdateOutcome>, latest: &str) -> String {
    match resultado {
        Some(UpdateOutcome::Updated { version, .. }) => {
            format!("cafofo: atualizado para {version} em segundo plano; vale no próximo arranque.")
        }
        _ => format!("cafofo: atualização {latest} disponível; rode `cafofo update`."),
    }
}
