use crate::pipelines::PipelinesConfig;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Config {
    pub storage_dir: PathBuf,
    pub db_path: PathBuf,
    pub bind_addr: String,
    pub fuxico_base_url: String,
    pub fuxico_api_token: String,
    pub fuxico_validation_token: String,
    pub cafofo_internal_url: String,
    pub internal_api_token: String,
    pub trusted_proxy_cidrs: Vec<String>,
    pub require_auth: bool,
    /// Porta OIDC (#115): URL completa do endpoint userinfo do
    /// provedor (Authelia). `None` = porta desligada, e um Bearer
    /// que não é token de serviço segue ignorado como antes.
    pub oidc_userinfo_url: Option<String>,
    /// TTL do cache de validação OIDC, em segundos (padrão 60).
    pub oidc_cache_ttl_secs: u64,
    pub pipelines: PipelinesConfig,
    pub pipeline_retry_base_ms: u64,
    /// Varredura periódica de reconciliação disco → banco (#143):
    /// intervalo em segundos; 0 = desligada (o padrão — a
    /// reconciliação é manual, via `cafofo reconcile`).
    pub reconcile_interval_secs: u64,
    /// Janela de estabilidade (tamanho+mtime) da reconciliação
    /// (#143), em milissegundos (padrão 1000).
    pub reconcile_stability_ms: u64,
}

fn default_trusted_proxy_cidrs() -> Vec<String> {
    vec![
        "127.0.0.1/32".to_string(),
        "::1/128".to_string(),
        "172.16.0.0/12".to_string(),
        "10.0.0.0/8".to_string(),
        "100.64.0.0/10".to_string(),
    ]
}

impl Config {
    pub fn new_for_test(temp_dir: &Path) -> Self {
        let storage_dir = temp_dir.join("storage");
        let db_path = temp_dir.join("cafofo.db");
        let cfg = Self {
            storage_dir,
            db_path,
            bind_addr: "127.0.0.1:0".to_string(),
            fuxico_base_url: "https://2lp.in".to_string(),
            fuxico_api_token: String::new(),
            fuxico_validation_token: String::new(),
            cafofo_internal_url: "http://127.0.0.1:8080".to_string(),
            internal_api_token: "test-internal-token".to_string(),
            trusted_proxy_cidrs: default_trusted_proxy_cidrs(),
            require_auth: false,
            oidc_userinfo_url: None,
            oidc_cache_ttl_secs: 60,
            pipelines: PipelinesConfig::default(),
            pipeline_retry_base_ms: 20,
            reconcile_interval_secs: 0,
            reconcile_stability_ms: 1000,
        };
        std::fs::create_dir_all(&cfg.storage_dir).expect("Failed to create test storage dir");
        std::fs::create_dir_all(cfg.shared_root()).expect("Failed to create shared dir");
        cfg.ensure_user_dirs("default")
            .expect("Failed to create default user dirs");
        cfg
    }

    pub fn from_env() -> Self {
        let storage_dir = std::env::var("CAFOFO_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("./data/storage"));
        let db_path = std::env::var("CAFOFO_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("./data/cafofo.db"));
        let bind_addr =
            std::env::var("CAFOFO_BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_string());
        let fuxico_base_url = std::env::var("CAFOFO_FUXICO_BASE_URL")
            .unwrap_or_else(|_| "https://2lp.in".to_string());
        let fuxico_api_token = std::env::var("CAFOFO_FUXICO_API_TOKEN").unwrap_or_default();
        let fuxico_validation_token =
            std::env::var("CAFOFO_FUXICO_VALIDATION_TOKEN").unwrap_or_default();
        let cafofo_internal_url = std::env::var("CAFOFO_INTERNAL_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
        let internal_api_token = std::env::var("CAFOFO_INTERNAL_API_TOKEN").unwrap_or_default();
        let trusted_proxy_cidrs = std::env::var("CAFOFO_TRUSTED_PROXY_CIDRS")
            .ok()
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(default_trusted_proxy_cidrs);
        let require_auth = std::env::var("CAFOFO_REQUIRE_AUTH").ok().is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
        });
        let oidc_userinfo_url = std::env::var("CAFOFO_OIDC_USERINFO_URL")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let oidc_cache_ttl_secs = std::env::var("CAFOFO_OIDC_CACHE_TTL_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(60);
        let pipelines = std::env::var("CAFOFO_PIPELINES_CONFIG")
            .ok()
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .and_then(|p| PipelinesConfig::from_file(&p).ok())
            .unwrap_or_default();
        let pipeline_retry_base_ms = std::env::var("CAFOFO_PIPELINE_RETRY_BASE_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(2000);
        let reconcile_interval_secs = std::env::var("CAFOFO_RECONCILE_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let reconcile_stability_ms = std::env::var("CAFOFO_RECONCILE_STABILITY_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(1000);

        if let Some(parent) = db_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let cfg = Self {
            storage_dir,
            db_path,
            bind_addr,
            fuxico_base_url,
            fuxico_api_token,
            fuxico_validation_token,
            cafofo_internal_url,
            internal_api_token,
            trusted_proxy_cidrs,
            require_auth,
            oidc_userinfo_url,
            oidc_cache_ttl_secs,
            pipelines,
            pipeline_retry_base_ms,
            reconcile_interval_secs,
            reconcile_stability_ms,
        };
        let _ = std::fs::create_dir_all(&cfg.storage_dir);
        let _ = std::fs::create_dir_all(cfg.shared_root());
        let _ = cfg.ensure_user_dirs("default");
        cfg
    }

    /// Token de validação enviado ao Fuxico no cabeçalho
    /// `X-Cafofo-Validation-Token`. O dedicado
    /// (`CAFOFO_FUXICO_VALIDATION_TOKEN`) prevalece; sem ele, o
    /// fallback de migração é o `CAFOFO_FUXICO_API_TOKEN` legado.
    /// Vazio = nenhum cabeçalho (o Fuxico recusa, fail-closed).
    pub fn fuxico_validation_token_resolved(&self) -> &str {
        if self.fuxico_validation_token.is_empty() {
            &self.fuxico_api_token
        } else {
            &self.fuxico_validation_token
        }
    }

    pub fn user_dir(&self, user_id: &str) -> PathBuf {
        self.storage_dir.join("users").join(user_id)
    }

    pub fn ensure_user_dirs(&self, user_id: &str) -> std::io::Result<PathBuf> {
        let root = self.user_dir(user_id);
        std::fs::create_dir_all(root.join("Drive"))?;
        std::fs::create_dir_all(root.join("Timeline"))?;
        Ok(root)
    }

    pub fn shared_root(&self) -> PathBuf {
        self.storage_dir.join("shared")
    }

    pub fn shared_dir(&self, slug: &str) -> PathBuf {
        self.shared_root().join(slug)
    }

    pub fn ensure_shared_dir(&self, slug: &str) -> std::io::Result<PathBuf> {
        let dir = self.shared_dir(slug);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    pub fn resolve_physical_path(&self, canonical_storage_path: &str) -> PathBuf {
        let clean = canonical_storage_path
            .trim_start_matches('/')
            .trim_start_matches("dav/")
            .trim_start_matches('/');
        self.storage_dir.join(clean)
    }
}
