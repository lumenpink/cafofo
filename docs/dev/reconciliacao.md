# Reconciliação eventual disco → banco (#143)

## Problema

A indexação do Cafofo é por evento: o arquivo entra em `files` quando
sobe pelo WebDAV ou por pipeline. Arquivo presente no storage sem
registro no banco é invisível pra API, pro Drive, pra Timeline e pra
busca. Isso aparece em duas situações reais:

- **Cópia direta no disco** (`scp`/`rsync` de um backup pro storage);
- **Migração** (tulipa-infra#492): a instância nova sobe com banco novo
  sobre o acervo copiado do storage antigo — sem reconciliação, o
  acervo nasce órfão.

## Desenho

Um núcleo único (`src/reconcile.rs`) com duas entradas:

- `reconcile_path` — reconcilia um arquivo (usado pela varredura e
  testável isolado);
- `reconcile_scan` — varredura completa do storage em streaming
  (pilha de diretórios, `read_dir` nível a nível, progresso em log a
  cada lote), que ao final confere também o sentido inverso:
  registros do banco cujo arquivo sumiu do disco.

O registro do órfão passa pelo **mesmo caminho dos uploads**:
`record_file_with_metadata` seguido de `enqueue` no indexer (a ordem
importa — o worker de indexação exige o registro prévio em `files`).
No CLI avulso, sem servidor, o worker de indexação é levantado só pra
rodada, no mesmo molde.

### Superfícies

- **Comando manual (o desenho principal):**
  `cafofo reconcile [--dry-run|--apply]`. Sem flag, é dry-run: o modo
  aplicar é explícito. O relatório sai em JSON no stdout.
- **Varredura periódica (opção, desligada por padrão):**
  `CAFOFO_RECONCILE_INTERVAL_SECS` (0 ou ausente = desligada). Com a
  chave ligada, o servidor roda a mesma varredura em background —
  uma na partida e depois a cada intervalo. Não é uma segunda marcha:
  é o mesmo núcleo, agendado.

### Decisões de desenho

- **Watcher em tempo real: fora.** Escrita direta no disco é rara;
  vigia permanente (inotify/notify/polling) é complexidade sem uso
  correspondente. Se um dia virar rotina, entra como evolução separada
  sobre este mesmo núcleo. (Correção de rumo da Lumen, 25/12/2026,
  comentário 26519 do #143.)
- **Nada é apagado.** Registro sem arquivo é só reportado.
- **Par do Zotero incompleto não se resolve sozinho:** vai pro
  relatório, pra decisão humana.

## Os 12 casos de borda

1. **Pares do Zotero (`.zip`/`.prop`):** arquivo `.zip` ou `.prop`
   diretamente sob um diretório `zotero/` só registra com o par
   completo (mesmo radical, outra extensão) presente no disco. Par
   incompleto não registra — vai pro relatório.
2. **Arquivo em escrita:** só registra com tamanho e mtime iguais em
   duas leituras separadas pela janela de estabilidade da rodada;
   instável fica pra próxima rodada e consta no relatório.
3. **Tombstone × arquivo no disco:** quem vence é o estado atual —
   se tá no disco, fica. A reconciliação registra o arquivo e o
   tombstone é superado (removido). Um backup restaurado pode trazer
   o arquivo de volta de propósito; tombstone não veta recuperação.
   Vale só pra reconciliação: o anti-ressurreição de uploads
   WebDAV/sync (#67) não muda. (Correção da Lumen, 25/12/2026,
   comentário 26527 do #143.)
4. **Hash igual em outro caminho:** é o mesmo conteúdo — como no
   WebDAV ("hash igual faz link igual"). O novo caminho registra com
   o mesmo sha256 e a cópia física recém-chegada é substituída por
   hard link pro arquivo físico já registrado (sem duplicar bytes).
   Se o hard link falhar, mantém a cópia, registra mesmo assim e
   anota em `link_falhou`. (Correção da Lumen, comentário 26527.)
5. **Dono do órfão:** derivado de `users/<user_id>/…`. Fora de
   qualquer diretório de usuário (inclui `shared/`, cujo dono não se
   deriva do caminho — no WebDAV quem registra é quem fez upload) não
   registra — relatório.
6. **Registro sem arquivo:** reportado como ausente; a reconciliação
   nunca apaga registro.
7. **Temporários e ocultos:** `.partial`, `.tmp`, `.part` e dotfiles
   são ignorados.
8. **Symlink pra fora da raiz do storage:** ignorado e reportado
   (destino resolvido e conferido contra a raiz). Symlink interno
   também não é registrado pelo caminho do link.
9. **Idempotência:** segunda rodada sobre o mesmo estado = zero
   alterações.
10. **Dry-run:** lista o que faria, sem escrever nada.
11. **Acervo grande:** varredura em streaming, sem carregar a árvore
    em memória; progresso observável em log por lote; a conferência
    de registros ausentes pagina o banco.
12. **Concorrência com upload ao vivo:** o registro passa por
    `record_file_with_metadata` + `enqueue` do indexer, como nos
    uploads; a checagem de estabilidade evita registrar arquivo pela
    metade.

## Relatório

Estrutura serializável (`ReconcileReport`) com uma lista de caminhos
por categoria: `registrados`, `ja_registrados`,
`vinculados_mesmo_conteudo`, `link_falhou`,
`restaurados_sobre_tombstone`, `instaveis`,
`par_zotero_incompleto`, `sem_dono`, `registro_sem_arquivo`,
`ignorados`, `symlink_para_fora` e `erros`, além do total visitado
e da flag `dry_run`.

## Configuração

| Variável | Padrão | Efeito |
| --- | --- | --- |
| `CAFOFO_RECONCILE_INTERVAL_SECS` | `0` (desligado) | Intervalo da varredura periódica no servidor |
| `CAFOFO_RECONCILE_STABILITY_MS` | `1000` | Janela entre as duas leituras da checagem de estabilidade |

## Estado

Entregue no #143 (ciclo DD-TDD completo, laudo na ph9): núcleo,
CLI e opção periódica no ar, com os 12 casos cobertos em
`tests/reconciliacao_test.rs` (27 testes) e a rodada de mutação
da ph7 registrada no laudo do ticket. O aceite com o acervo real
(dry-run sobre cópia, Drive e Zotero lendo) acontece na virada
do tulipa-infra#492, que é quem usa o `--apply`.
