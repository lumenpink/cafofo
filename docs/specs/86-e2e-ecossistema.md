# Especificação — Ticket #86: suíte de ponta a ponta do ecossistema de arquivos

- **Ticket**: [#86](https://gambi.2lp.in/lumen/mocambo/issues/86)
- **Data**: 2026-12-13
- **Origem**: ADR-002, ADR-006, ADR-007 do ecossistema
  (`ecossistema-arquivos-tulipa`); peças irmãs mandu#67/#89/#90,
  fuxico#64–#67, mocambo#59–#68.

## Problema

Cada peça tem testes próprios; o fluxo completo entre Mocambo,
Fuxico (borda) e Mandu (casca) nunca é provado junto. É no conjunto
que mora o risco.

## Desenho

A suíte mora neste repo, em `tests/ecossistema_e2e_test.rs`, e roda
hermética em CI: sobe um Mocambo real em porta efêmera com
`Config::new_for_test`, usuário `default` e um token de serviço de
teste criado no banco descartável (escopo `rw`, nome
`e2e-ecossistema`) — nenhuma credencial real, nenhum dado de
produção. As asserções nomeiam `[fluxo N — passo]` na mensagem, para
a falha apontar a peça e o passo.

### A borda de teste (dublê do Fuxico)

O Fuxico é PHP e esta casa não instala PHP na VM/CI do Mocambo
(decisão registrada). A suíte sobe um **dublê de borda em Rust** que
implementa fielmente o contrato que o Fuxico real expõe ao Mocambo,
verificado no código do Fuxico (`src/App.php`, specs fuxico#64/#65):

- `POST /api/mocambo/share` exige o cabeçalho
  `x-mocambo-validation-token`; guarda token + URL de stream +
  expiração do Mocambo;
- a expiração efetiva é o **prazo mais curto** entre o TTL da borda
  e o `expires_at` do Mocambo (regra do fuxico#65);
- `GET /{slug}` (página) e `GET /{slug}/download` buscam os bytes
  **ao vivo** no stream interno do Mocambo a cada pedido — a borda
  não guarda cópia; se o Mocambo responde 410, a borda responde 410;
- `DELETE /api/mocambo/share/{slug}` com o mesmo cabeçalho de
  validação.

O dublê prova o lado do Mocambo e o contrato entre as peças. O que
ele **não** prova está declarado em "Bloqueios" abaixo.

### A rodada de borda real (opt-in local, 2026-12-14)

Os fluxos que cruzam a borda (2 e 6) ganharam uma segunda rodada
contra o **Fuxico PHP de verdade**: `fluxo2_share_borda_real_*` e
`fluxo6_render_na_borda_real` no mesmo arquivo de testes. O harness
sobe o Fuxico com `php -S` sobre o clone vizinho, sem alterar
nenhuma linha dele — só as variáveis que o próprio Fuxico aceita:

- `FUXICO_MOCAMBO_SECRET` = o mesmo token de validação do harness;
- `FUXICO_MOCAMBO_STREAM_BASE_URL` = a URL do Mocambo de teste;
- `FUXICO_PLANILHA_BIN` = o binário `joaju-planilhas` da release
  (`v0.1.0-dev.3`, artefato `joaju-planilhas-linux-x86_64` baixado
  do registro da Gambi — sem compilar do fonte);
- `FUXICO_DATA_DIR` = diretório descartável dentro do `TempDir`.

Os testes ficam `#[ignore]` e atrás das variáveis
`FUXICO_E2E_PHP`, `FUXICO_E2E_DIR` e `FUXICO_E2E_PLANILHA_BIN`,
para a CI comum seguir leve e hermética (o servidor da casa é
fraco). Rodada reproduzível:

```sh
FUXICO_E2E_PHP=$HOME/.local/bin/php \
FUXICO_E2E_DIR=$HOME/workspace/gambi/fuxico \
FUXICO_E2E_PLANILHA_BIN=/caminho/joaju-planilhas \
  cargo test --test ecossistema_e2e_test -- --ignored
```

Na rodada real, o fluxo 2 prova o prazo mais curto **nas duas
direções** com registros diretos na borda (ttl e `expires_at`
desencontrados de propósito): a página morre pelo prazo que vencer
primeiro. E a revogação aceita 404 (o Fuxico real apaga o item ao
revogar) ou 410 (propagado do stream) — o dublê devolvia sempre
410; a proteção é a mesma, o código é que muda. O fluxo 6 usa uma
fixture `.xlsx` de verdade (`tests/fixtures/e2e-planilha.xlsx`,
células conhecidas: "Caneta e2e", 3 e 1655.35) e assere o fragmento
renderizado na página — tabela `planilha-tabela`, texto e o número
formatado em pt (`1655,35`) — além do download íntegro.

### Fluxo 3 (Mandu) no nível do protocolo da casca

A casca do Mandu (mandu-core) não é dependência deste repo e o CI
aqui clona só o Mocambo, então importar `mandu-core` quebraria a
hermeticidade. O fluxo 3 exercita o **protocolo exato** que o
storage WebDAV do Mandu usa (verificado em
`mandu/crates/mandu-core/src/mocambo.rs` e na spec do mandu#56):
leitura com ETag, escrita condicional `If-Match`, e — divergindo a
base — cópia de conflito ao lado em vez de sobrescrever. A prova da
classe `MocamboStorage`/`EditorShell` em si vive no repo do Mandu
(`crates/mandu-core/tests/mocambo_storage_test.rs`, mandu#67/#89/#90).

## Cenários

1. **Entrada + busca híbrida** (mocambo#59/indexador): PUT WebDAV
   com o token de teste; o arquivo aparece em `GET /api/search`.
2. **Share via borda** (ADR-002, fuxico#64/#65): share criado pelo
   Mocambo; página da borda faz stream 200; revogação no Mocambo
   derruba a borda (410); expiração vale o prazo mais curto (a borda
   registra `min(ttl_borda, expires_at_mocambo)` e o stream expirado
   responde 410).
3. **Edição estilo Mandu** (mandu#56/#57, ADR-003): salvar pelo
   WebDAV condicional altera o arquivo; salvar sobre base alterada
   gera cópia `*.conflito-*` e **não** sobrescreve o atual.
4. **Conflito no servidor** (ADR-006, mocambo#60): duas escritas
   concorrentes via `PUT /api/sync/files`; a de declarado mais
   recente vence; a perdedora fica fora da árvore e aparece em
   `GET /api/sync/conflicts` e na tela `/conflitos`.
5. **Sync seletivo** (ADR-006/007, mocambo#59/#65/#66/#67): pasta
   fixada entra no plano como download integral e arquivo fora dela
   como sob demanda; favorito nunca é removido (`offload::decide`);
   remoção automática só com hash confirmado no servidor (check
   real por SHA-256); apagar em todos propaga com tombstone e a
   ressurreição é recusada (410).
6. **Planilha compartilhada** (fuxico#67, ADR-005): share de um
   `.xlsx`; a borda baixa os bytes íntegros pelo stream (download)
   nas duas rodadas. O **render** na borda roda na rodada real
   (abaixo), contra o Fuxico PHP e o binário da release.

## Bloqueios nomeados (não fingidos)

- **Fluxo 6 — render da planilha**: **resolvido em 2026-12-14** na
  rodada de borda real (PHP persistente instalado nesta máquina):
  `fluxo6_render_na_borda_real` sobe o Fuxico real, que chama o
  `joaju-planilhas render` da release sobre os bytes do stream, e
  assere o fragmento na página. Segue fora da CI comum (opt-in
  local) para não pesar o servidor; na CI, o download íntegro pela
  borda-dublê roda verde.
- **Fluxo 2/6 — Fuxico real**: **resolvido em 2026-12-14** na mesma
  rodada (`fluxo2_share_borda_real_*`): stream, prazo mais curto
  nas duas direções, revogação e expiração provados contra o PHP.
  Os fluxos 1, 3, 4 e 5 não cruzam a borda e são provados na rodada
  hermética contra o Mocambo real.
- **Fluxo 3 — classe do Mandu**: coberta no repo do Mandu; aqui é o
  protocolo da casca contra o Mocambo real.

## Critérios de aceite (DD-TDD)

- [x] `cargo test --test ecossistema_e2e_test` verde local, com os
      fluxos 1–5 e a metade de download do 6 encadeados contra o
      Mocambo real de teste.
- [x] Falha nomeia fluxo e passo; cada cenário referencia
      ticket/ADR de origem no código e neste spec.
- [x] Nenhuma credencial real; token de teste gerado no ambiente
      descartável.
- [x] Bloqueios acima declarados no código, neste spec e no laudo
      do ticket; render/borda reais resolvidos na rodada opt-in de
      2026-12-14 (ver "A rodada de borda real").
