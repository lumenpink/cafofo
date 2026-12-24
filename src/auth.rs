use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use crate::config::Config;
use crate::db::Database;
use crate::service_tokens::{basic_service_token, bearer_service_token, VerifiedServiceToken};

/// Identidade extraída dos cabeçalhos confiáveis de autenticação.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestIdentity {
    pub user_id: String,
    pub groups: Vec<String>,
    /// Presente quando a identidade veio de um token de serviço (#49).
    /// Nesse caso vale o escopo do token: somente leitura.
    pub service_token: Option<VerifiedServiceToken>,
    /// Verdadeiro quando a identidade veio da porta OIDC (#115):
    /// access token validado no userinfo da Authelia. Identidade
    /// de pessoa, auditada na tabela própria.
    pub via_oidc: bool,
}

impl RequestIdentity {
    pub fn is_service_token(&self) -> bool {
        self.service_token.is_some()
    }
}

/// Erros de autenticação/autorização de proxy e usuária.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    UntrustedProxy,
    InvalidUsername,
    Unauthenticated,
    InvalidServiceToken,
    InvalidAccessToken,
}

impl AuthError {
    pub fn into_http_response(self) -> Response {
        match self {
            AuthError::UntrustedProxy => (
                StatusCode::FORBIDDEN,
                "Cabeçalho de proxy de origem não confiável",
            )
                .into_response(),
            AuthError::InvalidUsername => {
                (StatusCode::BAD_REQUEST, "Identificador de usuária inválido").into_response()
            }
            // Desafio Basic (#63): é o que faz o WebClient do
            // Windows pedir e guardar a credencial da unidade
            // mapeada (token de serviço como senha).
            AuthError::Unauthenticated => (
                StatusCode::UNAUTHORIZED,
                [(
                    axum::http::header::WWW_AUTHENTICATE,
                    "Basic realm=\"Cafofo\"",
                )],
                "Autenticação necessária",
            )
                .into_response(),
            AuthError::InvalidServiceToken => (
                StatusCode::UNAUTHORIZED,
                [(
                    axum::http::header::WWW_AUTHENTICATE,
                    "Basic realm=\"Cafofo\"",
                )],
                "Token de serviço inválido ou expirado",
            )
                .into_response(),
            // Porta OIDC (#115): credencial apresentada e recusada
            // pelo provedor — 401 com desafio Bearer, sem fallback.
            AuthError::InvalidAccessToken => (
                StatusCode::UNAUTHORIZED,
                [(axum::http::header::WWW_AUTHENTICATE, "Bearer")],
                "Token de acesso inválido ou expirado",
            )
                .into_response(),
        }
    }
}

/// Token de serviço apresentado, em Bearer (#49) ou como senha
/// Basic (#63, WebClient do Windows). `None` = nenhum token
/// apresentado; `Some(Err)` = apresentado mas inválido (fechado,
/// sem fallback). No Basic, a usuária precisa ser a dona do token.
fn presented_service_token_identity(
    db: &Database,
    headers: &HeaderMap,
) -> Option<Result<RequestIdentity, AuthError>> {
    let (expected_user, raw_token) = if let Some(token) = bearer_service_token(headers) {
        (None, token)
    } else if let Some((user, token)) = basic_service_token(headers) {
        (Some(user), token)
    } else {
        return None;
    };
    Some(match db.verify_service_token(&raw_token) {
        Some(verified)
            if expected_user
                .as_deref()
                .is_none_or(|user| user == verified.user_id) =>
        {
            Ok(RequestIdentity {
                user_id: verified.user_id.clone(),
                groups: verified.groups.clone(),
                service_token: Some(verified),
                via_oidc: false,
            })
        }
        _ => Err(AuthError::InvalidServiceToken),
    })
}

/// Identidade apenas quando um token de serviço é apresentado.
///
/// Para rotas que historicamente não extraíam identidade (check, sources,
/// S3, revoke de share): sem token, o comportamento antigo fica intacto
/// mesmo com `require_auth`; com token apresentado, vale o fail-closed.
pub fn service_token_identity(
    db: &Database,
    headers: &HeaderMap,
) -> Result<Option<RequestIdentity>, AuthError> {
    match presented_service_token_identity(db, headers) {
        None => Ok(None),
        Some(Ok(identity)) => Ok(Some(identity)),
        Some(Err(err)) => Err(err),
    }
}

/// Guarda de escopo: rota fora do escopo `read` recusa token de serviço
/// com `403`. Identidade comum (Remote-User) passa direto.
pub fn ensure_not_service_token(identity: &RequestIdentity) -> Result<(), Box<Response>> {
    if identity.is_service_token() {
        Err(Box::new(
            (StatusCode::FORBIDDEN, "Token de serviço é somente leitura").into_response(),
        ))
    } else {
        Ok(())
    }
}

/// Guarda de escrita: token `read` recebe `403`; token `rw` e identidade
/// comum passam, e as regras de escopo/ACL de cada rota decidem o resto.
pub fn ensure_write_allowed(identity: &RequestIdentity) -> Result<(), Box<Response>> {
    match &identity.service_token {
        Some(token) if !token.scope.can_write() => Err(Box::new(
            (StatusCode::FORBIDDEN, "Token de serviço é somente leitura").into_response(),
        )),
        _ => Ok(()),
    }
}

/// Registra auditoria do acesso conforme a origem da identidade:
/// token de serviço na tabela dele, porta OIDC na dela. Identidade
/// comum (Remote-User) não é auditada, como sempre foi. Falha de
/// auditoria não derruba a leitura.
pub fn audit_access(
    db: &Database,
    identity: &RequestIdentity,
    route: &str,
    target: Option<&str>,
) {
    if let Some(token) = &identity.service_token {
        let _ = db.registrar_acesso_service_token(token, route, target);
    } else if identity.via_oidc {
        let _ = db.registrar_acesso_oidc(&identity.user_id, route, target);
    }
}

/// Bearer bruto do cabeçalho `Authorization`, sem juízo de formato:
/// quem decide o que ele é são as vias de identidade, na ordem.
fn bearer_token_bruto(headers: &HeaderMap) -> Option<String> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let token = raw.strip_prefix("Bearer ")?.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

/// Extractor opcional do IP de origem compatível com `ConnectInfo<SocketAddr>` e testes `oneshot`.
#[derive(Debug, Clone, Copy)]
pub struct PeerIp(pub IpAddr);

impl<S> FromRequestParts<S> for PeerIp
where
    S: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        Ok(PeerIp(ip))
    }
}

/// Extrai o IP de origem a partir das extensões da requisição (fallback `127.0.0.1` em testes).
pub fn peer_ip_from_extensions(extensions: &axum::http::Extensions) -> IpAddr {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

/// Verifica se o nome de usuária é seguro para compor caminhos em `users/<user_id>/`.
pub fn is_valid_username(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 64 || raw == "." || raw == ".." {
        return false;
    }
    if raw.eq_ignore_ascii_case("users") || raw.eq_ignore_ascii_case("shared") {
        return false;
    }
    raw.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Verifica se um endereço IP pertence a algum bloco CIDR configurado.
pub fn is_ip_in_cidrs(ip: IpAddr, cidrs: &[String]) -> bool {
    cidrs.iter().any(|raw| ip_matches_cidr(ip, raw.trim()))
}

fn ip_matches_cidr(ip: IpAddr, cidr: &str) -> bool {
    if cidr.is_empty() {
        return false;
    }
    let (addr_str, prefix_opt) = match cidr.split_once('/') {
        Some((a, p)) => (a.trim(), Some(p.trim())),
        None => (cidr, None),
    };
    let Ok(net_ip) = addr_str.parse::<IpAddr>() else {
        return false;
    };
    match (ip, net_ip) {
        (IpAddr::V4(v4), IpAddr::V4(net_v4)) => {
            let prefix: u32 = match prefix_opt {
                Some(p) => match p.parse() {
                    Ok(v) if v <= 32 => v,
                    _ => return false,
                },
                None => 32,
            };
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            (u32::from(v4) & mask) == (u32::from(net_v4) & mask)
        }
        (IpAddr::V6(v6), IpAddr::V6(net_v6)) => {
            let prefix: u32 = match prefix_opt {
                Some(p) => match p.parse() {
                    Ok(v) if v <= 128 => v,
                    _ => return false,
                },
                None => 128,
            };
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix)
            };
            (u128::from(v6) & mask) == (u128::from(net_v6) & mask)
        }
        _ => false,
    }
}

fn header_non_empty<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_groups(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Extrai e valida identidade da usuária aplicando a guarda `trusted_proxy_cidrs`.
///
/// Token de serviço (`Authorization: Bearer cafo_svc_...`, #49) tem precedência:
/// se o formato é apresentado, ele precisa verificar — token inválido, expirado
/// ou revogado é `401`, sem cair para o fallback Remote-User/`default`.
///
/// Bearer que não é token de serviço, com a porta OIDC configurada
/// (#115), é access token de cliente: valida no userinfo ou é `401`,
/// também sem fallback. Sem a porta configurada, segue ignorado
/// como sempre foi.
pub async fn extract_identity(
    config: &Config,
    db: &Database,
    oidc: Option<&crate::oidc::OidcValidator>,
    peer_ip: IpAddr,
    headers: &HeaderMap,
) -> Result<RequestIdentity, AuthError> {
    if let Some(identity) = presented_service_token_identity(db, headers) {
        return identity;
    }

    if let (Some(validador), Some(bruto)) = (oidc, bearer_token_bruto(headers)) {
        return validador
            .validar(&bruto)
            .await
            .ok_or(AuthError::InvalidAccessToken);
    }

    let remote_user = header_non_empty(headers, "remote-user")
        .or_else(|| header_non_empty(headers, "x-forwarded-user"));
    let remote_groups = header_non_empty(headers, "remote-groups");

    if remote_user.is_some() || remote_groups.is_some() {
        if !is_ip_in_cidrs(peer_ip, &config.trusted_proxy_cidrs) {
            return Err(AuthError::UntrustedProxy);
        }
        if let Some(raw_user) = remote_user {
            if !is_valid_username(raw_user) {
                return Err(AuthError::InvalidUsername);
            }
            let groups = remote_groups.map(parse_groups).unwrap_or_default();
            return Ok(RequestIdentity {
                user_id: raw_user.to_string(),
                groups,
                service_token: None,
                via_oidc: false,
            });
        }
    }

    if config.require_auth {
        return Err(AuthError::Unauthenticated);
    }

    Ok(RequestIdentity {
        user_id: "default".to_string(),
        groups: Vec::new(),
        service_token: None,
        via_oidc: false,
    })
}
