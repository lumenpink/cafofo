#!/usr/bin/env bash
# Prova ponta-a-ponta do sync do app Android (#97): sobe o servidor
# Mocambo real, local, com o espaço vazio, e roda o teste de
# integração do app (mobile/test/sync_e2e_test.dart) com scanner,
# fila e sync reais falando HTTP com ele. O teste confere os itens
# NO servidor (listagem /api/files e check por hash).
#
# Critério (Lumen, 2026-12-21): conserto de sync só está provado
# com a fila rodando de verdade e os itens pousados no servidor.
# Contrato: docs/dev/sync-do-app.md.
#
# Pré-requisitos: cargo (servidor) e flutter (app) no PATH.
set -euo pipefail

cd "$(dirname "$0")/.."

PORT="${MOCAMBO_E2E_PORT:-8917}"
BASE_URL="http://127.0.0.1:${PORT}"
DATA_DIR="$(mktemp -d "${TMPDIR:-/tmp}/mocambo-e2e.XXXXXX")"

cargo build --bin mocambo

MOCAMBO_DATA_DIR="${DATA_DIR}/storage" \
MOCAMBO_DB_PATH="${DATA_DIR}/mocambo.db" \
MOCAMBO_BIND_ADDR="127.0.0.1:${PORT}" \
  ./target/debug/mocambo &
SERVER_PID=$!
cleanup() {
  kill "${SERVER_PID}" 2>/dev/null || true
  rm -rf "${DATA_DIR}"
}
trap cleanup EXIT

for _ in $(seq 1 50); do
  if curl -sf "${BASE_URL}/health" >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done
curl -sf "${BASE_URL}/health" >/dev/null

cd mobile
MOCAMBO_E2E_BASE_URL="${BASE_URL}" flutter test test/sync_e2e_test.dart
