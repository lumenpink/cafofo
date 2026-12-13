# Especificação — Ticket #12: conformidade XDG e entrega via Banca (fatia entregue + plano do resto)

- **Ticket**: [#12](https://gambi.2lp.in/lumen/mocambo/issues/12)
- **Data**: 2026-12-13 (avaliação e fatia barata)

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
   startup, `auto_update`): depende de um manifesto de versões da
   Banca que ainda não existe (URL/formato/sha256 por canal). Sem ele,
   qualquer updater seria invenção de contrato. **Não entregue**;
   plano nomeado abaixo. O ticket permanece aberto por 1 (retenção) e 3.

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

## Plano nomeado do resto (ticket aberto)

1. **Manifesto da Banca**: definir e publicar
   `banca.2lp.in/downloads/mocambo/` com manifesto por canal
   (versão, URL do artefato, sha256) e retenção 5 stable / 10 nightly
   (repo da Banca + R2; fora daqui).
2. **`check-update`**: ler o manifesto do canal efetivo, comparar com
   a versão atual, gravar `update_check.json` no XDG state, respeitar
   pin/`--force`.
3. **`update` atômico**: baixar para temporário no mesmo filesystem de
   `~/.local/bin/mocambo`, verificar sha256, chmod +x, substituir com
   backup e rollback automático em erro.
4. **Startup**: checagem não-bloqueante respeitando `auto_check` +
   `check_interval_hours`, alerta discreto só em stderr, silêncio se
   pinado; `auto_update` aplica para o próximo arranque.

## Validação

- `tests/user_config_test.rs`: caminhos XDG (com/sem env, relativo
  ignorado), roundtrip TOML, precedência de canal, pin, e CLI de ponta
  a ponta com `XDG_CONFIG_HOME` temporário.
