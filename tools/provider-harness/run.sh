#!/usr/bin/env bash
# Prova de verdade do DocumentsProvider Android (#98).
#
# Sobe o servidor Mocambo real, local, com um espaço semeado, e
# exercita o provedor REAL do app (Robolectric) do jeito que o
# app de arquivos faz — contrato em docs/dev/documents-provider.md:
#
#   1. servidor no ar: queryRoots -> queryDocument ->
#      queryChildDocuments até o arquivo semeado -> openDocument
#      com sha256 idêntico ao do manifesto;
#   2. servidor fora do ar: consultas respondem em < 5 s e a
#      falha do refresh aparece nomeada no resumo da raiz;
#   3. servidor lento (aceita e não responde): consultas
#      respondem em < 5 s do snapshot.
#
# Os três cenários rodam SEMPRE, cada um na sua invocação do
# Gradle, e o relatório final lista o veredito dos três. Sem
# set -e: nas quatro primeiras rodadas no obizero o script
# abortava no primeiro cenário que falhava e os cenários 2 e 3
# nunca rodaram (tulipa-infra#247) — falha de um cenário não
# esconde os outros, e o exit é != 0 se qualquer um falhar.
#
# Uso: bash tools/provider-harness/run.sh
# Requer: JDK 17 (java no PATH ou JAVA_HOME), cargo (build do
# servidor), curl. A primeira rodada baixa a distribuição do
# Gradle e as dependências do harness (Maven Central/Google).
set -uo pipefail

HARNESS_DIR="$(cd "$(dirname "$0")" && pwd)"

# --- vereditos dos cenários ------------------------------------
# Cada cenário termina PASSOU ou FALHOU (exit N). NÃO EXECUTADO
# só acontece se o setup (JDK, build, servidor, semeadura)
# quebrar antes de os cenários começarem.
SCEN_NAMES=(
    "cenário 1: servidor no ar, navegação completa"
    "cenário 2: servidor fora do ar, consulta não bloqueia e a falha aparece"
    "cenário 3: servidor lento, consulta não bloqueia"
)
SCEN_RESULTS=("NÃO EXECUTADO" "NÃO EXECUTADO" "NÃO EXECUTADO")

print_report() {
    echo "== relatório da prova =="
    local i
    for i in 0 1 2; do
        echo "  ${SCEN_NAMES[$i]}: ${SCEN_RESULTS[$i]}"
    done
}

fail_setup() {
    echo "PROVIDER-HARNESS FALHOU NO SETUP: $*" >&2
    print_report
    exit 1
}

run_scenario() {
    # $1: índice 0..2; $2..: comando do cenário.
    local idx="$1"
    shift
    echo "== ${SCEN_NAMES[$idx]} =="
    if "$@"; then
        SCEN_RESULTS[$idx]="PASSOU"
    else
        local rc=$?
        SCEN_RESULTS[$idx]="FALHOU (exit $rc)"
        echo "== ${SCEN_NAMES[$idx]}: FALHOU (exit $rc) — seguindo pros próximos cenários =="
    fi
}

cd "$HARNESS_DIR/../.." || fail_setup "não consegui entrar na raiz do repo"

PORT="${MOCAMBO_PROVIDER_E2E_PORT:-18798}"
BASE="http://127.0.0.1:$PORT"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/provider-harness-XXXXXX")"
SERVER_PID=""

cleanup() {
    if [ -n "$SERVER_PID" ]; then
        kill "$SERVER_PID" 2>/dev/null || true
        wait "$SERVER_PID" 2>/dev/null || true
    fi
    rm -rf "$WORK"
}
trap cleanup EXIT

echo "== conferindo o JDK =="
command -v java >/dev/null 2>&1 || fail_setup "java não está no PATH (pré-requisito: JDK 17)"
java -version 2>&1 | grep -q 'version "17' \
    || fail_setup "o harness pede JDK 17; java -version diz: $(java -version 2>&1 | head -1)"

echo "== build do servidor =="
cargo build --bin mocambo 2>&1 | tail -1 \
    || fail_setup "build do servidor (cargo build --bin mocambo) falhou"

mkdir -p "$WORK/data"
MOCAMBO_DATA_DIR="$WORK/data" \
MOCAMBO_DB_PATH="$WORK/db.sqlite" \
MOCAMBO_BIND_ADDR="127.0.0.1:$PORT" \
    ./target/debug/mocambo > "$WORK/server.log" 2>&1 &
SERVER_PID=$!

for i in $(seq 1 30); do
    if curl -s "$BASE/health" > /dev/null 2>&1; then break; fi
    sleep 0.5
    if [ "$i" = "30" ]; then fail_setup "servidor não subiu (log: $WORK/server.log)"; fi
done
echo "== servidor no ar em $BASE =="

echo "== semeando o espaço via WebDAV =="
printf 'arquivo da prova do DocumentsProvider (#98)\n' > "$WORK/nota.md"
curl -s -X MKCOL "$BASE/dav/Pasta" -o /dev/null
[ "$(curl -s -T "$WORK/nota.md" "$BASE/dav/Pasta/nota.md" -o /dev/null -w '%{http_code}')" = "201" ] \
    || fail_setup "PUT da nota.md não pousou"

TEST_CLASS='in.twolp.mocambo.ProviderHarnessTest'
cd "$HARNESS_DIR" || fail_setup "não consegui entrar em $HARNESS_DIR"

run_scenario 0 ./gradlew --no-daemon -Dmocambo.baseUrl="$BASE" -Dmocambo.mode=healthy \
    cleanTest test --tests "$TEST_CLASS.consultasDoFilesContraOServidorReal"

echo "== derrubando o servidor pros cenários 2 e 3 =="
kill "$SERVER_PID" 2>/dev/null || true
wait "$SERVER_PID" 2>/dev/null || true
SERVER_PID=""

run_scenario 1 ./gradlew --no-daemon -Dmocambo.baseUrl="$BASE" -Dmocambo.mode=down \
    cleanTest test --tests "$TEST_CLASS.consultasComServidorForaDoAr"

run_scenario 2 ./gradlew --no-daemon -Dmocambo.baseUrl="$BASE" -Dmocambo.mode=down \
    cleanTest test --tests "$TEST_CLASS.consultasComServidorLentoNaoBloqueiam"

print_report
if [ "${SCEN_RESULTS[0]}" = "PASSOU" ] \
    && [ "${SCEN_RESULTS[1]}" = "PASSOU" ] \
    && [ "${SCEN_RESULTS[2]}" = "PASSOU" ]; then
    echo "PROVIDER-HARNESS OK: navegação real, servidor fora sem bloqueio e com falha visível, servidor lento sem bloqueio."
    exit 0
fi
echo "PROVIDER-HARNESS FALHOU: nem todos os cenários passaram (ver o relatório acima)." >&2
exit 1
