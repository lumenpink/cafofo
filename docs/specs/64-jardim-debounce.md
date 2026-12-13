# Especificação — Ticket #64: gatilho de jardim com debounce de 15 min (lado Mocambo)

- **Ticket**: [#64](https://gambi.2lp.in/lumen/mocambo/issues/64)
- **Data**: 2026-12-13
- **Contexto**: ADR-006 (servidor é a fonte da verdade). O montador hoje é o
  IndieInABox; a versão Rust desacoplada é o Trama (`lumen/trama`, ainda em
  spec base). **Este ticket entrega só o lado Mocambo**: o gatilho. Nenhum
  montador é implementado aqui; a integração (quem recebe e reconstrói)
  fica pendente e declarada no laudo.

## Decisão

Reusar o motor de pipelines existente (`pipelines.toml` + `pipeline_jobs`,
spec 48) com um modo novo, `debounce`, em vez de criar um subsistema
paralelo. A fila já tem `next_run_at`, retry com backoff e `max_attempts`;
o debounce é só agendar o job para `última alteração + debounce_secs` e
coalescer alterações novas no mesmo job pendente.

```toml
[[pipelines]]
id = "jardim"
folder = "Base"              # recursivo, relativo a users/<usuária>/
mode = "debounce"
debounce_secs = 900          # padrão: 900 (15 min)
endpoint = "http://trama:PORT/rebuild"   # webhook (opcional se houver command)
command = ["/usr/local/bin/rebuild-jardim"]  # argv, sem shell (opcional se houver endpoint)
auth_token_env = "JARDIM_TOKEN"          # Bearer do webhook, como nos outros modos
max_attempts = 5
auto_create = true           # cria só a pasta, sem saida/erro/acervo
```

## Semântica

1. **Alteração gravada no servidor** dentro da pasta (qualquer profundidade)
   agenda/reagenda um único job pendente por (regra, usuária) para
   `agora + debounce_secs`. Edição offline sincronizada de uma vez monta
   15 min depois da sincronização, porque o relógio é a chegada no servidor.
2. Fontes de alteração cobertas: WebDAV `PUT`/`MOVE`/`COPY`/`DELETE`
   (arquivo e pasta), upload de sync adjudicado (`PUT /api/sync/files` e
   WebDAV com base declarada, só quando aceito/vencedor), registro por
   dedup (`POST` de dedup) e apagar-em-todos. S3 não entra: caminho S3 não
   é `users/<usuária>/...`.
3. Ignorados: lixo de SO/temporários (mesma lista do spec 48) e qualquer
   caminho com segmento `.git` — o versionamento da base não pode
   reagendar a si mesmo.
4. **Disparo**: vencido o silêncio, o worker executa, nesta ordem, o que
   estiver configurado: `command` (argv direto, sem shell, cwd na pasta
   física, ambiente `MOCAMBO_PIPELINE_ID`, `MOCAMBO_USER_ID`,
   `MOCAMBO_FOLDER`, `MOCAMBO_SOURCE_PATH`) e/ou webhook `POST` JSON
   `{event:"folder_quiet", pipeline_id, user_id, folder, source_path,
   debounce_secs}` com Bearer opcional. Sem nenhum dos dois, o job falha
   definitivo com motivo explícito.
5. **Falha não toca nos arquivos da base**: diferente de
   `ingest_ref`/`transform`, nunca há quarentena/movimento — a pasta é a
   fonte da verdade. Erro transitório (rede, `5xx`, comando com exit ≠ 0)
   usa o retry/backoff existente até `max_attempts`; retry repete comando
   e webhook, então o montador precisa ser idempotente.
6. Alteração durante a execução cria um job novo (o em execução não é
   reagendado): monta de novo após novo silêncio.
7. Pasta de debounce **não** é caixa de entrada: arquivos nela são
   registrados/indexados normalmente e a pasta não ganha proteção `403`
   de DELETE/MOVE (a usuária pode reorganizar a base).

## Integração pendente (declarada, fora deste ticket)

- Apontar `endpoint`/`command` para o montador real (IndieInABox hoje,
  Trama quando ganhar casa) e configurar a regra na stack de produção —
  isso é configuração da Lumen, não código deste repo.
- Versionamento da base continua sendo responsabilidade de quem recebe o
  gatilho.

## Validação

- `tests/jardim_debounce_test.rs`: parse/defaults, casamento recursivo e
  ignorados, coalescência no SQLite (um job, `next_run_at` empurrado),
  integração WebDAV→webhook uma única vez após o silêncio (reagendamento
  incluso), modo comando com ambiente, `DELETE` disparando e falha sem
  quarentena do arquivo-fonte.
