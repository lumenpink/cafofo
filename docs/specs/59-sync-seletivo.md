# Spec: sync seletivo — pastas fixadas integrais + fila offline, resto sob demanda

- Ticket: [lumen/mocambo#59](https://gambi.2lp.in/lumen/mocambo/issues/59)
- Origem: ADR-006 (ecossistema_arquivos_tulipa) decisões 1–3; ADR-007
  (pasta fixada não entra na remoção automática).
- Status: implementado (primeira fatia: servidor + biblioteca Rust + cliente Flutter)
- Data: 2026-12-13

## Contexto (Natasha)

O servidor Mocambo é a fonte da verdade. A Lumen escolhe, pasta por
pasta e por dispositivo, o que tem cópia integral local (base de
conhecimento: offline por dias é o caminho normal). O resto aparece na
árvore e baixa sob demanda. Nenhum app ganha amarra: Mocambo sem Mandu
continua depósito/drive (WebDAV intacto); o sync é capacidade extra.

## Contrato

### Servidor (metadados + API)

- Tabela `pinned_folders(user_id, device_id, path, created_at)`,
  PK `(user_id, device_id, path)`. `path` é relativo à raiz da
  usuária (`Drive/Base`), normalizado, sem `..`, sem barra inicial.
  Fixar é escolha dela: nenhuma pasta nasce fixada.
- `GET /api/sync/pinned?device_id=X` → `{device_id, pinned:[path...]}`.
- `PUT /api/sync/pinned` `{device_id, path}` → fixa (idempotente).
- `DELETE /api/sync/pinned?device_id=X&path=Y` → desafixa.
  Desafixar **não apaga** nada local nem no servidor; só muda o regime
  para sob demanda (a remoção automática da ADR-007 é outro ticket).
- `GET /api/sync/manifest?device_id=X` →
  `{device_id, pinned:[...], files:[{path, sha256, size, mtime, pinned}]}`.
  `path` relativo à raiz da usuária; `mtime` em ms (o `files.mtime`
  existente). É o manifesto que o cliente reconcilia: arquivo
  `pinned:true` tem que existir integral local; `pinned:false` é
  sob demanda.
- Autenticação/escopo: mesma identidade das outras rotas
  (`extract_identity`); escrita exige `ensure_write_allowed`
  (token de serviço read-only não fixa pasta).

### Cliente (biblioteca Rust reutilizável `src/sync.rs`)

Motor puro, sem rede, reutilizável por qualquer cliente (app, FUSE
futuro, Mandu se quiser — sem obrigação):

- `normalize_rel_path` / `is_pinned(path, pins)`: prefixo por
  componente (`Drive/Base2` não é fixada por `Drive/Base`).
- `OfflineQueue`: fila persistente (JSON em disco) de alterações
  pendentes `{op: upsert|delete, path, base_sha256, declared_mtime,
  queued_at}`. Sobrevive a reinício e a dias offline. Coalescência:
  alteração nova no mesmo caminho substitui a pendente preservando o
  `base_sha256` original; criar e apagar offline (sem base) cancela.
- `plan_sync(local, remote, pins, queue) -> Vec<SyncAction>`:
  `Download` (fixada ausente/divergente local, sem pendência),
  `Upload` (pendência upsert ou arquivo local novo em pasta fixada),
  `DeleteRemote` (pendência delete), `OnDemand` (não fixada: só
  árvore, não baixa), `Conflict` (pendência upsert cujo `base_sha256`
  não é mais o hash do servidor — resolução é o #60, aqui só detecta
  e não sobrescreve nada).

### Cliente Flutter (`mobile/lib/services/selective_sync.dart`)

Espelho mínimo do contrato: modelo de alteração pendente, fila
persistente em arquivo JSON, `isPinned`. A fiação na UI do app
(escolher pastas, baixar integrais) é fatia seguinte; o contrato e a
fila já ficam estáveis.

## Fora desta fatia (declarado)

- FUSE (Linux), DocumentsProvider (Android), Windows: marcos próprios
  da ADR-006 decisão 5, depois do sync seletivo.
- UI Flutter de fixar pastas e download integral em segundo plano.
- Resolução de conflito: ticket #60 (aqui só detecção no plano).

## Critérios de aceite (DD-TDD)

- Fixar/listar/desafixar por dispositivo via API, isolado por
  usuária e por dispositivo; caminho com `..` é `400`.
- Manifesto marca `pinned` só dentro da pasta fixada (prefixo por
  componente) e lista o resto como sob demanda.
- Fila offline: persiste e recarrega, coalesce, criar+apagar cancela.
- Plano: fixada ausente → `Download`; não fixada → `OnDemand`;
  pendência → `Upload`/`DeleteRemote`; base divergente → `Conflict`.
  Cenário offline longo: fila com alterações de dias atrás reconcilia
  no plano sem perda.
- `cargo test`, `fmt --check`, `clippy -D warnings` limpos.
