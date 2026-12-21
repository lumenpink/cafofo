#!/usr/bin/env bash
# Prova ponta-a-ponta da administração web de tokens de serviço
# (#110, contrato em docs/dev/tokens-de-servico-web.md).
#
# Sobe o servidor Mocambo real com MOCAMBO_REQUIRE_AUTH=1 e a
# identidade humana simulada como em produção: o cabeçalho
# Remote-User chega a partir do loopback, que a configuração
# padrão já trata como proxy confiável — é assim que esta
# bancada simula a Authelia (em produção quem injeta o
# Remote-User é a Authelia, atrás do Caddy).
#
# Exercita o aceite do #110:
#   1. token semeado pela CLI aparece na listagem web (loja única);
#   2. criar token rw pela rota web, exibido uma única vez;
#   3. o token web autentica WebDAV como senha Basic
#      (usuária:token) e o arquivo confere no servidor (sha256);
#   4. a CLI lista o token criado na web (loja única, volta);
#   5. revogar pela web: o uso seguinte do token é 401;
#   6. rotas de administração com identidade de token de
#      serviço são recusadas (403) — token não cunha token;
#   7. página e listagem recarregadas não expõem token em claro.
#
# Uso: bash scripts/e2e-tokens-web-local.sh
# Requer: cargo (build do servidor e da CLI), curl, python3, sha256sum.
set -euo pipefail

cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
TMPDIR="${TMPDIR:-$HOME/workspace/tmp-build}"
mkdir -p "$TMPDIR"
WORK="$(mktemp -d "$TMPDIR/e2e-tokens-XXXXXX")"
PORT="${MOCAMBO_E2E_PORT:-18797}"
BASE="http://127.0.0.1:$PORT"
SERVER_PID=""
USER_HDR="Remote-User: lumen"

cleanup() {
    if [ -n "$SERVER_PID" ]; then
        kill "$SERVER_PID" 2>/dev/null || true
        wait "$SERVER_PID" 2>/dev/null || true
    fi
    rm -rf "$WORK"
}
trap cleanup EXIT

fail() {
    echo "E2E-TOKENS FALHOU: $*" >&2
    exit 1
}

json_get() {
    # json_get <json> <expressão python sobre d>
    python3 -c "import json,sys; d=json.loads(sys.argv[1]); print($2)" "$1"
}

export MOCAMBO_DATA_DIR="$WORK/data"
export MOCAMBO_DB_PATH="$WORK/db.sqlite"
mkdir -p "$MOCAMBO_DATA_DIR"

echo "== build do servidor =="
cargo build --bin mocambo 2>&1 | tail -1

echo "== 1. semeando um token pela CLI (antes de subir) =="
SEED_JSON="$(./target/debug/mocambo create-service-token --user lumen --name semente-cli --scope rw)"
SEED_TOKEN="$(json_get "$SEED_JSON" "d['token']")"
[ -n "$SEED_TOKEN" ] || fail "CLI não devolveu o token semente"
echo "   token semente criado (id $(json_get "$SEED_JSON" "d['id']"))"

MOCAMBO_BIND_ADDR="127.0.0.1:$PORT" \
MOCAMBO_REQUIRE_AUTH=1 \
    ./target/debug/mocambo > "$WORK/server.log" 2>&1 &
SERVER_PID=$!

for i in $(seq 1 30); do
    if curl -s "$BASE/health" > /dev/null 2>&1; then break; fi
    sleep 0.5
    if [ "$i" = "30" ]; then fail "servidor não subiu (log: $WORK/server.log)"; fi
done
echo "== servidor no ar em $BASE =="

echo "== 2. criar token rw pela rota web =="
CREATE_CODE="$(curl -s -X POST "$BASE/api/service-tokens" \
    -H "$USER_HDR" -H 'Content-Type: application/json' \
    -d '{"name":"web-rw","scope":"rw"}' \
    -o "$WORK/created.json" -w '%{http_code}')"
[ "$CREATE_CODE" = "201" ] || fail "criação web devolveu HTTP $CREATE_CODE: $(cat "$WORK/created.json")"
WEB_TOKEN="$(json_get "$(cat "$WORK/created.json")" "d['token']")"
WEB_ID="$(json_get "$(cat "$WORK/created.json")" "d['id']")"
case "$WEB_TOKEN" in moca_svc_*) ;; *) fail "token web fora do formato: $WEB_TOKEN";; esac
echo "   token web criado (id $WEB_ID)"

echo "== a página de tokens abre e traz o aviso de exibição única =="
PAGE="$(curl -s "$BASE/tokens" -H "$USER_HDR")"
echo "$PAGE" | grep -q 'Tokens de serviço' || fail "página /tokens sem o título"
echo "$PAGE" | grep -q 'não será exibido de novo' || fail "página sem o aviso de exibição única"

echo "== 1/4. listagem web: token novo E o da CLI, só metadados =="
LIST="$(curl -s "$BASE/api/service-tokens" -H "$USER_HDR")"
echo "$LIST" | grep -q '"name":"web-rw"' || fail "listagem web sem o token web"
echo "$LIST" | grep -q '"name":"semente-cli"' || fail "listagem web sem o token da CLI (loja única)"
echo "$LIST" | grep -q "$WEB_TOKEN" && fail "listagem vazou o token web em claro"
echo "$LIST" | grep -q "$SEED_TOKEN" && fail "listagem vazou o token semente em claro"
echo "$LIST" | grep -q '"token":' && fail "listagem traz campo token"

echo "== 3. token web como senha Basic no WebDAV (o gesto do #63) =="
printf 'conteúdo que subiu com o token criado na web\n' > "$WORK/subida.txt"
PUT_CODE="$(curl -s -u "lumen:$WEB_TOKEN" -T "$WORK/subida.txt" \
    "$BASE/dav/via-token-web.txt" -o /dev/null -w '%{http_code}')"
case "$PUT_CODE" in 2*) ;; *) fail "PUT WebDAV com token web devolveu HTTP $PUT_CODE";; esac
EXPECTED="$(sha256sum "$WORK/subida.txt" | cut -d' ' -f1)"
GOT="$(curl -s "$BASE/raw/via-token-web.txt" -H "$USER_HDR" | sha256sum | cut -d' ' -f1)"
[ "$EXPECTED" = "$GOT" ] || fail "sha256 do arquivo via token ($GOT) difere do enviado ($EXPECTED)"
echo "   arquivo no servidor, sha256=$EXPECTED"

echo "== 6. administração com identidade de token é recusada =="
for METODO in GET POST DELETE; do
    ALVO="$BASE/api/service-tokens"
    [ "$METODO" = "DELETE" ] && ALVO="$ALVO/qualquer"
    CODE="$(curl -s -X "$METODO" "$ALVO" \
        -H "Authorization: Bearer $SEED_TOKEN" \
        -H 'Content-Type: application/json' \
        -d '{"name":"cunhado"}' -o /dev/null -w '%{http_code}')"
    [ "$CODE" = "403" ] || fail "$METODO de administração com token devolveu HTTP $CODE (esperado 403)"
done
echo "   GET/POST/DELETE com Bearer de serviço: 403"

echo "== 5. revogar pela web: o uso seguinte é 401 =="
REVOKE_CODE="$(curl -s -X DELETE "$BASE/api/service-tokens/$WEB_ID" \
    -H "$USER_HDR" -o /dev/null -w '%{http_code}')"
[ "$REVOKE_CODE" = "200" ] || fail "revogação web devolveu HTTP $REVOKE_CODE"
USE_CODE="$(curl -s -u "lumen:$WEB_TOKEN" -T "$WORK/subida.txt" \
    "$BASE/dav/outra.txt" -o /dev/null -w '%{http_code}')"
[ "$USE_CODE" = "401" ] || fail "uso do token revogado devolveu HTTP $USE_CODE (esperado 401)"
echo "   token revogado recusado com 401"

echo "== 7. recarregar não expõe token em claro =="
PAGE2="$(curl -s "$BASE/tokens" -H "$USER_HDR")"
LIST2="$(curl -s "$BASE/api/service-tokens" -H "$USER_HDR")"
echo "$PAGE2" | grep -q "$WEB_TOKEN" && fail "página recarregada expõe o token web"
echo "$LIST2" | grep -q "$WEB_TOKEN" && fail "listagem recarregada expõe o token web"
echo "$LIST2" | grep -q '"revoked":true' || fail "listagem não marca o token como revogado"

echo "== encerrando o servidor pra conferir a volta da loja única =="
kill "$SERVER_PID" 2>/dev/null || true
wait "$SERVER_PID" 2>/dev/null || true
SERVER_PID=""

echo "== 4. a CLI lista o token criado na web =="
CLI_LIST="$(./target/debug/mocambo list-service-tokens --user lumen)"
echo "$CLI_LIST" | grep -q '"web-rw"' || fail "CLI não lista o token criado na web"
echo "$CLI_LIST" | grep -q "$WEB_TOKEN" && fail "CLI vazou o token em claro na listagem"
echo "$CLI_LIST" | grep -q "$SEED_TOKEN" && fail "CLI vazou o token semente na listagem"

echo "E2E-TOKENS OK: criar/listar/revogar na web, loja única nos dois sentidos, Basic+WebDAV sha256=$EXPECTED, revogado=401, administração com token=403, nada em claro no reload."
