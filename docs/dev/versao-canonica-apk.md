# Versão canônica do APK e dos pacotes (gost#87)

Documento permanente do contrato de versão dos artefatos distribuídos do
Mocambo. Nasceu da conformidade à regra de versão canônica (gost#87,
ticket #93). Vale para o APK Android (`in.twolp.mocambo`), para os
binários da CLI publicados na Banca e para os pacotes genéricos da forja.

## A regra

1. **Carimbo único.** Todo artefato distribuído carrega exatamente a
   versão canônica do commit de onde foi construído: o conteúdo do
   arquivo `VERSION` na raiz do repo naquele commit, que é a versão que
   o cccp calcula. Não existe segunda versão: nem a do pacote na forja,
   nem a do manifesto de canal da Banca, nem a embutida no APK divergem
   dela.
2. **versionCode derivado e monotônico.** No Android, o `versionCode`
   deriva do contador dev da versão canônica (`0.3.0-dev.107+...` →
   `versionCode = 107`). Sem contador dev (versão estável), o fallback é
   o número de commits do histórico (`git rev-list --count HEAD`), a
   mesma derivação que `scripts/package-apk.sh` já aplicava.
3. **Versão é identidade, não rótulo.** É proibido republicar conteúdo
   diferente sob a mesma versão. Mudou o conteúdo, muda a versão (o cccp
   a recalcula a cada commit).
4. **Fail-fast na borda.** A CI confere artefato × `VERSION` do commit e
   falha se divergir. Divergência é erro ruidoso, nunca aviso ignorável.

## O defeito que esta página corrige

Até o #93, os jobs `deploy-banca` e `deploy-apk` do workflow canônico
(`.forgejo/workflows/ci.yml`) derivavam, para refs que não são tag, uma
segunda versão:

```
NIGHTLY_VER="${RAW_VER}-dev.${DATE_TAG}.${COMMIT_HASH}"
```

e a usavam como versão do upload dos pacotes (`cccp package upload
--version`), do manifesto de canal da Banca e do upload do APK. O APK
publicado na Pratilera em 2026-12-14 exibia exatamente esse padrão:
`versionName = 0.3.0-dev.107+20261206.bb6dd59-dev.20261214.1df334a`,
que não é a versão canônica de commit nenhum. Nenhum passo da esteira
comparava o manifesto do APK gerado com o `VERSION` do commit.

## Árvore de decisões

- **Decisão: a versão de publicação é o `VERSION`, sempre.**
  - Nos dois jobs, o passo de metadados passa a emitir
    `version = RAW_VER` (conteúdo de `VERSION`) para qualquer ref. Tag
    de release não muda isso: em commit de tag, o `VERSION` já é a
    versão estável correspondente; `is_stable`/`channel` continuam
    derivados do ref, porque canal é classificação, não versão.
  - *Alternativa descartada:* manter a versão derivada só nos pacotes e
    carimbar o APK com a canônica. *Motivo:* cria duas identidades pro
    mesmo conteúdo e viola o ponto 3 da regra — o cliente da Banca e o
    da Pratilera passariam a enxergar versões diferentes do mesmo
    commit.
  - *Alternativa descartada:* embutir data/sha no `VERSION`. *Motivo:*
    o `VERSION` é calculado pelo cccp; editar ou derivar à mão quebra o
    ciclo e a unicidade canônica.

- **Decisão: a conferência lê o manifesto do APK gerado, não variáveis.**
  - Novo script `scripts/verify-apk-version.sh`: extrai `versionName` e
    `versionCode` do APK com `aapt dump badging` (ou `aapt2`), compara
    com o `VERSION` e com o contador dev derivado, e sai com erro
    (`ERR_APK_VERSION_MISMATCH` / `ERR_APK_VERSION_CODE_MISMATCH`) se
    divergir. Sem ferramenta de leitura disponível, falha com
    `ERR_APK_TOOL_MISSING` — nunca pula a conferência em silêncio.
  - O script roda em dois pontos: dentro de `scripts/package-apk.sh`,
    logo após a assinatura e o gate de certificado (só para build real),
    e como passo explícito do job `deploy-apk`, depois da validação de
    tamanho e antes do upload. No runner, onde não há `aapt` no host, o
    script usa a imagem hermética `gost-ci-flutter` via docker, o mesmo
    padrão do gate de certificado já existente.
  - *Alternativa descartada:* conferir o `pubspec.yaml` ou as variáveis
    do workflow. *Motivo:* o aceite é sobre o artefato que o cliente
    instala; só o manifesto binário do APK prova o carimbo real.

- **Decisão: o manifesto de contingência usa o mesmo versionCode.**
  - O fallback de `package-apk.sh` (APK stub gerado sem Flutter) tinha
    `android:versionCode="1"` fixo no manifesto. Passa a usar o contador
    derivado, para nenhum caminho de build produzir carimbo divergente.
    O stub continua barrado na CI pelo gate de tamanho, como antes.

## Critérios de aceite (ticket #93)

- [ ] APK publicado com `versionName` idêntico ao `VERSION` do commit e
      `versionCode` = contador dev dele.
- [ ] Vermelho provado: carimbo divergente falha no check (script e CI).
- [ ] Índice da Pratilera exibindo a versão canônica após a publicação.

## Testes de contrato

`tests/canonical_apk_version_test.rs` trava este contrato:

1. O workflow canônico não contém derivação de versão com sufixo
   (`NIGHTLY_VER`, `-dev.${DATE_TAG}`).
2. O job `deploy-apk` tem o passo de verificação chamando
   `scripts/verify-apk-version.sh` antes do upload do APK.
3. `scripts/package-apk.sh` invoca a verificação para build real.
4. Comportamento do script com `aapt` dublê: carimbo igual passa;
   `versionName` divergente falha; `versionCode` divergente falha.
