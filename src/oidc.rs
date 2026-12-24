//! Porta OIDC (#115): validação de access tokens de cliente no
//! endpoint userinfo do provedor (Authelia).
//!
//! O access token da Authelia é opaco — quem valida é o userinfo,
//! com o próprio token apresentado; o servidor não guarda registro
//! de cliente nem segredo. Sucesso vira identidade de **pessoa**
//! (`via_oidc`), qualquer outro desfecho é recusa (a via chamadora
//! responde 401, fail-closed, sem fallback).
//!
//! Cache curto em memória, chaveado pelo hash SHA-256 do token (o
//! token em claro não fica guardado), só de sucessos: a revogação
//! no provedor vale no próximo ciclo do cache — trade-off
//! registrado no desenho (`docs/dev/cliente-rust-dioxus.md` §4).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::auth::{is_valid_username, RequestIdentity};
use crate::config::Config;

/// Timeout de cada chamada ao userinfo: provedor lento ou fora do
/// ar é recusa rápida, nunca requisição pendurada.
const TIMEOUT: Duration = Duration::from_secs(5);

/// Teto de entradas do cache; ao bater, os expirados são varridos
/// antes de inserir.
const MAX_ENTRADAS: usize = 1024;

#[derive(serde::Deserialize)]
struct Userinfo {
    preferred_username: Option<String>,
    /// A Authelia devolve `null` (não omite) pra usuária sem
    /// grupos — `Option` cobre os dois, virando lista vazia.
    #[serde(default)]
    groups: Option<Vec<String>>,
}

/// Validador da porta OIDC: um por processo, compartilhado no
/// estado da aplicação.
pub struct OidcValidator {
    client: reqwest::Client,
    userinfo_url: String,
    ttl: Duration,
    cache: Mutex<HashMap<String, (RequestIdentity, Instant)>>,
}

impl OidcValidator {
    pub fn new(userinfo_url: String, cache_ttl: Duration) -> Self {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .expect("cliente HTTP do userinfo");
        Self {
            client,
            userinfo_url,
            ttl: cache_ttl,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Constrói a partir da configuração; `None` quando a porta
    /// está desligada (sem URL de userinfo).
    pub fn from_config(config: &Config) -> Option<Self> {
        config
            .oidc_userinfo_url
            .as_ref()
            .map(|url| Self::new(url.clone(), Duration::from_secs(config.oidc_cache_ttl_secs)))
    }

    /// Valida o token no userinfo (ou no cache). `Some` só com o
    /// provedor confirmando uma usuária válida; todo o resto —
    /// status ≠ 200, rede, timeout, JSON inesperado, username
    /// inválido pra caminho — é `None`.
    pub async fn validar(&self, token: &str) -> Option<RequestIdentity> {
        let chave = {
            let mut hasher = Sha256::new();
            hasher.update(token.as_bytes());
            format!("{:x}", hasher.finalize())
        };
        {
            let cache = self.cache.lock().unwrap();
            if let Some((identidade, expira)) = cache.get(&chave) {
                if Instant::now() < *expira {
                    return Some(identidade.clone());
                }
            }
        }
        let resposta = self
            .client
            .get(&self.userinfo_url)
            .bearer_auth(token)
            .send()
            .await
            .ok()?;
        if !resposta.status().is_success() {
            return None;
        }
        let info: Userinfo = resposta.json().await.ok()?;
        let user_id = info.preferred_username?;
        if !is_valid_username(&user_id) {
            return None;
        }
        let identidade = RequestIdentity {
            user_id,
            groups: info.groups.unwrap_or_default(),
            service_token: None,
            via_oidc: true,
        };
        {
            let mut cache = self.cache.lock().unwrap();
            if cache.len() >= MAX_ENTRADAS {
                let agora = Instant::now();
                cache.retain(|_, (_, expira)| agora < *expira);
            }
            cache.insert(chave, (identidade.clone(), Instant::now() + self.ttl));
        }
        Some(identidade)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn chave_de(token: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(token.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    fn identidade(user_id: &str) -> RequestIdentity {
        RequestIdentity {
            user_id: user_id.to_string(),
            groups: Vec::new(),
            service_token: None,
            via_oidc: true,
        }
    }

    /// Userinfo falso: só conhece `token-novo` (maria); conta as
    /// chamadas recebidas.
    async fn spawn_userinfo() -> (String, Arc<AtomicUsize>) {
        use axum::http::StatusCode;
        use axum::response::Json;
        use axum::routing::get;
        let chamadas = Arc::new(AtomicUsize::new(0));
        let contador = chamadas.clone();
        let app = axum::Router::new().route(
            "/userinfo",
            get(move |headers: axum::http::HeaderMap| {
                let contador = contador.clone();
                async move {
                    contador.fetch_add(1, Ordering::SeqCst);
                    match headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                    {
                        Some("Bearer token-novo") => (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "preferred_username": "maria",
                                "groups": null
                            })),
                        ),
                        _ => (StatusCode::UNAUTHORIZED, Json(serde_json::json!({}))),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}/userinfo"), chamadas)
    }

    /// No teto do cache, a inserção varre os expirados e mantém os
    /// válidos — nem varre antes do teto, nem guarda expirado.
    #[tokio::test]
    async fn test_varredura_no_teto_descarta_expirados_e_mantem_validos() {
        let (url, chamadas) = spawn_userinfo().await;
        let validador = OidcValidator::new(url, Duration::from_secs(3600));
        {
            let mut cache = validador.cache.lock().unwrap();
            let agora = Instant::now();
            cache.insert(
                chave_de("token-bom"),
                (identidade("blau"), agora + Duration::from_secs(3600)),
            );
            for i in 0..(MAX_ENTRADAS - 1) {
                cache.insert(
                    format!("expirado-{i}"),
                    (identidade("fantasma"), agora - Duration::from_secs(1)),
                );
            }
            assert_eq!(cache.len(), MAX_ENTRADAS);
        }

        let maria = validador.validar("token-novo").await.unwrap();
        assert_eq!(maria.user_id, "maria");
        assert_eq!(chamadas.load(Ordering::SeqCst), 1);

        let cache = validador.cache.lock().unwrap();
        assert_eq!(cache.len(), 2, "só a válida antiga e a nova ficam");
        assert!(cache.contains_key(&chave_de("token-bom")));
        assert!(cache.contains_key(&chave_de("token-novo")));
    }
}
