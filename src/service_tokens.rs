//! Token de serviço somente leitura (ticket #49).
//!
//! Molde: service tokens do Lauda. O token em claro só existe na criação;
//! no servidor fica apenas o hash SHA-256. A identidade do token é uma
//! usuária comum para fins de escopo (`users/<user_id>/...` + ACLs de
//! pastas compartilhadas), com a restrição adicional do escopo `read`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;

pub const SERVICE_TOKEN_PREFIX: &str = "cafo_svc_";
pub const DEFAULT_EXPIRY_DAYS: u64 = 365;

/// Escopo de um token de serviço. `read` só lê; `rw` lê e escreve dentro
/// do escopo da identidade (espaço próprio + ACLs), nunca fora dele.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceTokenScope {
    Read,
    Rw,
}

impl ServiceTokenScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            ServiceTokenScope::Read => "read",
            ServiceTokenScope::Rw => "rw",
        }
    }

    pub fn from_db(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read" => Some(ServiceTokenScope::Read),
            "rw" => Some(ServiceTokenScope::Rw),
            _ => None,
        }
    }

    pub fn can_write(&self) -> bool {
        matches!(self, ServiceTokenScope::Rw)
    }
}

impl std::str::FromStr for ServiceTokenScope {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::from_db(raw).ok_or_else(|| format!("escopo de token inválido: {raw}"))
    }
}

/// Token recém-criado. `token` é o valor em claro, exibido uma única vez.
#[derive(Debug, Clone)]
pub struct CreatedServiceToken {
    pub id: String,
    pub token: String,
    pub expires_at: i64,
}

/// Metadados de um token existente, sem token e sem hash.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceTokenInfo {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub scope: ServiceTokenScope,
    pub groups: Vec<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub revoked: bool,
}

/// Identidade resolvida a partir de um token válido.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedServiceToken {
    pub id: String,
    pub user_id: String,
    pub scope: ServiceTokenScope,
    pub groups: Vec<String>,
}

/// Registro de auditoria de um acesso autenticado por token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceTokenAuditEntry {
    pub id: i64,
    pub token_id: String,
    pub route: String,
    pub target: Option<String>,
    pub created_at: i64,
}

/// Hash SHA-256 hexadecimal do token bruto, para armazenamento seguro.
pub fn hash_token(raw_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw_token.as_bytes());
    hex::encode(hasher.finalize())
}

fn random_hex(bytes: usize) -> std::io::Result<String> {
    let mut buf = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(hex::encode(buf))
}

/// Gera um token novo: prefixo + 32 bytes de entropia do sistema.
pub fn generate_token() -> std::io::Result<String> {
    Ok(format!("{SERVICE_TOKEN_PREFIX}{}", random_hex(32)?))
}

/// Gera um identificador curto e opaco para o token.
pub fn generate_token_id() -> std::io::Result<String> {
    random_hex(8)
}

/// O cabeçalho apresenta um token de serviço? Só o formato; a validade
/// é decidida pela verificação do hash no banco.
pub fn bearer_service_token(headers: &axum::http::HeaderMap) -> Option<String> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")?
        .trim();
    if raw.starts_with(SERVICE_TOKEN_PREFIX) && raw.len() > SERVICE_TOKEN_PREFIX.len() {
        Some(raw.to_string())
    } else {
        None
    }
}

/// Token de serviço apresentado como senha Basic (`usuária:token`),
/// para clientes que não mandam Bearer — o WebClient do Windows
/// mapeando unidade WebDAV (#63) é o caso. Só devolve `Some` quando
/// a senha tem o prefixo de token: Basic comum (ex.: senha do
/// Authelia na frente) continua ignorado como antes, e token
/// apresentado mas inválido é decidido pela verificação no banco,
/// fechado, sem fallback.
pub fn basic_service_token(headers: &axum::http::HeaderMap) -> Option<(String, String)> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Basic ")?
        .trim();
    let decoded = base64_decode(raw)?;
    let text = String::from_utf8(decoded).ok()?;
    let (user, password) = text.split_once(':')?;
    if password.starts_with(SERVICE_TOKEN_PREFIX) && password.len() > SERVICE_TOKEN_PREFIX.len() {
        Some((user.to_string(), password.to_string()))
    } else {
        None
    }
}

/// Decodificador base64 mínimo (alfabeto padrão, com ou sem
/// padding): não vale uma dependência nova só para o Basic.
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u32> {
        match byte {
            b'A'..=b'Z' => Some((byte - b'A') as u32),
            b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
            b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| *b != b'=').collect();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut acc: u32 = 0;
        for (i, byte) in chunk.iter().enumerate() {
            acc |= value(*byte)? << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if chunk.len() > 2 {
            out.push((acc >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(acc as u8);
        }
    }
    Some(out)
}
