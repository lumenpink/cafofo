# Spec: favorito mantém arquivo no dispositivo indefinidamente

- Ticket: [lumen/mocambo#66](https://gambi.2lp.in/lumen/mocambo/issues/66)
- Origem: ADR-007 decisão 3; constrói sobre a remoção automática
  do #65 (guardas e motivos) e o sync seletivo do #59.
- Status: implementado
- Data: 2026-12-13

## Contexto (Natasha)

Tem arquivo que precisa estar sempre à mão, sem depender de rede
nem de prazo. Favorito é essa marca: enquanto estiver favoritado,
a remoção automática não toca, tenha a idade que tiver. Desfavoritar
devolve o arquivo ao regime normal (prazo + verificação do #65).

## Contrato

### Estado sincronizado (servidor é a fonte da verdade)

- Favorito é da usuária, não do dispositivo: favoritar no celular
  vale no tablet e na web. Tabela
  `favorites(user_id, path, created_at)`, PK `(user_id, path)`;
  `path` relativo à raiz da usuária, normalizado como no #59
  (`..` é `400`).
- `GET /api/sync/favorites` → `{favorites: [path...]}`.
- `PUT /api/sync/favorites` `{path}` → favorita (idempotente).
- `DELETE /api/sync/favorites?path=Y` → desfavorita (idempotente;
  não apaga arquivo nenhum, só tira a marca).
- Escrita exige `ensure_write_allowed`, como as outras rotas.
- Manifesto de sync: cada arquivo ganha `favorite: bool` e o topo
  traz `favorites: [...]` — um manifesto só reconcilia pasta
  fixada, prazo e favorito.
- Favoritar caminho que ainda não existe no servidor é permitido:
  a marca é sobre o caminho, e o arquivo pode nascer offline e
  subir depois já protegido.

### Guarda na remoção automática (#65)

- `KeepReason::Favorite` no motor puro (`src/offload.rs`), primeira
  guarda: favorito vencido e confirmado no servidor **não** remove,
  motivo `favorite`. Espelho Dart: `KeepReason.favorite`,
  `MediaItem.favorite`, guarda equivalente no `OffloadManager`.

### App e web

- App: estrela na galeria favorita/desfavorita (estado local
  imediato + `PUT/DELETE` via `ApiClient.setFavorite`;
  `ApiClient.getFavorites` para reconciliar).
- Web: `GET /api/files` passa a trazer `favorite` por item e o card
  ganha estrela que alterna via mesma API, sem abrir o arquivo.

## Fora desta fatia (declarado)

- Favorito em pasta compartilhada (`Compartilhados/`): marca é do
  espaço da usuária; compartilhado pede desenho de ACL próprio.
- Apagar em todos (#67) apaga favorito também — é ação explícita
  dela, favorito protege de remoção automática, não dela mesma.

## Critérios de aceite (DD-TDD)

- Favoritar/listar/desfavoritar via API, idempotente, isolado por
  usuária; caminho com `..` é `400`.
- Manifesto marca `favorite` só no caminho favoritado.
- Motor: favorito vencido+confirmado mantém com motivo `favorite`;
  desfavoritado volta a remover nas condições do #65.
- `GET /api/files` expõe `favorite`; estrela na web e no app.
- `cargo test`, `fmt --check`, `clippy -D warnings` limpos. Flutter
  sem SDK no ambiente: declarado no laudo.
