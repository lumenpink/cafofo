# Spec: conflito no servidor — mais recente manda + tela web de conflitos

- Ticket: [lumen/mocambo#60](https://gambi.2lp.in/lumen/mocambo/issues/60)
- Origem: ADR-006 decisão 4; refina mandu#56 (cópia de conflito mora
  no servidor, não ao lado do arquivo no dispositivo).
- Status: implementado
- Data: 2026-12-13

## Contexto (Natasha)

Syncthing espalha `.sync-conflict` nos dispositivos e não tem tela
para resolver. Aqui: em conflito vence o **horário de edição
declarado** mais recente; o servidor guarda edição declarada **e**
chegada dos dois lados (relógio de dispositivo offline pode mentir,
a história fica auditável); a cópia perdedora fica **só no servidor**,
fora da árvore da usuária — nenhum arquivo de conflito chega a
dispositivo nenhum.

## Contrato

### Upload com adjudicação (um motor só)

`PUT /api/sync/files/{path}` com corpo = conteúdo e cabeçalhos:

- `x-mocambo-declared-mtime`: ms desde epoch, horário de edição
  declarado pelo dispositivo (ausente = chegada).
- `x-mocambo-base-sha256`: hash que o servidor tinha quando a edição
  começou (a `base_sha256` da fila offline do #59). Ausente/vazio =
  arquivo novo.
- `x-mocambo-device-id`: opcional, para auditoria.

O mesmo motor vale no acesso direto: `PUT /dav/{path}` **com**
`x-mocambo-base-sha256` é adjudicado igual (fora de
`Compartilhados/`); sem o cabeçalho, WebDAV genérico segue como
sempre (tatupeba e afins sem amarra).

Regra:

1. Sem arquivo atual, conteúdo idêntico, ou base = hash atual:
   aceita. Grava `declared_mtime` e `arrived_at` em `files`
   (colunas novas; `mtime` passa a ser o declarado).
2. Base divergente = conflito. Compara declarado do que chega com o
   declarado do atual:
   - Chegou mais recente: vence, vira o arquivo; o atual vira cópia
     perdedora no servidor. `200 {outcome:"won", conflict_id}`.
   - Chegou mais antigo ou igual: perde; o atual fica; o que chegou
     vira cópia perdedora. `409 {outcome:"lost", conflict_id}` —
     cliente limpa a fila, não tenta de novo.
3. Cópia perdedora em `storage/.conflicts/{user}/{id}.bin`, fora da
   árvore sincronizável, com linha em `conflicts` (caminho, hashes,
   declarados e chegadas dos dois lados, dispositivo, status).

### API de conflitos

- `GET /api/sync/conflicts` → lista da usuária (pendentes primeiro).
- `GET /api/sync/conflicts/{id}/loser` → baixa a perdedora
  (attachment). De outra usuária: `404`, sem vazar existência.
- `POST /api/sync/conflicts/{id}/restore` → perdedora volta a ser o
  arquivo. A vencedora atual não some: vira nova cópia perdedora
  pendente (restaurar também é reversível).
- `POST /api/sync/conflicts/{id}/discard` → apaga a cópia perdedora,
  status `discarded`.

### Tela web

`GET /conflitos` (alias `/conflicts`): o que colidiu, qual venceu e
por quê (declarados e chegadas dos dois lados), baixar perdedora,
restaurar, descartar. Link no cabeçalho da UI principal.

## Fora desta fatia (declarado)

- Conflito em pasta compartilhada (`Compartilhados/`): upload com
  base lá continua WebDAV comum; adjudicar compartilhado pede desenho
  de ACL próprio.
- Exclusão x edição (delete offline contra edição no servidor):
  delete da fila ainda não passa por adjudicação.
- Retenção/limpeza automática de perdedoras descartadas/restauradas.

## Critérios de aceite (DD-TDD)

- Upload novo e com base certa aceita, guardando declarado e chegada.
- Conflito com declarado mais recente: vence, perdedora baixável,
  nada de arquivo de conflito na árvore da usuária.
- Conflito com declarado mais antigo: `409 lost`, atual intacto.
- Restaurar troca e preserva a vencedora como nova perdedora;
  descartar apaga a cópia; lista e tela mostram o conflito.
- `PUT /dav/...` com base divergente adjudica pela mesma regra.
- `cargo test`, `fmt --check`, `clippy -D warnings` limpos.
