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
# Uso: bash tools/provider-harness/run.sh
# Requer: JDK 17 (java no PATH ou JAVA_HOME), cargo (build do
# servidor), curl. A primeira rodada baixa a distribuição do
# Gradle e as dependências do harness (Maven Central/Google).
set -euo pipefail

HARNESS_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$HARNESS_DIR/../.."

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

fail() {
    echo "PROVIDER-HARNESS FALHOU: $*" >&2
    exit 1
}

echo "== conferindo o JDK =="
command -v java >/dev/null 2>&1 || fail "java não está no PATH (pré-requisito: JDK 17)"
java -version 2>&1 | grep -q 'version "17' \
    || fail "o harness pede JDK 17; java -version diz: $(java -version 2>&1 | head -1)"

echo "== build do servidor =="
cargo build --bin mocambo 2>&1 | tail -1

mkdir -p "$WORK/data"
MOCAMBO_DATA_DIR="$WORK/data" \
MOCAMBO_DB_PATH="$WORK/db.sqlite" \
MOCAMBO_BIND_ADDR="127.0.0.1:$PORT" \
    ./target/debug/mocambo > "$WORK/server.log" 2>&1 &
SERVER_PID=$!

for i in $(seq 1 30); do
    if curl -s "$BASE/health" > /dev/null 2>&1; then break; fi
    sleep 0.5
    if [ "$i" = "30" ]; then fail "servidor não subiu (log: $WORK/server.log)"; fi
done
echo "== servidor no ar em $BASE =="

echo "== semeando o espaço via WebDAV =="
printf 'arquivo da prova do DocumentsProvider (#98)\n' > "$WORK/nota.md"
curl -s -X MKCOL "$BASE/dav/Pasta" -o /dev/null
[ "$(curl -s -T "$WORK/nota.md" "$BASE/dav/Pasta/nota.md" -o /dev/null -w '%{http_code}')" = "201" ] \
    || fail "PUT da nota.md não pousou"

TEST_CLASS='in.twolp.mocambo.ProviderHarnessTest'
cd "$HARNESS_DIR"

echo "== cenário 1: servidor no ar, navegação completa =="
./gradlew --no-daemon -Dmocambo.baseUrl="$BASE" -Dmocambo.mode=healthy \
    cleanTest test --tests "$TEST_CLASS.consultasDoFilesContraOServidorReal"

echo "== derrubando o servidor pros cenários 2 e 3 =="
kill "$SERVER_PID" 2>/dev/null || true
wait "$SERVER_PID" 2>/dev/null || true
SERVER_PID=""

echo "== cenário 2: servidor fora do ar, consulta não bloqueia e a falha aparece =="
echo "== cenário 3: servidor lento, consulta não bloqueia =="
./gradlew --no-daemon -Dmocambo.baseUrl="$BASE" -Dmocambo.mode=down \
    cleanTest test \
    --tests "$TEST_CLASS.consultasComServidorForaDoAr" \
    --tests "$TEST_CLASS.consultasComServidorLentoNaoBloqueiam"

echo "PROVIDER-HARNESS OK: navegação real, servidor fora sem bloqueio e com falha visível, servidor lento sem bloqueio."
