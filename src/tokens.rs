//! Adoção da crate `cara-cracha` (módulo `tokens`) pelo Mocambo
//! (#125; contrato em docs/dev/tokens-de-servico-web.md).
//!
//! Aqui mora o que é do Mocambo na adoção: o catálogo de escopos
//! do serviço, a montagem do `ServicoTokens` sobre a `LojaSqlite`
//! no mesmo arquivo do banco do app, a migração dos tokens
//! legados (#49/#110) para a loja da crate, as rotas da crate com
//! a guarda de proxy confiável herdada do #110 e as traduções
//! entre os tipos da crate e os tipos internos do #49.

use cara_cracha::tokens::axum_adapter::{self, ConfigGestao};
use cara_cracha::tokens::sqlite::LojaSqlite;
use cara_cracha::tokens::{
    Catalogo, ConfigServico, EntropiaSO, ErroLoja, Escopo, InfoToken, LojaTokens, RegistroToken,
    RelogioSistema, Restricao, Risco, ServicoTokens, TipoRestricao, TokenVerificado,
};
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::auth::{is_ip_in_cidrs, peer_ip_from_extensions};
use crate::service_tokens::{ServiceTokenInfo, ServiceTokenScope, VerifiedServiceToken};

/// O serviço de tokens do Mocambo, sobre a loja SQLite da crate.
pub type ServicoTokensMocambo = ServicoTokens<LojaSqlite, EntropiaSO, RelogioSistema>;

/// Handle compartilhado do serviço (a `Database` e as bordas).
pub type ServicoCompartilhado = Arc<Mutex<ServicoTokensMocambo>>;

/// Prefixo dos tokens do Mocambo, herdado do #49.
pub const PREFIXO: &str = crate::service_tokens::SERVICE_TOKEN_PREFIX;

/// Catálogo de escopos do Mocambo, publicado em
/// `GET /api/service-tokens/catalog`. Os ids são os escopos reais
/// do #49 (`read`/`rw`): renomear quebraria os tokens emitidos e
/// a checagem de escopo da autenticação (decisão no contrato).
pub fn catalogo_mocambo() -> Catalogo {
    Catalogo::novo(
        "mocambo",
        vec![
            Escopo {
                id: "read".to_string(),
                rotulo: "Leitura".to_string(),
                descricao: "Permite listar, buscar e baixar arquivos do espaço da usuária \
                            e das pastas compartilhadas com ela, sem alterar nada."
                    .to_string(),
                risco: Risco::Leitura,
                restricoes: vec![TipoRestricao::Grupo],
            },
            Escopo {
                id: "rw".to_string(),
                rotulo: "Leitura e escrita".to_string(),
                descricao: "Permite tudo do escopo de leitura e também enviar, alterar e \
                            apagar arquivos dentro do mesmo espaço."
                    .to_string(),
                risco: Risco::Escrita,
                restricoes: vec![TipoRestricao::Grupo],
            },
        ],
    )
    .expect("catálogo do Mocambo é válido por construção")
}

/// Configuração do serviço adotante: prefixo + catálogo.
pub fn config_mocambo() -> ConfigServico {
    ConfigServico::nova(PREFIXO, catalogo_mocambo())
        .expect("configuração do Mocambo é válida por construção")
}

/// Abre a loja da crate no arquivo dado (o banco do app): o
/// esquema `cara_cracha_*` é aplicado pela própria loja.
pub fn abrir_loja(caminho: &Path) -> Result<LojaSqlite, ErroLoja> {
    LojaSqlite::abrir(caminho)
}

/// Monta o serviço de tokens sobre a loja, com a entropia e o
/// relógio do sistema.
pub fn montar_servico(loja: LojaSqlite) -> ServicoCompartilhado {
    Arc::new(Mutex::new(ServicoTokens::novo(
        config_mocambo(),
        loja,
        EntropiaSO,
        RelogioSistema,
    )))
}

/// Migração zero dos tokens legados (#49/#110) para a loja da
/// crate, pela porta `LojaTokens`: cada linha de `service_tokens`
/// vira um registro da crate (o escopo vira a lista de escopos; os
/// `groups` viram restrições do tipo `grupo`) e a auditoria do
/// token em `service_token_audit` é copiada junto. Idempotente:
/// token já presente na loja (id ou hash) é pulado, com a
/// auditoria dele. Linhas com escopo fora de `read`/`rw` eram
/// mortas no modelo antigo (a verificação as recusava) e não
/// migram. As tabelas legadas ficam intactas; nada mais as lê.
pub fn migrar_legado(conn: &rusqlite::Connection, loja: &mut LojaSqlite) -> Result<u32, ErroLoja> {
    let tem_tabela: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master
             WHERE type = 'table' AND name = 'service_tokens'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| ErroLoja(format!("consultando a tabela legada: {e}")))?;
    if !tem_tabela {
        return Ok(0);
    }

    let mut stmt = conn
        .prepare(
            "SELECT id, user_id, name, scope, groups, token_hash, created_at, expires_at, revoked
             FROM service_tokens ORDER BY created_at ASC, rowid ASC",
        )
        .map_err(|e| ErroLoja(format!("preparando a leitura do legado: {e}")))?;
    let legados = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
            ))
        })
        .map_err(|e| ErroLoja(format!("lendo os tokens legados: {e}")))?;

    let mut migrados = 0u32;
    for legado in legados {
        let (id, user_id, nome, escopo, groups, hash, criado_em, expira_em, revogado) =
            legado.map_err(|e| ErroLoja(format!("lendo um token legado: {e}")))?;
        if ServiceTokenScope::from_db(&escopo).is_none() {
            continue;
        }
        let registro = RegistroToken {
            id: id.clone(),
            dona: user_id,
            nome,
            escopos: vec![escopo],
            restricoes: groups
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|g| Restricao {
                    tipo: TipoRestricao::Grupo,
                    valor: g.to_string(),
                })
                .collect(),
            hash,
            criado_em,
            expira_em,
            revogado: revogado != 0,
            ultimo_uso: None,
        };
        if loja.inserir(&registro).is_err() {
            // Já está na loja (migração anterior ou token atual
            // com o mesmo id/hash): pular sem duplicar auditoria.
            continue;
        }
        migrados += 1;

        let tem_auditoria: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master
                 WHERE type = 'table' AND name = 'service_token_audit'",
                [],
                |row| row.get(0),
            )
            .map_err(|e| ErroLoja(format!("consultando a auditoria legada: {e}")))?;
        if tem_auditoria {
            let mut stmt_audit = conn
                .prepare(
                    "SELECT route, target, created_at FROM service_token_audit
                     WHERE token_id = ?1 ORDER BY id ASC",
                )
                .map_err(|e| ErroLoja(format!("preparando a auditoria legada: {e}")))?;
            let entradas = stmt_audit
                .query_map(rusqlite::params![id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(|e| ErroLoja(format!("lendo a auditoria legada: {e}")))?;
            for entrada in entradas {
                let (rota, alvo, em) =
                    entrada.map_err(|e| ErroLoja(format!("lendo uma auditoria legada: {e}")))?;
                loja.registrar_auditoria(&id, &rota, alvo.as_deref(), em)?;
            }
        }
    }
    Ok(migrados)
}

/// Guarda herdada do #110 sobre as rotas da crate: cabeçalho
/// `Remote-*` só vale vindo de proxy confiável (a mesma regra do
/// `extract_identity` nas demais rotas). Sem cabeçalho, a
/// requisição segue — quem exige sessão são as rotas da crate.
async fn guarda_proxy_confiavel(
    axum::extract::State(cidrs): axum::extract::State<Vec<String>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let tem_remoto = ["remote-user", "remote-groups"]
        .iter()
        .any(|nome| req.headers().get(*nome).is_some_and(|v| !v.is_empty()));
    if tem_remoto {
        let ip = peer_ip_from_extensions(req.extensions());
        if !is_ip_in_cidrs(ip, &cidrs) {
            return (
                axum::http::StatusCode::FORBIDDEN,
                "Cabeçalho de proxy de origem não confiável",
            )
                .into_response();
        }
    }
    next.run(req).await
}

/// As rotas de tokens da crate, prontas para mergear na raiz do
/// roteador do Mocambo: página `/tokens`, API do contrato e
/// catálogo, atrás da guarda de proxy confiável. O Mocambo não
/// declara identidades de serviço gerenciáveis: cada usuária
/// administra só os próprios tokens, como no #110.
pub fn rotas_tokens(loja: LojaSqlite, trusted_proxy_cidrs: Vec<String>) -> axum::Router {
    let gestao = ConfigGestao::nova(Vec::new());
    let servico = ServicoTokens::novo(config_mocambo(), loja, EntropiaSO, RelogioSistema);
    axum_adapter::rotas(gestao, servico).layer(axum::middleware::from_fn_with_state(
        trusted_proxy_cidrs,
        guarda_proxy_confiavel,
    ))
}

/// Traduz o token verificado da crate para o tipo interno do
/// #49: escopo efetivo `rw` se a lista contém `rw`, senão `read`;
/// grupos são as restrições do tipo `grupo`.
pub fn para_verified(verificado: &TokenVerificado) -> VerifiedServiceToken {
    VerifiedServiceToken {
        id: verificado.id.clone(),
        user_id: verificado.dona.clone(),
        scope: if verificado.tem_escopo("rw") {
            ServiceTokenScope::Rw
        } else {
            ServiceTokenScope::Read
        },
        groups: verificado
            .restricoes
            .iter()
            .filter(|r| r.tipo == TipoRestricao::Grupo)
            .map(|r| r.valor.clone())
            .collect(),
    }
}

/// Traduz o tipo interno para o verificado da crate (para
/// registrar acesso com último uso pelo núcleo).
pub fn de_verified(verified: &VerifiedServiceToken) -> TokenVerificado {
    TokenVerificado {
        id: verified.id.clone(),
        dona: verified.user_id.clone(),
        escopos: vec![verified.scope.as_str().to_string()],
        restricoes: verified
            .groups
            .iter()
            .map(|g| Restricao {
                tipo: TipoRestricao::Grupo,
                valor: g.clone(),
            })
            .collect(),
    }
}

/// Traduz os metadados da crate para o `ServiceTokenInfo`
/// interno (a forma que a CLI imprime).
pub fn para_info(info: &InfoToken) -> ServiceTokenInfo {
    ServiceTokenInfo {
        id: info.id.clone(),
        user_id: info.dona.clone(),
        name: info.nome.clone(),
        scope: if info.escopos.iter().any(|e| e == "rw") {
            ServiceTokenScope::Rw
        } else {
            ServiceTokenScope::Read
        },
        groups: info
            .restricoes
            .iter()
            .filter(|r| r.tipo == TipoRestricao::Grupo)
            .map(|r| r.valor.clone())
            .collect(),
        created_at: info.criado_em,
        expires_at: info.expira_em,
        revoked: info.revogado,
    }
}
