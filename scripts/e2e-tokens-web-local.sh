#!/usr/bin/env bash
# Prova ponta-a-ponta dos tokens de serviço pós-#125: a crate
# cara-cracha (módulo tokens) como implementação, sobre o
# servidor Mocambo real (contrato em
# docs/dev/tokens-de-servico-web.md).
#
# Sobe o servidor com MOCAMBO_REQUIRE_AUTH=1 e a identidade
# humana simulada como em produção: o cabeçalho Remote-User
# chega a partir do loopback, que a configuração padrão já
# trata como proxy confiável — é assim que esta bancada simula
# a Authelia (em produção quem injeta o Remote-User é a
# Authelia, atrás do Caddy).
#
# Exercita o aceite do #125:
#   1. token LEGADO (linha direta na tabela service_tokens do
#      #49/#110, hash de um valor conhecido, escopo rw e grupo)
#      autentica depois do boot — migração zero — e aparece na
#      listagem da API já na loja da crate;
#   2. criar token rw pela API da crate (nome/escopos/
#      validade_dias), exibido uma única vez;
#   3. o token novo autentica WebDAV como senha Basic
#      (usuária:token) e o arquivo confere no servidor (sha256);
#   4. a listagem da API mostra o token novo, o legado migrado
#      e o criado pela CLI; a CLI lista o criado na web (loja
#      única nos dois sentidos);
#   5. GET /api/service-tokens/catalog responde o catálogo do
#      Mocambo e os ids conferem com os escopos da criação;
#   6. revogar o token novo pela API: o uso seguinte é 401;
#      revogar o da CLI pela CLI: idem (conferido após restart);
#   7. rotas de gestão com identidade de token de serviço são
#      recusadas (403) — token não gerencia token;
#   8. a página /tokens é a da crate e nenhuma listagem expõe
#      token em claro; o legado segue válido após o restart
#      (migração idempotente, sem duplicar nem ressuscitar).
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

start_server() {
    MOCAMBO_BIND_ADDR="127.0.0.1:$PORT" \
    MOCAMBO_REQUIRE_AUTH=1 \
        ./target/debug/mocambo > "$WORK/server.log" 2>&1 &
    SERVER_PID=$!
    for i in $(seq 1 30); do
        if curl -s "$BASE/health" > /dev/null 2>&1; then return 0; fi
        sleep 0.5
        if [ "$i" = "30" ]; then fail "servidor não subiu (log: $WORK/server.log)"; fi
    done
}

stop_server() {
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
    SERVER_PID=""
}

export MOCAMBO_DATA_DIR="$WORK/data"
export MOCAMBO_DB_PATH="$WORK/db.sqlite"
mkdir -p "$MOCAMBO_DATA_DIR"

echo "== build do servidor =="
cargo build --bin mocambo 2>&1 | tail -1

echo "== 1. semeando um token LEGADO direto na tabela do #49/#110 =="
LEGACY_TOKEN="moca_svc_legado0123456789abcdef0123456789abcdef0123456789abcd"
python3 - "$MOCAMBO_DB_PATH" "$LEGACY_TOKEN" <<'PYEOF'
import hashlib, sqlite3, sys, time
db_path, claro = sys.argv[1], sys.argv[2]
agora = int(time.time())
conn = sqlite3.connect(db_path)
conn.executescript("""
CREATE TABLE service_tokens (
    id TEXT PRIMARY KEY, user_id TEXT NOT NULL, name TEXT NOT NULL,
    scope TEXT NOT NULL, groups TEXT NOT NULL DEFAULT '',
    token_hash TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL, revoked INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE service_token_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT, token_id TEXT NOT NULL,
    route TEXT NOT NULL, target TEXT, created_at INTEGER NOT NULL
);
""")
conn.execute(
    "INSERT INTO service_tokens VALUES ('legado1','lumen','legado','rw','leitoras',?,?,?,0)",
    (hashlib.sha256(claro.encode()).hexdigest(), agora - 1000, agora + 86400),
)
conn.commit()
conn.close()
print("   linha legada gravada (id legado1, escopo rw, grupo leitoras)")
PYEOF

echo "== subindo o servidor (a migração roda na abertura) =="
start_server
echo "== servidor no ar em $BASE =="

echo "== 1. o token legado autentica e aparece na loja da crate =="
printf 'conteúdo que subiu com o token legado migrado\n' > "$WORK/legado.txt"
PUT_CODE="$(curl -s -u "lumen:$LEGACY_TOKEN" -T "$WORK/legado.txt" \
    "$BASE/dav/via-legado.txt" -o /dev/null -w '%{http_code}')"
case "$PUT_CODE" in 2*) ;; *) fail "PUT WebDAV com token legado devolveu HTTP $PUT_CODE (migração zero falhou)";; esac
LIST="$(curl -s "$BASE/api/service-tokens" -H "$USER_HDR")"
echo "$LIST" | grep -q '"nome":"legado"' || fail "listagem da API sem o token legado migrado"
echo "$LIST" | grep -q '"leitoras"' || fail "listagem sem o grupo do legado (restrição tipo grupo)"
echo "   legado migrado autentica (PUT $PUT_CODE) e lista com o grupo"

echo "== token semeado pela CLI (loja da crate, mesmo arquivo) =="
SEED_JSON="$(./target/debug/mocambo create-service-token --user lumen --name semente-cli --scope rw)"
SEED_TOKEN="$(json_get "$SEED_JSON" "d['token']")"
SEED_ID="$(json_get "$SEED_JSON" "d['id']")"
[ -n "$SEED_TOKEN" ] || fail "CLI não devolveu o token semente"
echo "   token semente criado (id $SEED_ID)"

echo "== 2. criar token rw pela API da crate =="
CREATE_CODE="$(curl -s -X POST "$BASE/api/service-tokens" \
    -H "$USER_HDR" -H 'Content-Type: application/json' \
    -d '{"nome":"web-rw","escopos":["rw"],"validade_dias":30}' \
    -o "$WORK/created.json" -w '%{http_code}')"
[ "$CREATE_CODE" = "201" ] || fail "criação web devolveu HTTP $CREATE_CODE: $(cat "$WORK/created.json")"
WEB_TOKEN="$(json_get "$(cat "$WORK/created.json")" "d['token']")"
WEB_ID="$(json_get "$(cat "$WORK/created.json")" "d['id']")"
case "$WEB_TOKEN" in moca_svc_*) ;; *) fail "token web fora do formato: $WEB_TOKEN";; esac
echo "   token web criado (id $WEB_ID)"

echo "== 8. a página de tokens é a da crate, com aviso de exibição única =="
PAGE="$(curl -s "$BASE/tokens" -H "$USER_HDR")"
echo "$PAGE" | grep -q 'Tokens de serviço' || fail "página /tokens sem o título"
echo "$PAGE" | grep -q 'não será exibido de novo' || fail "página sem o aviso de exibição única"
echo "$PAGE" | grep -q 'value="rw"' || fail "página sem os escopos do catálogo"

echo "== 5. o catálogo responde e confere com os escopos reais =="
CATALOG="$(curl -s "$BASE/api/service-tokens/catalog" -H "$USER_HDR")"
echo "$CATALOG" | grep -q '"service":"mocambo"' || fail "catálogo sem o serviço mocambo"
echo "$CATALOG" | grep -q '"id":"read"' || fail "catálogo sem o escopo read"
echo "$CATALOG" | grep -q '"id":"rw"' || fail "catálogo sem o escopo rw"
echo "$CATALOG" | grep -q '"risco":"escrita"' || fail "catálogo sem o risco do rw"

echo "== 4. listagem da API: novo, legado e o da CLI, só metadados =="
LIST="$(curl -s "$BASE/api/service-tokens" -H "$USER_HDR")"
echo "$LIST" | grep -q '"nome":"web-rw"' || fail "listagem sem o token web"
echo "$LIST" | grep -q '"nome":"semente-cli"' || fail "listagem sem o token da CLI (loja única)"
echo "$LIST" | grep -q "$WEB_TOKEN" && fail "listagem vazou o token web em claro"
echo "$LIST" | grep -q "$SEED_TOKEN" && fail "listagem vazou o token semente em claro"
echo "$LIST" | grep -q "$LEGACY_TOKEN" && fail "listagem vazou o token legado em claro"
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

echo "== 7. gestão com identidade de token é recusada =="
for METODO in GET POST DELETE; do
    ALVO="$BASE/api/service-tokens"
    [ "$METODO" = "DELETE" ] && ALVO="$ALVO/qualquer"
    CODE="$(curl -s -X "$METODO" "$ALVO" \
        -H "Authorization: Bearer $SEED_TOKEN" \
        -H 'Content-Type: application/json' \
        -d '{"nome":"cunhado","escopos":["read"],"validade_dias":30}' -o /dev/null -w '%{http_code}')"
    [ "$CODE" = "403" ] || fail "$METODO de gestão com token devolveu HTTP $CODE (esperado 403)"
done
echo "   GET/POST/DELETE com Bearer de serviço: 403"

echo "== 6a. revogar o token web pela API: o uso seguinte é 401 =="
REVOKE_CODE="$(curl -s -X DELETE "$BASE/api/service-tokens/$WEB_ID" \
    -H "$USER_HDR" -o /dev/null -w '%{http_code}')"
[ "$REVOKE_CODE" = "200" ] || fail "revogação web devolveu HTTP $REVOKE_CODE"
USE_CODE="$(curl -s -u "lumen:$WEB_TOKEN" -T "$WORK/subida.txt" \
    "$BASE/dav/outra.txt" -o /dev/null -w '%{http_code}')"
[ "$USE_CODE" = "401" ] || fail "uso do token revogado devolveu HTTP $USE_CODE (esperado 401)"
echo "   token revogado recusado com 401"

echo "== 8. recarregar não expõe token em claro =="
LIST2="$(curl -s "$BASE/api/service-tokens" -H "$USER_HDR")"
echo "$LIST2" | grep -q "$WEB_TOKEN" && fail "listagem recarregada expõe o token web"
echo "$LIST2" | grep -q '"revogado":true' || fail "listagem não marca o token como revogado"

echo "== encerrando pra conferir a volta da loja única e revogar pela CLI =="
stop_server

echo "== 4. a CLI lista o token criado na web e o legado =="
CLI_LIST="$(./target/debug/mocambo list-service-tokens --user lumen)"
echo "$CLI_LIST" | grep -q '"web-rw"' || fail "CLI não lista o token criado na web"
echo "$CLI_LIST" | grep -q '"legado"' || fail "CLI não lista o token legado migrado"
echo "$CLI_LIST" | grep -q "$WEB_TOKEN" && fail "CLI vazou o token em claro na listagem"

echo "== 6b. revogar o token da CLI pela CLI =="
./target/debug/mocambo revoke-service-token --user lumen --id "$SEED_ID" > /dev/null \
    || fail "CLI não revogou o token semente"

echo "== restart: revogado pela CLI é 401 e o legado segue válido =="
start_server
USE_CODE="$(curl -s -u "lumen:$SEED_TOKEN" -T "$WORK/subida.txt" \
    "$BASE/dav/outra.txt" -o /dev/null -w '%{http_code}')"
[ "$USE_CODE" = "401" ] || fail "uso do token revogado pela CLI devolveu HTTP $USE_CODE (esperado 401)"
PUT_CODE="$(curl -s -u "lumen:$LEGACY_TOKEN" -T "$WORK/legado.txt" \
    "$BASE/dav/via-legado-2.txt" -o /dev/null -w '%{http_code}')"
case "$PUT_CODE" in 2*) ;; *) fail "token legado parou de autenticar após o restart (HTTP $PUT_CODE)";; esac
LIST3="$(curl -s "$BASE/api/service-tokens" -H "$USER_HDR")"
TOTAL="$(json_get "$LIST3" "len(d)")"
[ "$TOTAL" = "3" ] || fail "listagem após restart tem $TOTAL tokens (esperado 3: legado, semente, web)"
stop_server

echo "E2E-TOKENS OK: migração zero do legado (grupo preservado), criar/listar/revogar pela crate, catálogo conferido, loja única nos dois sentidos, Basic+WebDAV sha256=$EXPECTED, revogados=401 (API e CLI), gestão com token=403, nada em claro."
