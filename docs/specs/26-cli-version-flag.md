# Especificação — Ticket #26: flag `--version` na CLI

- **Ticket**: [#26](https://gambi.2lp.in/lumen/mocambo/issues/26)
- **Data**: 2026-12-13

## Contrato

- `mocambo --version` e `mocambo -V` imprimem `mocambo <versão canônica>`
  em stdout e encerram com código 0, sem subir listener de rede, sem
  abrir o SQLite e sem carregar configuração.
- A versão canônica é a de compilação (`CARGO_PKG_VERSION`), que o
  CCCP mantém sincronizada com o arquivo `VERSION` da raiz.
- A flag só é reconhecida como primeiro argumento; subcomandos
  existentes (tokens de serviço) não mudam.

## Validação

- `tests/cli_version_test.rs`: executa o binário compilado com
  `--version` e `-V`, exige exit 0, saída exata e término imediato
  (timeout curto no teste — se o servidor subisse, o processo não
  encerraria).
