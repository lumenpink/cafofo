//! Configuração da usuária em conformidade OpenDesktop/XDG (#12).
//!
//! - Config: `$XDG_CONFIG_HOME/mocambo/config.toml`
//!   (fallback `~/.config/mocambo/config.toml`)
//! - Estado da checagem de atualização:
//!   `$XDG_STATE_HOME/mocambo/update_check.json`
//!   (fallback `~/.local/state/mocambo/update_check.json`)
//!
//! O updater em si (`update`/`check-update`) depende do manifesto da
//! Banca e está no plano nomeado da spec
//! `docs/specs/12-xdg-config-updater.md`; aqui ficam os caminhos, o
//! formato, a precedência de canal e o travamento por pin.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Nightly,
}

impl Channel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Nightly => "nightly",
        }
    }
}

impl FromStr for Channel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stable" => Ok(Channel::Stable),
            "nightly" => Ok(Channel::Nightly),
            other => Err(format!("canal inválido: {other} (esperado stable|nightly)")),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_check_interval_hours() -> u64 {
    24
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default)]
    pub channel: Channel,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
    #[serde(default = "default_true")]
    pub auto_check: bool,
    #[serde(default = "default_check_interval_hours")]
    pub check_interval_hours: u64,
    /// Desligado por padrão (#12): atualizar sozinho é opt-in.
    #[serde(default)]
    pub auto_update: bool,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            channel: Channel::Stable,
            pinned: false,
            pin: None,
            auto_check: true,
            check_interval_hours: 24,
            auto_update: false,
        }
    }
}

impl UserConfig {
    /// Arquivo ausente = padrões. Inválido = erro, sem sobrescrever.
    pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        match std::fs::read_to_string(path) {
            Ok(raw) => Ok(toml::from_str(&raw)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(Box::new(e)),
        }
    }

    /// Gravação atômica: temporário no mesmo diretório + rename.
    pub fn save(&self, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let dir = path.parent().ok_or("caminho de config sem diretório pai")?;
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(".config.toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned || self.pin.is_some()
    }

    /// Pin bloqueia update e silencia alerta, salvo `--force` (#12).
    pub fn updates_blocked(&self, force: bool) -> bool {
        self.is_pinned() && !force
    }
}

/// Precedência do canal: flag > env `MOCAMBO_CHANNEL` > config > stable.
pub fn effective_channel(
    flag: Option<Channel>,
    env_value: Option<&str>,
    config: &UserConfig,
) -> Channel {
    if let Some(channel) = flag {
        return channel;
    }
    if let Some(raw) = env_value {
        if let Ok(channel) = Channel::from_str(raw) {
            return channel;
        }
    }
    config.channel
}

fn xdg_base(env: &HashMap<String, String>, var: &str, fallback_rel: &str) -> PathBuf {
    // Pela especificação XDG, caminho relativo deve ser ignorado.
    if let Some(raw) = env.get(var) {
        let path = PathBuf::from(raw.trim());
        if path.is_absolute() {
            return path;
        }
    }
    let home = env.get("HOME").map(String::as_str).unwrap_or("");
    PathBuf::from(home).join(fallback_rel)
}

pub fn config_path(env: &HashMap<String, String>) -> PathBuf {
    xdg_base(env, "XDG_CONFIG_HOME", ".config")
        .join("mocambo")
        .join("config.toml")
}

pub fn state_path(env: &HashMap<String, String>) -> PathBuf {
    xdg_base(env, "XDG_STATE_HOME", ".local/state")
        .join("mocambo")
        .join("update_check.json")
}

/// Ambiente real do processo, para a CLI.
pub fn process_env() -> HashMap<String, String> {
    std::env::vars().collect()
}
