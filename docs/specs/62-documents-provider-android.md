# Spec: DocumentsProvider Android — Mocambo no app de arquivos e no seletor padrão (SAF)

- Ticket: [lumen/mocambo#62](https://gambi.2lp.in/lumen/mocambo/issues/62)
- Origem: ADR-006 decisão 5; consome sync seletivo (#59), conflito
  no servidor (#60) e tombstone (#67). Marco depois do sync seletivo.
- Status: implementado em código, **não compilado nem testado em
  aparelho** — ambiente da Blau sem SDK Android, Java ou Flutter.
  A CI da Gambi compila o APK e é a primeira verificação real.
- Data: 2026-12-13

## Contexto (Natasha)

No Android, os arquivos online têm que aparecer no app de arquivos
e no seletor padrão de qualquer aplicativo (abrir/salvar/anexar),
como o Google Drive. O provedor é API nativa: vive em Kotlin na
camada Android do app Flutter (`mobile/`), ao lado do `MainActivity`
existente, sem dependência nova.

Armadilha central: o seletor de arquivos acorda o provedor **sem**
abrir o app — não há engine Flutter rodando. Por isso o provedor
fala HTTP direto com o servidor e lê a mesma configuração que o app
já persiste (`config.json` com `serverUrl`/`username`/`password`,
nos mesmos caminhos que `AppConfig.defaultConfigFile` procura).
O canal de plataforma serve para o Flutter avisar mudança
(`notifyChanged`), não como caminho obrigatório de dados.

## Contrato

### Provedor (`MocamboDocumentsProvider.kt`)

- Autoridade `in.twolp.mocambo.documents`, declarada no
  `AndroidManifest.xml` com `MANAGE_DOCUMENTS`, `exported`,
  `grantUriPermissions` e intent `DOCUMENTS_PROVIDER`.
- `documentId` é o caminho relativo à raiz da usuária
  (`Drive/Base/nota.md`); a raiz usa o sentinela `mocambo-root`.
  `device_id` do manifesto/pastadas fixadas é `app` (o mesmo
  padrão já usado pelo cliente Dart), porque app e provedor são o
  mesmo dispositivo.
- Raiz única "Mocambo" com `FLAG_SUPPORTS_CREATE` e
  `FLAG_SUPPORTS_IS_CHILD`; `queryDocument`/`queryChildDocuments`
  a partir do manifesto (`GET /api/sync/manifest?device_id=app`,
  TTL de 30 s, snapshot persistido em
  `filesDir/mocambo-documents/manifest.json` para abrir offline).
- Pasta fixada: cache integral em
  `filesDir/mocambo-documents/files/<path>` — refresh baixa o que
  falta ou divergiu (conferência por SHA-256), leitura offline sai
  do cache. Resto sob demanda: baixa na abertura
  (`GET /dav/<path>`) e fica em cache. Sem rede e sem cache:
  `FileNotFoundException` com mensagem clara, nunca conteúdo
  inventado.
- Tombstones do manifesto apagam cache e são confirmados
  (`POST /api/sync/tombstones/ack`) — anti-ressurreição (#67)
  também no seletor.
- Escrita (`openDocument` modo `w`/`wt`/`wa`/`rw`): grava no cache
  e, ao fechar, sobe por `PUT /api/sync/files/<path>` com
  `x-mocambo-base-sha256`/`declared-mtime`/`device-id` (adjudicação
  do #60; perdedora fica só no servidor). Fechamento via
  `ProxyFileDescriptorCallback` (API 26+); abaixo disso, e como
  rede de segurança em qualquer versão, o refresh detecta cache
  divergente do manifesto e sobe. Sem rede: fica pendente no cache
  e sobe no próximo refresh.
- `createDocument`: arquivo nasce vazio no cache e sobe; pasta
  (`vnd.android.document/directory`) é local até o primeiro arquivo
  dentro dela subir (pasta no servidor é implícita). Nome repetido
  ganha sufixo ` (1)`, ` (2)`… como manda o SAF.
- `deleteDocument`: apagar é apagar em todos os dispositivos
  (`DELETE /api/sync/files/<path>?confirm=all`, tombstone #67) —
  o seletor mostra o depósito, não uma cópia. Pasta local vazia
  apaga local; pasta com conteúdo não apaga pelo provedor.
- `renameDocument`: arquivo renomeia subindo no caminho novo e
  apagando o antigo com tombstone; pasta não renomeia nesta fatia
  (`UnsupportedOperationException` declarado).
- Autenticação espelha o `ApiClient` Dart: usuário+senha viram
  Basic, só senha vira Bearer (token de serviço). Sem inventar
  esquema novo.
- Depois de qualquer mudança, `notifyChange` nas URIs de filhos e
  de raízes para o app de arquivos reler.

### Ponte Flutter

- `mobile/lib/services/documents_provider.dart`: monta o payload
  da configuração e chama o canal `in.twolp.mocambo/documents`
  (`notifyChanged`) ao carregar/salvar configuração no `main.dart`;
  `MainActivity` traduz para `notifyChange` das raízes. Fora do
  Android ou sem plugin, é no-op silencioso.

## Fora desta fatia (declarado)

- Compilação e comportamento em aparelho: sem SDK aqui. A CI
  compila o APK; seletor real, permissão e arquivo grande são
  teste da Lumen no celular.
- Leitura parcial por Range de arquivo grande: baixa integral na
  abertura. `openDocument` com sinal de cancelamento é aceito e
  ignorado nesta fatia.
- UI de fixar pastas no app (fiação do #59): o provedor já respeita
  o que estiver fixado para `device_id=app`.
- Busca no seletor (`querySearchDocuments`) e recentes: depois.

## Critérios de aceite (DD-TDD)

- Contrato no repositório (teste Rust): manifesto declara o
  provedor com autoridade/permissão/intent; Kotlin implementa
  raízes, filhos, abertura, criação, exclusão, renomeação e
  `isChildDocument`; usa as rotas reais de manifesto/download/
  upload/delete/ack e o `device_id=app`.
- Ponte Dart: payload da configuração (URL sem barra final, modo
  de autenticação) testado em `mobile/test/`.
- CI verde compilando o APK é a verificação de compilação do
  Kotlin; aparelho é verificação da Lumen, declarada no laudo.
