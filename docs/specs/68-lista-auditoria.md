# Spec: app — lista de arquivos antigos ainda no dispositivo, com razão e ações

- Ticket: [lumen/mocambo#68](https://gambi.2lp.in/lumen/mocambo/issues/68)
- Origem: ADR-007 decisão 5; consome as guardas/motivos do #65
  (prazo, pasta fixada, confirmação), favorito do #66 e a fila
  offline do #59 (alteração pendente).
- Status: implementado
- Data: 2026-12-13

## Contexto (Natasha)

É a tela de auditoria do offload: nada some do dispositivo sem
razão registrada ou ação dela — e, simetricamente, nada fica
ocupando espaço sem ela saber por quê. Arquivo com mais de X dias
(X = prazo configurado do dispositivo, padrão 90) que ainda está
no aparelho aparece aqui com a razão de continuar e o que dá para
fazer com ele.

## Contrato

### Motor puro de auditoria (`src/offload.rs`, espelho Dart)

- `audit_old_files(entries, now_ms, threshold_days, pins)` →
  só quem passou do limiar, ordenado do mais antigo para o mais
  novo, cada item com `age_days`, `reason` e `actions`.
- Razões, nesta prioridade: `favorite` (#66), `pinned_folder`
  (ADR-006), `pending_change` (alteração na fila offline do #59 —
  guarda nova também no `decide` do #65: pendente nunca é removido
  automaticamente), `not_confirmed_on_server` (#65). Sem restrição
  e confirmado: `reason: None` = elegível, só não rodou o ciclo.
- Ações por item, conforme a razão:
  - favorito/pasta fixada: `remove_restriction` (desfavoritar /
    desafixar) e `delete_directly`;
  - pendente/não confirmado: `sync_and_delete` (sincronizar,
    confirmar no servidor e apagar em seguida) e `delete_directly`;
  - elegível: `delete_directly`.
- `delete_directly` é apagar só do dispositivo por ação explícita
  dela (mantém no servidor se lá estiver); não confundir com
  apagar em todos (#67), que não é ação desta lista.

### Tela no app

- Nova aba **Auditoria** (`views/offload_audit_page.dart`): lista
  nome, idade em dias e razão em português claro, com botões das
  ações do item. Lista vazia diz que está tudo em dia.
- Fiação no `main.dart`: itens locais, prazo do dispositivo,
  favorito do item, pendente = aguardando sincronização,
  confirmado = já sincronizado. Ações executam de verdade:
  remover restrição desfavorita (e sincroniza a marca, #66);
  apagar direto pede confirmação, apaga o arquivo local e marca
  `offloaded`; sincronizar e apagar sobe o arquivo, confirma pelo
  check de integridade (#65) e só então apaga local — sem
  confirmação, mantém e avisa.
- Pastas fixadas ainda não têm fiação de UI no app (declarado no
  #59): a auditoria recebe a lista do motor; hoje vazia no app até
  a tela de fixar pastas existir. Razão `pinned_folder` já funciona
  no motor e nos testes.

## Fora desta fatia (declarado)

- Tela de escolher pastas fixadas no app (fatia do #59).
- Auditoria na web: a lista é do dispositivo; web não tem cópia
  local para auditar.

## Critérios de aceite (DD-TDD)

- Motor: só vencidos entram, ordem por idade, razão certa por
  prioridade (favorito > fixada > pendente > não confirmado >
  elegível) e ações certas por razão; pendente nunca remove no
  `decide`.
- App: aba Auditoria lista com razão e ações; ações ligadas.
- `cargo test`, `fmt --check`, `clippy -D warnings` limpos. Flutter
  sem SDK no ambiente: declarado no laudo.
