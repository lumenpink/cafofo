# Especificação — Ticket #64: gatilho de jardim REMOVIDO do Mocambo

- **Ticket**: [#64](https://gambi.2lp.in/lumen/mocambo/issues/64)
- **Data original**: 2026-12-13 (entrega do gatilho, PR #80)
- **Reversão**: 2026-12-14, decisão da Lumen

## Decisão (2026-12-14)

O gatilho `folder_quiet` entregue no PR #80 era overengineering: o
debounce de 15 minutos **já vive fora do Mocambo**, no watcher da
stack do blog no tulipa-infra (`obitwo/stacks/blog/watcher/entrypoint.sh`:
polling de 60s, `git status` + `find -mmin -15`, webhook de rebuild do
IndieInABox). O comportamento continua existindo sem o Mocambo saber
de jardim nenhum.

O Mocambo volta a ser só repositório de arquivos, autônomo e
desacoplado: quem monta o jardim (IndieInABox hoje, Trama como cliente
no futuro) decide quando montar, lendo do Mocambo como qualquer
cliente. A ADR-006 do ecossistema ganha adendo registrando a correção.

## O que sai

- Modo `debounce` de `PipelineRule`/`PipelineMode`, com os campos
  `command` e `debounce_secs` (só existiam para esse modo).
- `PipelinesConfig::match_debounce_rules` e `pipelines::note_server_change`,
  com todos os pontos de chamada (WebDAV PUT/MOVE/COPY/DELETE, upload
  de sync adjudicado nas rotas HTTP e no app, dedup, apagar-em-todos).
- `Database::schedule_debounced_pipeline_job` (coalescência do job).
- `execute_debounce` no worker e os tratamentos especiais do modo nas
  proteções de caminho, na criação de pastas da usuária e na
  quarentena de falhas.
- `tests/jardim_debounce_test.rs`.

## O que fica

O motor de pipelines dos modos `ingest_ref` e `transform` (spec 48),
a tabela `pipeline_jobs` e o worker, intactos: têm uso legítimo fora
do jardim. Jobs `debounce` porventura pendentes em alguma base
deixam de casar com regra existente e falham como "regra não
encontrada", sem tocar em arquivo algum — comportamento aceitável
para uma regra que só existiu em configuração de teste.

## Validação

- Suíte completa verde sem o arquivo de testes do gatilho.
- `grep` por `debounce`/`folder_quiet`/`note_server_change` no código
  sem nenhum resíduo.
- fmt e clippy limpos.
