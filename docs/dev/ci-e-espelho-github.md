# CI e espelho no GitHub

Contrato permanente de como a CI do mocambo se divide entre as duas forjas.
Parte da migração de CI externa (onda 2, ticket #92), no desenho fechado
da fábrica: checks fora de casa, publicação em casa.

## Canônica

A forja canônica é a Gambi (`gambi.2lp.in/lumen/mocambo`): tickets, PRs,
ciclo cccp e releases nascem e fecham lá. O GitHub
(`github.com/lumenpink/mocambo`) é espelho público (vitrine) e runner
externo de checks, alimentado por push mirror da Gambi (conferido
sincronizado na main `dc94a00` em 2026-12-16).

Issues e PRs vivem na Gambi; merge é ato exclusivo da forja.

## Workflows

- `.forgejo/workflows/ci.yml` — workflow canônico da Gambi, com quatro jobs:
  - `test` — checks: checkout, configuração do registro Cargo da Gambi,
    `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
    `cargo test --all-targets` e a auditoria `cccp check --strict || true`,
    no contêiner hermético `gost-ci-cross`.
  - `deploy-banca` — build multiarch e publicação dos artefatos na Banca e
    nos pacotes genéricos da forja, com credenciais internas da fábrica.
  - `deploy-apk` — build do APK Android na imagem hermética
    `gost-ci-flutter` e publicação na Pratilera, com credencial interna.
  - `build-and-deploy-docker` — build e push da imagem de contêiner do
    mocambo pro registro da Gambi (CD do obizero), com credencial interna.
  Os três últimos são publicação/CD e continuam exclusivos deste arquivo.
- `.github/workflows/ci.yml` — espelho de checks pro GitHub Actions.
  Contém **somente** os passos de verificação do job `test` canônico, na
  mesma ordem e com os mesmos comandos, rodando no contêiner
  `ghcr.io/lumenpink/gost-ci-cross:latest` (a mesma imagem hermética,
  publicada no GHCR pela família gost-ci), sem segredos e sem nenhum
  passo de publicação ou deploy. O job tem a guarda
  `if: github.server_url == 'https://github.com'`: se a Forgejo ler este
  arquivo pelo fallback, o job é pulado sem custo. Logo após o checkout,
  o passo `git config --global --add safe.directory "$GITHUB_WORKSPACE"`
  registra o workspace pro git do contêiner (sem isso ele recusa o
  diretório por *dubious ownership*).

As imagens herméticas dos dois workflows passam a ser lidas do GHCR
(`ghcr.io/lumenpink/gost-ci-cross:latest` e
`ghcr.io/lumenpink/gost-ci-flutter:latest`, mesma tag `latest`): o host
muda, a imagem é a mesma, e a publicação continua em casa.

O Actions do espelho precisa estar habilitado no GitHub (repo criado por
push mirror nasce com Actions desabilitado; habilitado via API em
2026-12-16, na abertura do ticket #92).

## Dependências e segredos

O mocambo não tem dependências do registro interno da Gambi (o
`Cargo.lock` resolve tudo do crates.io público). O passo de configuração
do registro entra no espelho só por paridade com o canônico, e ele é
anônimo: o registro da Gambi é `auth-required: false` pra download, e
token é só publish/push, que o espelho não faz. No espelho, o passo grava
a config nos dois lugares — `$HOME/.cargo` e `$CARGO_HOME` — porque em
job de contêiner o GitHub força `HOME=/github/home` enquanto a imagem
gost-ci fixa `CARGO_HOME=/root/.cargo` (armadilha provada no quati#26):
gravar num lugar só faz o cargo não enxergar o índice do registro.
Nenhum segredo mora no workflow do espelho.

## Regra de sincronia

Quem muda os passos de verificação do job `test` muda os dois arquivos
no mesmo ciclo, mantendo comandos e ordem idênticos. Os jobs de
publicação e CD (`deploy-banca`, `deploy-apk`, `build-and-deploy-docker`)
existem só no workflow canônico. O teste de contrato
`tests/github_workflow_test.rs` trava essa equivalência.
