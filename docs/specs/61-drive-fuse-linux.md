# Spec: drive montado no Linux via FUSE — cache integral por pasta fixada, resto sob demanda

- Ticket: [lumen/mocambo#61](https://gambi.2lp.in/lumen/mocambo/issues/61)
- Origem: ADR-006 decisão 5 (drive montado nas três plataformas);
  consome o sync seletivo do #59 (pastas fixadas, manifesto, fila
  offline), o conflito no servidor do #60 e o tombstone do #67.
- Status: implementado (núcleo + binário FUSE; montagem real não
  verificada no ambiente da Blau — sem `/dev/fuse` nem `fusermount`)
- Data: 2026-12-13

## Contexto (Natasha)

A pasta online é o diferencial: qualquer programa abre caminho de
arquivo, o Mandu nem precisa saber que é Mocambo. Pasta fixada tem
cópia integral local (offline por dias é o caminho normal); o resto
aparece na árvore completa e baixa sob demanda. Nenhum app ganha
amarra: o drive é um binário cliente comum, o servidor não muda.

## Contrato

### Núcleo reutilizável (`src/drive.rs`, sempre compilado)

Sem dependência de FUSE: é o motor que o binário monta e que os
testes exercitam sem montar nada. Reutilizável por qualquer cliente
desktop futuro, sem obrigação para app nenhum.

- `Remote` (trait): `manifest(device_id)`, `download(path)`,
  `upload(path, bytes, base_sha256, declared_mtime, device_id)`,
  `delete_everywhere(path, device_id)`, `ack_tombstones(...)`.
  `HttpRemote` implementa sobre as rotas reais existentes:
  `GET /api/sync/manifest`, `GET /dav/<path>` (download),
  `PUT /api/sync/files/<path>` com `x-mocambo-base-sha256` /
  `x-mocambo-declared-mtime` / `x-mocambo-device-id` (adjudicação do
  #60), `DELETE /api/sync/files/<path>` (tombstone do #67),
  `POST /api/sync/tombstones/ack`. Autenticação: token de serviço
  `rw` em `Authorization: Bearer` (#49/#51) — criar com
  `mocambo create-service-token --user <usuária> --scope rw`.
- `DriveCore<R: Remote>`: árvore a partir do manifesto (pastas são
  implícitas nos caminhos + pastas fixadas + pastas locais criadas),
  cache em disco (`<cache>/files/<path>`, `queue.json`,
  `snapshot.json` com último manifesto e pastas locais).
  - `refresh`: busca manifesto (com TTL; `force` ignora), aplica
    tombstones (apaga cache e pendência — anti-ressurreição #67, com
    ack), baixa integral o que é de pasta fixada e está ausente ou
    divergente no cache (sem pendência local por cima), e tenta
    esvaziar a fila offline. Sem rede: mantém o snapshot e segue —
    offline é caminho normal, não erro.
  - Leitura sob demanda: arquivo não fixado baixa na primeira
    leitura e fica em cache. Sem rede e sem cache: erro
    `NotCached` (no FUSE, `EIO`) — nunca inventa conteúdo.
  - Escrita: sempre no cache local + `OfflineQueue` do #59
    (coalescência e `base_sha256` originais preservados). Flush
    tenta subir já; sem rede, fica na fila persistente e sobe no
    próximo refresh. Conflito (`lost`): a versão vencedora do
    servidor volta para o cache e a perdedora fica só no servidor
    (#60) — nada de arquivo de conflito na montagem. `tombstoned`:
    cache e pendência somem (#67).
  - `unlink`: apagar na montagem é apagar em todos os dispositivos
    (tombstone #67), porque a montagem é o depósito, não uma cópia.
    Arquivo que nasceu offline e nunca subiu: criar+apagar cancela
    na fila, sem tocar o servidor.
  - `rename` (arquivo ou pasta): move cache e snapshot, enfileira
    upsert no destino + delete na origem e tenta flush. Não usa
    `MOVE` WebDAV porque o rename precisa valer offline e passar
    pela mesma regra de conflito.
  - `mkdir`: pasta local persistida no snapshot; ela "existe" no
    servidor quando o primeiro arquivo dentro dela sobe (pastas no
    servidor são implícitas). `rmdir`: só pasta local vazia; pasta
    implícita do servidor não é removível vazia (`EPERM`) porque
    não há entidade pasta para apagar — ela some quando o último
    arquivo sai.
  - `truncate`/escrita parcial: sobre o arquivo em cache (baixa
    antes se preciso), depois enfileira como edição comum.

### Binário FUSE (`mocambo-fuse`, feature `fuse`)

- `cargo build --features fuse --bin mocambo-fuse` (crate `fuser`,
  protocolo FUSE em Rust puro; em tempo de execução precisa de
  `fusermount3` do sistema). Feature desligada por padrão: servidor,
  Docker e build Windows do CI não mudam.
- Uso: `MOCAMBO_TOKEN=<token rw> mocambo-fuse --server
  https://mocambo.exemplo --mountpoint ~/Mocambo --cache-dir
  ~/.cache/mocambo-drive --device-id notebook`. Token só por
  ambiente, nunca por argumento (visível em `ps`).
- Operações: `lookup/getattr/readdir/open/read/write/create/mkdir/
  unlink/rmdir/rename/setattr(truncate)/flush/fsync/release`.
  `flush/fsync/release` tentam esvaziar a fila. Lock (`flock`) não
  é suportado nesta fatia (`ENOSYS`): quem precisa de lock de
  arquivo usa pasta fixada fora da montagem — declarado, não fingido.
- Inodes estáveis por caminho enquanto o processo vive; dono é a
  usuária do processo, permissões `0644`/`0755`.

## Fora desta fatia (declarado)

- Montagem real verificada: o ambiente da Blau não tem `/dev/fuse`
  nem `fusermount`; o núcleo e o cliente HTTP são testados contra
  servidor real em teste, a montagem é teste da Lumen no notebook.
- Leitura parcial por Range de arquivo grande sob demanda: baixa
  integral na primeira leitura (cache depois). Otimização futura.
- Invalidação push (SSE/WS): refresh por TTL na navegação.
- Windows (#63) e Android (#62): tickets próprios.

## Critérios de aceite (DD-TDD)

- Árvore do manifesto: pastas implícitas, fixadas e locais; stat e
  listagem sem baixar sob-demanda.
- Refresh baixa integral só pasta fixada; sob demanda só na leitura;
  offline sem cache → `NotCached`; offline com cache/fixada lê e
  escreve, fila persiste e sobe quando a rede volta.
- Escrita/rename/unlink/mkdir/truncate com fila e flush; conflito
  `lost` traz a vencedora; tombstone apaga cache e pendência.
- Cliente HTTP contra o servidor real (manifesto, download, upload
  adjudicado, delete com tombstone).
- `cargo test`, `fmt --check`, `clippy -D warnings` limpos, com e
  sem a feature `fuse`.
