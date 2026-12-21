# Sincronização do app Android: fila de envio pra Timeline

Documento permanente do contrato de sincronização do app
(`mobile/`). Nasceu do bug #97: a fila de envio andava na tela e
**nada pousava no servidor**, sem erro visível em lugar nenhum.
Vale pro cliente Dart (`services/webdav_sync.dart`,
`services/media_scanner.dart`, `main.dart`).

## O caminho de upload

Destino de cada item: `/dav/Timeline/{ano}/{mês}/{arquivo}`, com
ano/mês tirados da data do item.

1. **Coleções antes do PUT.** WebDAV não cria diretórios-pai:
   PUT pra coleção inexistente responde `409 Conflict` (RFC 4918).
   O servidor só garante `Drive/` e `Timeline/` no espaço da
   usuária (`ensure_user_dirs`); ano e mês nascem do cliente.
   Antes do primeiro PUT pra uma pasta, o cliente garante a cadeia
   com `MKCOL` (`201` criou, `405` já existia — os dois valem).
   Sem isso, num espaço novo, **todo** upload falha com 409.
   Foi a causa-raiz 1 do #97, provada contra o servidor real:
   sem MKCOL, 409 e disco vazio; com MKCOL, 201 e arquivo listado.
2. **Pré-checagem por hash.** Antes de enviar bytes,
   `HEAD /api/files/check/{sha256}`. Se o conteúdo já existe no
   servidor, o cliente vincula o caminho via
   `POST /api/files/dedup` e marca o item sincronizado, sem
   reenviar o arquivo.
3. **Erro é nomeado e fica no item.** Nada de falha engolida:
   cada tentativa termina em sincronizado ou em falha com motivo
   registrado no item (ex.: `ERR_DAV_PUT_409`,
   `ERR_DAV_MKCOL_500`, `ERR_REDE: <detalhe>`,
   `ERR_ARQUIVO_SUMIU`). A interface mostra o motivo; contador
   solto sem causa é reprovação.
4. **Timeout em toda chamada.** Nenhuma requisição do caminho de
   sync roda sem prazo (padrão: 30 s). Requisição travada vira
   falha nomeada e a fila anda; "Enviando item N" eterno é o
   sintoma 5 do #97 e não pode voltar.

## A fila é persistente e retomável

- A fila (itens, status e erro de cada um) persiste em
  `sync_queue.json`, ao lado do `config.json`, salva a cada
  mudança de status.
- Reiniciar o app — inclusive depois de o Android matar o
  processo — retoma a fila persistida de onde ela estava.
- A varredura nova entra por **merge pelo hash**: item já
  conhecido mantém o status persistido (sincronizado não volta
  pra pendente por re-varredura); item novo entra como pendente.

## Varredura fora da thread principal

- Varredura de diretórios e cálculo de hash rodam em isolate
  separado. A thread de UI não faz trabalho pesado de varredura
  nem de sync (sintoma do ANR do #97).
- O hash é calculado por **stream** (`sha256` sobre
  `File.openRead()`), sem carregar o arquivo inteiro em memória:
  vídeo de gigabytes não pode custar gigabytes de RAM nem
  segundos de UI travada.

## Estados reais na tela

A galeria distingue, sem exceção:

- **varrendo**: indicador e texto de varredura em andamento;
- **fila viva**: pendentes/enviando com progresso, e falhas com
  o motivo visível por item;
- **vazio de verdade**: só depois de a varredura terminar sem
  achar nada.

Mostrar "nenhuma mídia" durante a varredura é vazio falso —
foi o sintoma 1 do #97 ("lista em branco") e é defeito.

## Prova deste contrato

Teste unitário sozinho **não** prova este contrato (critério
fixado pela Lumen em 2026-12-21, lição do #62). A prova é o
harness ponta-a-ponta `scripts/e2e-sync-local.sh`:

1. sobe o servidor Mocambo real, local, com espaço vazio;
2. roda o teste de integração do app
   (`mobile/test/sync_e2e_test.dart`) com scanner, fila e sync
   reais falando HTTP com esse servidor;
3. confere os itens **no servidor**: listagem de
   `/api/files` e check por hash de cada arquivo enviado.

Só com os itens pousados e conferidos no servidor o conserto
está provado. O aceite em aparelho real (instalar o build novo
no tablet e sincronizar de verdade) continua sendo etapa da
usuária, declarada no laudo do ticket.
