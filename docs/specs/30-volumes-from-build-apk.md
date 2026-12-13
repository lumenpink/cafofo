# Especificação — Ticket #30: volumes do runner act via `--volumes-from` no build APK

- **Ticket**: [#30](https://gambi.2lp.in/lumen/mocambo/issues/30)
- **Data**: 2026-12-13 (avaliação e fechamento)

## Avaliação

O pedido central — detectar o container do runner act e usar
`--volumes-from "$CURRENT_CONTAINER"` em vez de `-v "$REPO_ROOT:/workspace"`
no `scripts/package-apk.sh` — **já estava implementado** pelos tickets
#31 (spec `31-propagar-volumes-runner-act.md`, commit `1616b14`) e #32
(spec `32-detectar-container-dood-mountinfo-rede-host.md`, commit
`bade2f9`), com cascata de detecção mountinfo → cgroup → hostname →
`docker ps` e contrato em `tests/distribution_contract_test.rs`. O #30
ficou aberto por não ter sido fechado na época; nenhuma mudança de
infraestrutura (runner/`tulipa-infra`) é necessária.

## Resíduo encontrado e corrigido aqui

A etapa de **assinatura** hermética ainda adicionava binds de host
(`-v "$HOME/.android:/root/.android:ro"` e `-v "$SCRIPT_DIR:/scripts"`)
mesmo em ambiente DooD — exatamente a classe de falha do ticket: o
daemon do host não enxerga caminhos internos do container do runner e
montaria diretórios vazios. Correção:

- `DOOD_VOLUMES_FROM` registra se o build usou `--volumes-from`.
- Em DooD, a assinatura roda só com os volumes herdados: chama
  `"$SCRIPT_DIR/sign-release.sh"` (caminho idêntico via volume do
  workspace) e passa `MOCAMBO_KEYSTORE_PATH`/`MOCAMBO_KEYSTORE_PROPS`
  por ambiente, sem nenhum `-v` novo.
- Fora de DooD (host), os binds convencionais permanecem.
- Guarda contra `DOCKER_IMG`/`DOCKER_RUN_OPTS` indefinidos quando o
  build foi por Flutter local e a assinatura cai no ramo Docker
  (`set -u` derrubaria o script).

Limite declarado: em DooD, `--volumes-from` só compartilha volumes; se
a keystore viver na camada gravável do container do runner (não num
volume), ela não aparece no sub-container e a assinatura falha de forma
visível — aí a correção é montar a keystore como volume no runner
(infraestrutura da Lumen, fora deste repo).

## Validação

- Contrato estendido em `tests/distribution_contract_test.rs`
  (`DOOD_VOLUMES_FROM`, assinatura sem bind `/scripts`).
- `bash -n scripts/package-apk.sh`; build APK real só roda no runner
  (CI), não neste ambiente.
