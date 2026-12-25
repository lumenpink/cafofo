# CI no GitHub e delivery em casa

Contrato permanente de como a CI do cafofo roda e de como os artefatos
chegam à entrega. Substitui o desenho da onda 2 (ticket #92: checks no
GitHub, publicação em casa) pelo desenho fechado em 2026-12-20
(ticket #99): **tudo roda no GitHub — checks e builds — e em casa é só
delivery**. A publicação do pacote na forja foi revista em 2026-12-25
(ticket #139, decisão da dona): a CI publica o pacote genérico pelo
molde do Lauda e notifica o Gossnab — a entrega segue em casa.

## Papéis das forjas

- A **Gambi** (`gambi.2lp.in/lumen/cafofo`) é a forja canônica: tickets,
  PRs, ciclo cccp e merge nascem e fecham lá. Merge é ato exclusivo
  da forja.
- O **GitHub** (`github.com/lumenpink/cafofo`) é o espelho público e o
  **único executor de CI**: checks, builds e empacotamento rodam lá,
  alimentado por push mirror da Gambi. O Actions do espelho está
  habilitado (repo criado por push mirror nasce com Actions
  desabilitado; habilitado via API em 2026-12-16, no ticket #92).
- **Em casa é só delivery**: quem entrega é o Kombinat, sob despacho
  do Gossnab (Banca pros binários, Pratilera pro APK, Cloudflare Pages
  pro site, stack no obizero pro serviço — `.gost/delivery.toml`).
  Quem **publica o pacote** é a CI, pelo molde do Lauda (job
  `publish` + `notify` OIDC + `version-bump` depois da publicação):
  a cláusula do gossnab#111 de que "a CI não publica nada" foi
  revogada neste repo pela decisão da dona de 2026-12-25 (ticket
  #139) — o desenho anterior deixava a VERSION andar sem pacote
  publicado (a versão fantasma do gossnab#135).

## Workflow único

Só existe um workflow: `.github/workflows/ci.yml`. O diretório
`.forgejo/workflows/` foi removido por inteiro (ticket #99, mesmo
padrão do gossnab#110): o runner de casa está desligado e nenhum job
roda na Gambi.

Jobs:

- `test` — checks: checkout, `safe.directory` pro git do contêiner,
  configuração do registro Cargo da Gambi, `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings`,
  `cargo test --all-targets` e a auditoria `cccp check --strict || true`,
  no contêiner hermético `ghcr.io/lumenpink/gost-ci-cross:latest`.
- `build-multiarch` — compila o binário pras três plataformas
  (x86_64 musl, aarch64 musl, x86_64 Windows) e empacota
  `dist/packages/` exatamente como o antigo `deploy-banca` fazia —
  tarballs, binários puros, manifesto de canal gerado pelo próprio
  binário e `SHA256SUMS` — **sem publicar**: o pacote sobe como
  artefato do Actions.
- `build-apk` — build do APK Android via `scripts/package-apk.sh`
  (imagem hermética `ghcr.io/lumenpink/gost-ci-flutter:latest`),
  validação de tamanho mínimo e o **gate de versão canônica**
  (`scripts/verify-apk-version.sh`, gost#87) antes de subir o artefato.
  O APK sai com **assinatura descartável de debug** — a assinatura de
  release não acontece na CI (ver "Assinatura do APK").
- `build-container` — só o `docker build` da imagem do serviço (prova
  de que o Dockerfile constrói). **Sem push**: o destino da imagem pra
  CD é parte da pendência de contrato de entrega, abaixo.
- `publish` — a jusante dos dois builds (`needs: [build-multiarch,
  build-apk]`), baixa os artefatos e sobe o **pacote genérico** pra
  forja via `cccp package upload` (arquivos de `dist/packages/`, o
  `cafofo.apk` e o bundle de `site/` com o APK no caminho canônico),
  na versão do `VERSION` do commit, emitindo os descritores dos
  artefatos (`descriptor-cafofo`). As coordenadas da forja vêm das
  variáveis do repo (`FORGE_URL`/`FORGE_REPO`); sem elas, o passo
  pula como verde (desacoplamento).
- `notify` — monta o `ci-manifest.json` dos descritores, publica na
  release `latest` do GitHub e chama o receptor `ci_ready` do
  Gossnab com o token **OIDC** efêmero do run (molde do
  gossnab#119/#120; sem segredo compartilhado). Destino e audiência
  por variáveis (`GOSSNAB_URL`/`GOSSNAB_AUDIENCE`); sem elas, o job
  nem entra.
- `version-bump` — **depois** do publish (`needs: [publish]`):
  calcula a próxima versão dev pelo cccp e devolve à main pela rota
  do PR curto (gost#85), mergeando ele mesmo com o veredito verde do
  GitHub pro head exato; o merge carrega `[skip ci]`. Bump antes da
  publicação é o mecanismo da versão fantasma (gossnab#135) — a
  ordem aqui é a trava.

Todos os jobs têm a guarda
`if: github.server_url == 'https://github.com'` (se a Forgejo ler o
arquivo pelo fallback, o job é pulado sem custo).

Gatilhos: `push` em qualquer branch roda os checks (é o que permite ler
o verde do GitHub no head exato da branch antes do merge na forja);
`pull_request` pra `main` também. Os jobs de build rodam só em push pra
`main` e em tags `v*` — a condição mora no `if` de cada job de build.

## Artefatos e versão

- A versão de tudo é o `VERSION` do commit, sem sufixo derivado
  (gost#87, ticket #93): versão é identidade, não rótulo. O ref só
  classifica o canal (tag `v*` = stable; resto = nightly).
- Artefatos do Actions, nomeados pela versão canônica:
  - `cafofo-multiarch-<versão>` — o conteúdo de `dist/packages/`;
  - `cafofo-apk-<versão>` — o `site/cafofo.apk` com a versão canônica
    verificada (gate do gost#87) e assinatura descartável de debug;
    a assinatura de release é aplicada na delivery (ver abaixo);
  - `cafofo-site-<versão>` — o conteúdo de `site/` (bundle do site,
    insumo da entrega pro Cloudflare Pages).
- O gate do gost#87 continua valendo no `build-apk`: o manifesto do APK
  gerado tem que carregar exatamente o `VERSION` do commit
  (versionName) e o contador dev dele (versionCode), ou o job falha
  antes de qualquer artefato existir.

## Assinatura do APK

Decisão de 2026-12-20 (ticket #103): **a keystore da fábrica
(`in_twolp_release.keystore`) nunca sai de casa** — nada de segredo de
assinatura nos Actions secrets do espelho. Quem assina de release é a
delivery, não a CI.

- **No GitHub**, sem a keystore presente, o `buildType release` de
  `mobile/android/app/build.gradle.kts` cai pra signingConfig `debug`
  embutida do AGP: o APK sai com chave descartável (DN
  `CN=Android Debug`), suficiente pro gate de versão canônica e pro
  transporte como artefato do Actions. A signingConfig `release` da
  fábrica só é usada quando está completa (`storeFile` presente).
- **Na delivery**, o Kombinat assina com a keystore que já mora no
  servidor (`/etc/gossnab/keys/in_twolp_release.keystore`), com gates
  de assinante e de versão canônica antes de qualquer publicação na
  Pratilera — o desenho completo é o ticket kombinat#75: APK sem
  assinatura ou com a descartável é zipalinhado e assinado; APK já com
  a assinatura da fábrica passa intocado; APK com qualquer outro
  assinante é recusado.
- **Em casa** (build local com a keystore presente), nada muda: o
  Gradle usa a signingConfig `release` da fábrica, o
  `scripts/sign-release.sh` reafirma a assinatura no
  `scripts/package-apk.sh` e o gate `CN=in.twolp` confere o resultado.

## Armadilhas travadas

- **Registro nos dois CARGO_HOME** (quati#26): em job de contêiner o
  GitHub força `HOME=/github/home`, mas a imagem gost-ci fixa
  `CARGO_HOME=/root/.cargo`. O passo de configuração grava
  `$HOME/.cargo/config.toml` **e** `${CARGO_HOME:-$HOME/.cargo}/config.toml`,
  senão o cargo não enxerga o índice do registro gambi. O registro é
  `auth-required: false` pra download; nenhum `credentials.toml` é
  escrito (contrato do ticket #83, agora auditando `.github/workflows`).
- **Só `no_proxy` minúsculo**: `no_proxy` e `NO_PROXY` juntos no mesmo
  mapa `env` fazem o compilador de workflows do GitHub rejeitar o
  arquivo inteiro.
- **`safe.directory` pós-checkout** em todo job de contêiner que roda
  git: o registro que o `actions/checkout` faz vale só pra HOME
  temporária dele.
- **Imagens herméticas do GHCR**: `ghcr.io/lumenpink/gost-ci-cross:latest`
  e `ghcr.io/lumenpink/gost-ci-flutter:latest` — nunca o registro local
  da Gambi.

## Pendências nomeadas (entrega)

As três pendências originais desta seção foram **resolvidas pelo
ticket #139** (2026-12-25), pelo molde do Lauda:

1. **Job `notify`** — o molde canônico pousou: é o notify OIDC do
   gossnab#119/#120 (o desenho HMAC do gossnab#112 foi superado
   antes de nascer). O job existe e segue o molde, sem webhook
   improvisado.
2. **Segredo de notificação** — aposentado pelo OIDC: não há
   `GOSSNAB_GITHUB_WEBHOOK_SECRET`; a autenticação é o token
   efêmero do próprio run. O que a esteira precisa é o secret
   `GAMBI_2LP_IN_TOKEN` nos Actions secrets do espelho (publicação
   do pacote e o PR de bump), registrado por quem detém a
   credencial — sem ele, publish e bump morrem ruidosos
   (`ERR_BUMP_PUSH`), por desenho.
3. **Fonte de busca da entrega** — estabelecida: o `kn delivery`
   resolve os artefatos por (app, versão) a partir do **pacote
   genérico da forja** que o job `publish` sobe; o `location` de
   cada descritor aponta pra esse pacote. Segue em aberto só o
   destino da imagem de contêiner do `build-container`.

A prova deste desenho continua sendo a ponta: pacote publicado na
versão do commit, despacho do Gossnab e o índice da Pratilera com a
entrada `in.twolp.cafofo` — verde no meio da cadeia não é entrega.

## Contratos em teste

- `tests/github_workflow_test.rs` — trava este desenho: workflow único
  no GitHub, `.forgejo/workflows` ausente, jobs e guardas, artefatos
  nomeados pela canônica, gate do gost#87, a esteira de publicação
  do molde do Lauda (publish/notify/bump na ordem certa) e as
  proibições que restam (sem push de imagem, sem token legado, sem
  segredo de webhook), armadilhas acima.
- `tests/distribution_contract_test.rs` e
  `tests/canonical_apk_version_test.rs` — os trechos de workflow
  apontam pra `.github/workflows/ci.yml`.
- `tests/mobile_contract_test.rs` — o fallback de assinatura do
  `build.gradle.kts`: a signingConfig `release` da fábrica só vale
  completa; sem ela, o build cai pra `debug` embutida do AGP e nenhum
  passo do workflow depende de keystore ou segredo de assinatura.
- `tests/test-ci-sem-token-download.sh` — contrato do ticket #83
  auditando `.github/workflows`.
- Aposentados com o workflow da forja: `tests/test-ci-permissions.sh`
  (a proibição de `permissions:` era do parser da Forgejo) e
  `tests/test-ci-deploy-banca-dispatch.sh` (a fiação do ticket #85 —
  publish da CI pra Banca via `notify-banca.sh` — foi aposentada pela
  decisão do gossnab#111; no desenho do #139 quem despacha a entrega
  segue sendo o Gossnab, agora avisado pelo notify OIDC). O script
  `scripts/notify-banca.sh` permanece no repo como ferramenta manual
  da Banca.
