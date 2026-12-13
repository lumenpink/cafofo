# Especificação — Ticket #85: deploy-banca emitir release-published para a Banca

- **Ticket**: [#85](https://gambi.2lp.in/lumen/mocambo/issues/85)
- **Data**: 2026-12-13
- **Fecha o elo**: lumen/banca#73 / PR banca#74 (lado da Banca entregue);
  follow-up do mocambo#12.

## Contexto verificado no código

- O job `deploy-banca` de `.forgejo/workflows/ci.yml` compila os
  binários puros da CLI (linux-amd64, linux-arm64, windows-amd64),
  gera o manifesto de canal v1 (`generate-manifest`) e publica tudo
  nos pacotes genéricos da Gambi — mas **não** avisa a Banca.
- A Banca atualiza `downloads/mocambo/<canal>.json` no pipeline
  curador (`scripts/banca_pipeline.py`, repo `lumen/banca`), disparado
  por `repository_dispatch: release-published`
  (`.forgejo/workflows/dispatch.yml` da Banca). Hoje só o fluxo do APK
  dispara a Banca, e para outro workflow.
- Contrato do dispatch (GOST da Banca §5.1 e teste
  `test-downloads-channel-manifest.sh` da Banca, caso mocambo):
  `POST /api/v1/repos/lumen/banca/dispatches` com
  `event_type: "release-published"` e `client_payload`:
  `app=mocambo`, `channel` (`stable`/`nightly`, vocabulário do
  mocambo), `version`, `commit`, `repo_slug`, `run_id` e `assets` —
  cada asset com `target` (vocabulário do catálogo: `linux-x86_64`,
  `linux-arm64`, `windows-x86_64`), `type: "binary"`,
  `format: "raw"`, `filename`, `sha256` e `size`.
- Antes do disparo, os artefatos precisam estar no storage público:
  a auditoria da Banca (Etapa 1) faz HEAD em
  `dist.2lp.in/mocambo/<canal>/<arquivo>` e confere o conteúdo de
  `<arquivo>.sha256`. O storage é o bucket R2 `twolp-bucket`, chave
  `downloads/mocambo/<canal>/<arquivo>` — mesmo padrão de upload via
  `wrangler r2 object put` já usado por ayvu/joaju/mandu.

## Entrega

### 1. `scripts/notify-banca.sh` (novo, shell — sem Python em runtime)

- Monta o `client_payload` a partir de `dist/packages`: para cada
  binário puro `mocambo-<versão>-<plataforma>` presente, calcula
  `sha256` e `size` e mapeia a plataforma para o `target` do catálogo.
  Sem nenhum binário puro, falha (exit 1) — nunca despacha payload
  vazio, que a auditoria rejeitaria.
- `--upload`: sobe cada binário puro e o seu `<arquivo>.sha256`
  (formato `sha256sum`) para
  `twolp-bucket/downloads/mocambo/<canal>/` via wrangler.
- `--dispatch`: POST do dispatch para `lumen/banca` com
  `Authorization: token` de `$BANCA_DISPATCH_TOKEN` (padrão
  `$GIT_2LP_TOKEN`, já presente no job).
- `--dry-run`: imprime os `put` e o corpo do POST sem executar.
- Sem `--upload`/`--dispatch`, imprime o `client_payload` (uso em
  teste).

### 2. Workflow `deploy-banca`

- Novo passo final "Publicar binários no storage da Banca e notificar
  (release-published)", depois da publicação nos pacotes genéricos:
  roda `scripts/notify-banca.sh --upload --dispatch` com
  `CLOUDFLARE_API_TOKEN`/`CLOUDFLARE_ACCOUNT_ID` dos secrets.
- Sem `CLOUDFLARE_API_TOKEN`, o passo avisa e pula upload+dispatch
  (sem artefato no storage, a auditoria da Banca falharia e abriria
  issue espúria); os demais passos do job não mudam.

## Fora de escopo

- Qualquer mudança no repo da Banca (o pipeline curador já consome
  este payload; provado pelo teste dela com payload do mocambo).
- Validação HTTPS real de ponta a ponta (`check-update` numa máquina
  da Lumen) é posterior, dela — o aceite se confirma na primeira
  release da CLI que passar pela esteira com os secrets presentes.

## Validação

- `tests/test-ci-deploy-banca-dispatch.sh`: contrato em shell —
  confere a fiação do passo no workflow e exercita o
  `notify-banca.sh` contra um `dist` fictício (payload com os três
  alvos, sha256/size reais dos arquivos de mentira, dry-run de upload
  e de dispatch), com mutação.
- Suíte Rust local, fmt e clippy no mesmo estado da main (a mudança
  não toca Rust).
