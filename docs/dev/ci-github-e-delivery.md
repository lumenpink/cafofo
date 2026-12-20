# CI no GitHub e delivery em casa

Contrato permanente de como a CI do mocambo roda e de como os artefatos
chegam à entrega. Substitui o desenho da onda 2 (ticket #92: checks no
GitHub, publicação em casa) pelo desenho fechado em 2026-12-20
(ticket #99): **tudo roda no GitHub — checks e builds — e em casa é só
delivery**.

## Papéis das forjas

- A **Gambi** (`gambi.2lp.in/lumen/mocambo`) é a forja canônica: tickets,
  PRs, ciclo cccp e merge nascem e fecham lá. Merge é ato exclusivo
  da forja.
- O **GitHub** (`github.com/lumenpink/mocambo`) é o espelho público e o
  **único executor de CI**: checks, builds e empacotamento rodam lá,
  alimentado por push mirror da Gambi. O Actions do espelho está
  habilitado (repo criado por push mirror nasce com Actions
  desabilitado; habilitado via API em 2026-12-16, no ticket #92).
- **Em casa é só delivery**: quem publica é o Kombinat, sob despacho do
  Gossnab (Banca pros binários, Pratilera pro APK, Cloudflare Pages pro
  site, stack no obizero pro serviço — `.gost/delivery.toml`). A CI não
  publica nada e **não regrava nada na forja** (decisão do gossnab#111).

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
  - `mocambo-multiarch-<versão>` — o conteúdo de `dist/packages/`;
  - `mocambo-apk-<versão>` — o `site/mocambo.apk` com a versão canônica
    verificada (gate do gost#87) e assinatura descartável de debug;
    a assinatura de release é aplicada na delivery (ver abaixo);
  - `mocambo-site-<versão>` — o conteúdo de `site/` (bundle do site,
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

O workflow constrói e nomeia os artefatos; a **entrega** deles a partir
do GitHub depende de peças da frente de CI externa, registradas aqui
pra não serem improvisadas:

1. **Job `notify`** — a última fase da CI avisa o Gossnab uma única vez
   por (repo, SHA) com o manifesto de artefatos (receptor pronto:
   gossnab#111, contrato em `docs/api-and-contracts.md` §4.2.1 do
   gossnab). O **molde** canônico do job é o **gossnab#112, ainda
   aberto**: sem molde, este workflow não tem job de notify — nenhum
   webhook improvisado no lugar.
2. **Segredo de notificação** — o workflow assina o notify com
   `GOSSNAB_GITHUB_WEBHOOK_SECRET`, que precisa estar cadastrado nos
   Actions secrets do espelho. A provisão é fatia separada (dependência
   nomeada no gossnab#111).
3. **Fonte de busca da entrega** — hoje o `kn delivery` resolve os
   artefatos por (app, versão) a partir dos pacotes genéricos da
   Gambi. Onde o Kombinat busca os artefatos construídos no GitHub (o
   `location` de cada artefato do manifesto do gossnab#111) é contrato
   da frente de CI externa, ainda não estabelecido. Vale também pro
   destino da imagem de contêiner do `build-container`.

Enquanto essas peças não pousam, a prova deste desenho é o workflow:
run verde no GitHub produzindo os artefatos nomeados pela canônica.
Entrega a partir dos builds do GitHub **não** está fechada — quem
afirmar o contrário está lendo verde no meio da cadeia.

## Contratos em teste

- `tests/github_workflow_test.rs` — trava este desenho: workflow único
  no GitHub, `.forgejo/workflows` ausente, jobs e guardas, artefatos
  nomeados pela canônica, gate do gost#87, nenhuma publicação nem
  segredo de casa no workflow, armadilhas acima.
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
  decisão do gossnab#111: a CI não publica; quem despacha a entrega é
  o Gossnab). O script `scripts/notify-banca.sh` permanece no repo
  como ferramenta manual da Banca.
