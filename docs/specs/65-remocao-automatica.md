# Spec: remoção automática do dispositivo — 90 dias configuráveis + verificação prévia

- Ticket: [lumen/mocambo#65](https://gambi.2lp.in/lumen/mocambo/issues/65)
- Origem: ADR-007 decisões 1–2 e consequência (pasta fixada fora);
  ADR-006 (pasta fixada é cópia integral, não cache).
- Status: implementado
- Data: 2026-12-13

## Contexto (Natasha)

Remoção automática é o ponto sem volta: apagar do dispositivo só é
seguro se o servidor tem o arquivo íntegro. Havia divergência: a
Lumen fala 90 dias, o README do app falava 15 dias de offload. Os
15 dias estão superseded; README, padrão do app e teste de contrato
mobile são corrigidos nesta fatia.

## Contrato

### Prazo: 90 dias padrão, configurável por dispositivo

- Padrão único: `DEFAULT_RETENTION_DAYS = 90` (Rust `src/offload.rs`,
  espelho Dart `AppConfig.retentionDays`).
- Configuração por dispositivo no servidor, para o prazo acompanhar
  o dispositivo e não a instalação: tabela
  `device_settings(user_id, device_id, retention_days, updated_at)`,
  PK `(user_id, device_id)`. Sem linha, vale o padrão 90.
- `GET /api/sync/retention?device_id=X` →
  `{device_id, retention_days}` (90 se nunca configurado).
- `PUT /api/sync/retention` `{device_id, retention_days}` → grava
  (1..=3650; fora disso `400`). Escrita exige
  `ensure_write_allowed`, como as outras rotas de sync.
- `GET /api/sync/manifest` passa a incluir `retention_days` do
  dispositivo: um manifesto só diz o que baixar, o que é sob demanda
  e qual o prazo de remoção daquele dispositivo.
- No app, o prazo continua editável nos Ajustes (persistido local) e
  o padrão/fallback passa a ser 90; `ApiClient` ganha
  `getRetentionDays`/`setRetentionDays` para sincronizar com o
  servidor.

### Verificação prévia obrigatória (existência + integridade)

- Antes de apagar do dispositivo, o cliente confirma via check
  existente `HEAD /api/files/check/{sha256}`. Sem `200`, **não
  apaga**: registra o motivo (`not_confirmed_on_server`) e tenta de
  novo no próximo ciclo.
- O check no servidor passa a confirmar integridade de verdade, não
  só a linha no banco: o arquivo físico precisa existir e o SHA-256
  recalculado do conteúdo precisa conferir com o hash pedido.
  Registro órfão ou conteúdo corrompido responde `404` no `HEAD` —
  é esse `404` que impede o dispositivo de apagar a única cópia
  boa. O `GET` continua sendo consulta de metadados do catálogo
  (dedup/origem) e passa a expor `integrity_verified` para quem
  quiser a mesma confirmação sem apagar nada.
- Pasta fixada (ADR-006/#59) **nunca** entra na remoção automática,
  mesmo vencida e confirmada: motivo `pinned_folder`.
- Arquivo dentro do prazo: motivo `too_recent`, nem consulta o
  servidor.

### Motor puro (`src/offload.rs`, espelho Dart)

Sem rede, reutilizável: `decide(entry, now_ms, retention_days, pins,
server_confirmed) -> OffloadDecision { path, remove, reason }`, com
`reason` em `too_recent | pinned_folder | not_confirmed_on_server |
None` (remove). Ordem das guardas: pasta fixada, prazo, confirmação.
O `OffloadManager` Dart espelha: recebe as pastas fixadas, só chama
o check para quem está vencido e fora de pasta fixada, e devolve
`decisions` com o motivo de cada arquivo mantido (a lista de
auditoria do #68 consome isso).

## Fora desta fatia (declarado)

- Favorito mantém indefinidamente: #66.
- Apagar em todos os dispositivos (tombstone): #67.
- Tela/lista de auditoria no app: #68 (aqui só o motivo registrado
  na decisão).
- Agendamento em segundo plano no Android: o ciclo continua sendo
  disparado pela sincronização/manual, como hoje.

## Critérios de aceite (DD-TDD)

- Padrão 90 sem configuração; `PUT` por dispositivo não vaza para
  outro dispositivo; valor inválido é `400`; manifesto traz o prazo.
- Check: `200` só com arquivo físico íntegro; conteúdo adulterado ou
  arquivo ausente com registro no banco → `404`.
- Motor: vencido+confirmado remove; vencido sem confirmação mantém
  com motivo; pasta fixada vencida+confirmada mantém com motivo;
  dentro do prazo mantém sem precisar de confirmação.
- README do app sem "15 dias"; padrão Dart 90.
- `cargo test`, `fmt --check`, `clippy -D warnings` limpos. Flutter
  sem SDK no ambiente: análise/teste Dart declarados no laudo.
