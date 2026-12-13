# Especificação — Ticket #83: CI sem token nos jobs que só baixam crates

- **Ticket**: [#83](https://gambi.2lp.in/lumen/mocambo/issues/83)
- **Data**: 2026-12-13
- **Origem**: auditoria de tokens de 2026-12-13 (só leitura).

## Contexto verificado no código

- `.forgejo/workflows/ci.yml` tem três jobs que configuram o registro
  cargo da Gambi: `test` e `deploy-banca` escrevem
  `$HOME/.cargo/credentials.toml` com `secrets.LUMEN_REGISTRY_TOKEN`
  antes de `cargo test`/`cargo build`/`cargo zigbuild`.
- Não há `cargo publish` em nenhum workflow deste repo (conferido em
  `.forgejo/workflows/ci.yml`, único workflow do repo): todos os usos
  do registro são **download** de crates.
- O registro de crates da Gambi declara `auth-required: false` e
  responde sem autenticação (confirmado na auditoria, índice e
  `config.json` do registro). Token só é necessário para publicar
  pacote e para push — nenhum dos dois acontece neste workflow.
- Credencial escrita onde não é necessária amplia a superfície:
  qualquer passo comprometido do job lê um token que não precisava
  estar ali.

## Correção

- Remover a escrita do `credentials.toml` com token dos jobs `test` e
  `deploy-banca`.
- Manter a configuração do registro (`config.toml` com a URL do índice
  sparse da Gambi) — só o token sai.
- Não tocar em job que publica pacote ou faz push: neste repo não há
  nenhum; se um dia houver, o token continua restrito a ele.

## Validação

- `tests/test-ci-sem-token-download.sh`: contrato em shell no padrão
  da casa — falha se qualquer workflow voltar a escrever
  `credentials.toml` com token, com teste de mutação para provar
  sensibilidade.
- Suíte Rust local completa, `cargo fmt --check` e
  `cargo clippy --all-targets -- -D warnings` verdes (a mudança é só
  de CI, mas a suíte confirma que nada do repo depende do arquivo).
