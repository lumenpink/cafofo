# Especificação — Ticket #12: conformidade XDG e entrega via Banca (fatia entregue + plano do resto)

- **Ticket**: [#12](https://gambi.2lp.in/lumen/mocambo/issues/12)
- **Data**: 2026-12-13 (avaliação e fatia barata; segunda fatia no mesmo dia)

## Avaliação honesta do escopo

O ticket mistura três frentes. Estado em 2026-12-13:

1. **CI soberano → Banca**: já existe em grande parte — `deploy-banca`/
   `deploy-apk` no `.forgejo/workflows/ci.yml` compilam no runner
   soberano e publicam pacotes genéricos na Gambi; `package-apk.sh`
   sobe o APK para o R2 e dispara o dispatch da Banca (spec
   `12-banca-pratilera-dispatch.md`). Não há publicação de binários no
   Codeberg no workflow atual (só fallback de pull da imagem Flutter).
   **Falta**: retenção 5 stable / 10 nightly em
   `banca.2lp.in/downloads/mocambo/` — isso vive no repo/serviço da
   Banca e no R2, não neste repo.
2. **Configuração XDG + subcomandos `config`**: não existia. É a fatia
   barata e autocontida — **entregue aqui**.
3. **Auto-atualização atômica** (`update`/`check-update`, checagem no
   startup, `auto_update`): dependia de um manifesto de versões da
   Banca que não existia. **Contrato desenhado e updater entregue**
   na segunda fatia (abaixo). O ticket permanece aberto só por 1
   (retenção/exposição no lado da Banca).

## Fatia entregue

Módulo `src/user_config.rs` + CLI em `src/main.rs`:

- Caminhos OpenDesktop/XDG: `$XDG_CONFIG_HOME/mocambo/config.toml`
  (fallback `~/.config/mocambo/config.toml`) e
  `$XDG_STATE_HOME/mocambo/update_check.json` (fallback
  `~/.local/state/mocambo/update_check.json`); XDG relativo é ignorado
  (regra da especificação XDG), como manda o padrão.
- `config.toml`: `channel = "stable"|"nightly"`, `pinned`, `pin`,
  `auto_check` (padrão `true`), `check_interval_hours` (padrão 24),
  `auto_update` (padrão `false`). Arquivo ausente = padrões; inválido =
  erro explícito, sem sobrescrever. Gravação atômica (tmp + rename no
  mesmo diretório).
- Precedência de canal: flag `--channel` > env `MOCAMBO_CHANNEL` >
  `config.toml` > `stable` (função pura testada; a flag entra com o
  updater).
- Travamento: `pinned = true` ou `pin = "<versão>"` bloqueia update
  sem `--force` e silencia alerta (predicado puro testado).
- Subcomandos: `mocambo config show`, `config get [chave]`,
  `config pin [<versão>]` (sem versão, fixa a atual), `config unpin`,
  `config set-auto-check <true|false>`,
  `config set-channel <stable|nightly>`,
  `config set-auto-update <true|false>`. Nenhum sobe o servidor.

## Segunda fatia — manifesto da Banca + updater (entregue)

Autorizada pela Lumen em 2026-12-13 ("toca o resto do #12").

### Contrato do manifesto (v1)

Um JSON por canal, servido pela Banca:

- URL: `https://banca.2lp.in/downloads/mocambo/<canal>.json`
  (`stable.json` / `nightly.json`). A base é configurável por
  `--base-url` ou env `MOCAMBO_UPDATE_BASE_URL` (testes usam
  `file://`).
- Formato (`schema_version: 1`):

```json
{
  "schema_version": 1,
  "project": "mocambo",
  "channel": "stable",
  "version": "0.3.0",
  "published_at": "2026-12-13T18:00:00Z",
  "artifacts": [
    {
      "platform": "linux-amd64",
      "name": "mocambo-0.3.0-linux-amd64",
      "url": "https://banca.2lp.in/downloads/mocambo/stable/mocambo-0.3.0-linux-amd64",
      "sha256": "<hex>",
      "size": 1234567
    }
  ]
}
```

- `platform`: `linux-amd64` | `linux-arm64` | `windows-amd64`
  (mesmos sufixos dos pacotes do CI). O artefato do manifesto é o
  **binário puro** (sem tar/zip); os pacotes `.tar.gz`/`.zip`
  continuam existindo para instalação manual.
- `url` pode ser relativa à base do canal. `sha256` e `size` são
  obrigatórios: o updater confere os dois antes de instalar.
- Geração: `mocambo generate-manifest --channel <canal> --version
  <versão> --dir <dir> [--base-url <url>] [--published-at <rfc3339>]`
  varre `<dir>` por `mocambo-<versão>-<plataforma>`, calcula
  sha256/tamanho e escreve `<canal>.json` no mesmo diretório. O job
  `deploy-banca` do CI passa a copiar os binários puros para
  `dist/packages/` e gerar o manifesto, que sobe pelo mesmo
  `cccp package upload` dos demais artefatos.
- **Fora deste repo (passo nomeado)**: a Banca expor os pacotes em
  `downloads/mocambo/` e aplicar a retenção 5 stable / 10 nightly
  (serviço da Banca + R2). Sem isso o updater não encontra manifesto
  em produção, mas todo o caminho é exercitável com `file://`.

### Comparação de versões

Núcleo numérico (`0.3.0`) comparado componente a componente; sufixo
`-dev.<n>` ordena antes da release do mesmo núcleo e entre devs pelo
`<n>`; metadado de build (`+...`) é ignorado. Suficiente para o
versionamento CCCP deste repo; não é um SemVer completo.

### `check-update`

`mocambo check-update [--channel <canal>] [--force] [--base-url <url>]`:

- Resolve o canal pela precedência flag > `MOCAMBO_CHANNEL` > config
  > stable, baixa o manifesto, compara com a versão compilada e grava
  `$XDG_STATE_HOME/mocambo/update_check.json` (gravação atômica):
  `checked_at_unix`, `channel`, `current_version`, `latest_version`,
  `update_available`, `pinned`.
- Pinado sem `--force`: registra o estado com `update_available =
  false` e avisa que o pin bloqueia. Não baixa artefato.

### `update` atômico

`mocambo update [--channel <canal>] [--force] [--base-url <url>]`:

- Destino: `~/.local/bin/mocambo` (override de teste:
  `MOCAMBO_INSTALL_PATH`). Pin bloqueia sem `--force` (erro).
- Baixa o artefato da plataforma atual, confere `size` e `sha256`
  **antes** de tocar no destino; divergência aborta sem alterar nada.
- Instala: temporário no mesmo diretório do destino, chmod 755
  (Unix), backup do binário atual em `mocambo.bak`, rename sobre o
  destino e sanidade pós-instalação (`<destino> --version`). Qualquer
  falha depois do backup restaura o backup (rollback) e remove o
  temporário.

### Startup

Na subida do servidor (não nos subcomandos de CLI): se `auto_check`
ligado, não pinado e o intervalo `check_interval_hours` desde o
último `update_check.json` venceu, uma thread destacada faz a
checagem (timeout curto, erros engolidos), grava o estado e, havendo
versão mais nova, emite **um** alerta discreto em stderr. Com
`auto_update = true`, a mesma thread aplica o update — o processo em
execução não é afetado; vale para o próximo arranque. Nada disso
bloqueia a subida.

## Validação

- `tests/user_config_test.rs`: caminhos XDG (com/sem env, relativo
  ignorado), roundtrip TOML, precedência de canal, pin, e CLI de ponta
  a ponta com `XDG_CONFIG_HOME` temporário.
