# Spec: apagar em todos os dispositivos (tombstone)

- Ticket: [lumen/mocambo#67](https://gambi.2lp.in/lumen/mocambo/issues/67)
- Origem: ADR-007 decisão 4 e consequência (tombstone até
  confirmação ou retenção, senão offline ressuscita). Constrói
  sobre #59 (manifesto/fila), #60 (motor de upload), #65/#66.
- Status: implementado
- Data: 2026-12-13

## Contexto (Natasha)

Remover do dispositivo (#65) mantém no servidor. Apagar em todos é
outra ação, explícita e sem volta: sai do servidor e de todos os
dispositivos sincronizados. O risco é o dispositivo offline: ele
volta dias depois com a cópia local e, sem tombstone, o sync
ressuscita o arquivo que ela apagou.

## Contrato

### Ação explícita com confirmação de escopo

- `DELETE /api/sync/files/{path}?confirm=all&device_id=X`
  (mesma rota do upload de sync do #60, verbo DELETE).
- Sem `confirm=all`: `400` explicando o escopo — nada é apagado
  por engano nem por cliente que não entendeu a ação.
- Efeito: apaga o arquivo físico e o registro (índices FTS/vec via
  `remove_path_or_prefix`, shares afetados revogados local+Fuxico
  como no WebDAV), tira a marca de favorito (#66: favorito protege
  de remoção automática, não dela mesma) e grava o tombstone.
  Resposta declara `scope: "server_and_all_devices"` e
  `tombstone_expires_at`.
- Só arquivo (não pasta) nesta fatia; pasta é `400`.
- App e web: botão de apagar com diálogo de confirmação dizendo o
  escopo e a diferença para remover só do dispositivo.

### Tombstone e propagação

- Tabelas `tombstones(user_id, path, sha256, deleted_at,
  expires_at, device_id)` e `tombstone_acks(user_id, path,
  device_id, acked_at)`.
- Retenção de 180 dias (`TOMBSTONE_RETENTION_DAYS`). Confirmações
  **não encurtam** a retenção: dispositivo que o servidor nunca viu
  (nunca fixou pasta nem configurou prazo) pode voltar a qualquer
  momento dentro do prazo, e é o tombstone que impede a
  ressurreição. Ack serve para o dispositivo parar de receber o
  tombstone como pendente. Expirado, o tombstone é expurgado
  (preguiçosamente, na leitura) e o caminho pode nascer de novo.
- `GET /api/sync/tombstones?device_id=X` → pendentes para aquele
  dispositivo (não expirados, ainda não confirmados por ele).
- `POST /api/sync/tombstones/ack` `{device_id, paths}` → confirma
  que o dispositivo apagou localmente.
- Manifesto de sync traz `tombstones` pendentes do dispositivo:
  reconciliar é baixar fixadas, respeitar favorito/prazo e apagar
  local o que tem tombstone.
- Motor puro (#59): `plan_sync` ganha os tombstones e emite
  `DeleteLocal`; pendência de upload em caminho com tombstone não
  vira `Upload` (vira `DeleteLocal`). Espelho Dart em
  `selective_sync.dart`.

### Anti-ressurreição (um motor só)

- Upload de sync (`PUT /api/sync/files/{path}` e WebDAV com base,
  #60) em caminho com tombstone: se o horário de edição declarado
  é anterior ou igual à exclusão — ou nem foi declarado — responde
  `410 {outcome: "tombstoned"}` e **não recria**. Declarado
  posterior à exclusão é recriação intencional: limpa o tombstone
  e aceita pelo motor normal.
- WebDAV genérico `PUT /dav/{path}` (o upload de mídia do app é
  esse caminho) em caminho com tombstone: `410`, salvo declarado
  posterior à exclusão no cabeçalho. Cliente genérico que queira
  recriar o mesmo nome espera a retenção ou renomeia — declarado.
- Dedup (`POST /api/files/dedup`) para caminho com tombstone:
  `410`, não religa o arquivo apagado.

## Fora desta fatia (declarado)

- Apagar pasta inteira em todos; lixeira/restauração do apagado
  (tombstone guarda caminho/hash/horários, não o conteúdo).
- Compartilhados (`Compartilhados/`): fora, como no #60/#66.

## Critérios de aceite (DD-TDD)

- Sem `confirm=all` não apaga; com, some físico+registro+favorito
  e nasce tombstone com retenção.
- Dispositivo offline volta: tombstone pendente para ele, ack tira
  da lista dele sem tirar da dos outros; upload antigo (declarado
  anterior) é `410` e não ressuscita; recriação declarada posterior
  aceita e limpa o tombstone; WebDAV genérico e dedup idem `410`.
- `plan_sync`: tombstone com cópia local → `DeleteLocal`, sem
  `Upload` ressuscitando.
- `cargo test`, `fmt --check`, `clippy -D warnings` limpos. Flutter
  sem SDK no ambiente: declarado no laudo.
