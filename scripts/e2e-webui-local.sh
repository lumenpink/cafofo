#!/usr/bin/env bash
# Prova ponta-a-ponta da navegação web do espaço (#95).
#
# Sobe o servidor Mocambo real com um espaço semeado (pasta com
# Markdown, arquivo na raiz, pasta vazia) e exercita a interface
# do jeito que a usuária usa: abre a página, navega até a pasta
# pela API que a página consome, baixa o arquivo por /raw e
# confere o sha256 dos bytes, e confirma o estado vazio sem erro.
# Também confere que a página servida traz os metadados visíveis
# e o preview de texto do contrato (docs/dev/navegacao-web.md).
#
# Uso: bash scripts/e2e-webui-local.sh
# Requer: cargo (build do servidor), curl, sha256sum.
set -euo pipefail

cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
TMPDIR="${TMPDIR:-$HOME/workspace/tmp-build}"
mkdir -p "$TMPDIR"
WORK="$(mktemp -d "$TMPDIR/e2e-webui-XXXXXX")"
PORT="${MOCAMBO_E2E_PORT:-18796}"
BASE="http://127.0.0.1:$PORT"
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
    echo "E2E-WEBUI FALHOU: $*" >&2
    exit 1
}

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
printf '# Nota da prova\n\nTexto markdown da prova do #95.\n' > "$WORK/nota.md"
printf 'arquivo da raiz\n' > "$WORK/raiz.txt"
curl -s -X MKCOL "$BASE/dav/Pasta" -o /dev/null
curl -s -X MKCOL "$BASE/dav/Vazia" -o /dev/null
[ "$(curl -s -T "$WORK/nota.md" "$BASE/dav/Pasta/nota.md" -o /dev/null -w '%{http_code}')" = "201" ] \
    || fail "PUT da nota.md não pousou"
[ "$(curl -s -T "$WORK/raiz.txt" "$BASE/dav/raiz.txt" -o /dev/null -w '%{http_code}')" = "201" ] \
    || fail "PUT do raiz.txt não pousou"

echo "== a página abre =="
PAGE="$(curl -s "$BASE/")"
echo "$PAGE" | grep -q 'id="file-grid"' || fail "página sem a grade de arquivos"

echo "== a página traz o contrato do #95 =="
echo "$PAGE" | grep -q 'formatModified' || fail "página não renderiza o modificado em"
echo "$PAGE" | grep -q 'modal-download' || fail "modal sem download sempre à mão"
echo "$PAGE" | grep -q 'text/markdown' || fail "página sem preview de Markdown"

echo "== navegar até a pasta, com metadados =="
ROOT_LIST="$(curl -s "$BASE/api/files?path=/")"
echo "$ROOT_LIST" | grep -q '"name":"Pasta"' || fail "raiz não lista a Pasta"
echo "$ROOT_LIST" | grep -q '"name":"raiz.txt"' || fail "raiz não lista o raiz.txt"
echo "$ROOT_LIST" | grep -q '"modified":' || fail "listagem sem modified"
DIR_LIST="$(curl -s "$BASE/api/files?path=/Pasta")"
echo "$DIR_LIST" | grep -q '"name":"nota.md"' || fail "Pasta não lista a nota.md"
echo "$DIR_LIST" | grep -q '"mime_type":"text/markdown"' || fail "nota.md sem mime text/markdown"
echo "$DIR_LIST" | grep -q '"size":49' || fail "nota.md sem o tamanho esperado"

echo "== download por /raw com sha256 idêntico =="
EXPECTED="$(sha256sum "$WORK/nota.md" | cut -d' ' -f1)"
GOT="$(curl -s "$BASE/raw/Pasta/nota.md" | sha256sum | cut -d' ' -f1)"
[ "$EXPECTED" = "$GOT" ] || fail "sha256 do /raw ($GOT) difere do semeado ($EXPECTED)"

echo "== diretório vazio sem erro =="
EMPTY_CODE="$(curl -s "$BASE/api/files?path=/Vazia" -o "$WORK/empty.json" -w '%{http_code}')"
[ "$EMPTY_CODE" = "200" ] || fail "pasta vazia devolveu HTTP $EMPTY_CODE"
[ "$(cat "$WORK/empty.json")" = "[]" ] || fail "pasta vazia não devolveu lista vazia"

echo "E2E-WEBUI OK: página, navegação, metadados, download sha256=$EXPECTED, vazio limpo."
