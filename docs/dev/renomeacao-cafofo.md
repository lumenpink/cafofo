# Renomeação: Mocambo vira Cafofo

Registro permanente da decisão (ticket #132, 2026-12-23).

## Decisão

O serviço se chama **Cafofo** (ca-fo-fo) — gíria brasileira pro cantinho
aconchegante onde a gente mora. É o cafofo dos arquivos da casa.

Motivo da troca: "Mocambo" lembra "mucama" pra uma das moradoras da casa —
palavra da escravidão. O nome do serviço de arquivos da família não pode
soar assim pra quem mora nele.

## Escopo: troca tudo, sem dívidas históricas

Nas palavras da dona: "Troca tudo. Nome novo, app novo. Fail fast, sem
dívidas históricas." Concretamente:

- Repositório, crate, binário e imagem de contêiner: `cafofo`.
- App Android: pacote novo `in.twolp.cafofo` — app novo na Pratilera,
  reinstalação assumida; o identificador antigo não é carregado.
- Tokens de serviço: prefixo novo `cafo_svc_`; os tokens vivos são
  recunhados na virada. O servidor **não** aceita o prefixo antigo: padrão
  aposentado é erro (401), nunca caminho silencioso — fail-fast
  anti-legado (GOST §2.3), sem camada de compatibilidade.
- Domínios: `cafofo.lohn.in` (VPN) e `cafofo-server.2lp.in` (borda
  pública); os nomes antigos se aposentam na virada, sem redirect
  perpétuo.
- Marca: logo novo (a casinha de barro, `logo.png`, CC-BY-ND em
  `LICENSE-LOGO`). A versão simplificada gerada na mesma sessão não foi
  adotada; vale a detalhada.

## O que não muda

Arquivos, contas, base de dados e conteúdo: a casa é a mesma, só o nome
da porta muda. Documentos históricos deste repositório (specs e laudos de
tickets passados) conservam o nome da época — são registro, não dívida.
