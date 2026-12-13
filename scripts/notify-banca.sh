#!/bin/bash
# mocambo#85: publica os binários puros da CLI no storage público da
# Banca (bucket R2) e emite o repository_dispatch `release-published`
# para lumen/banca, no formato que scripts/banca_pipeline.py consome.
#
# Uso:
#   scripts/notify-banca.sh --dir dist/packages --channel nightly \
#       --version 0.3.0-dev.20261213.abcdef0 --commit abcdef0 \
#       [--upload] [--dispatch] [--dry-run]
#
# Sem --upload/--dispatch, só monta e imprime o payload (client_payload).
# --upload:   wrangler r2 object put de cada binário puro e do seu
#             `<arquivo>.sha256` em twolp-bucket/downloads/mocambo/<canal>/
#             (a auditoria da Banca faz HEAD no artefato e no .sha256).
# --dispatch: POST /api/v1/repos/lumen/banca/dispatches com
#             event_type=release-published (token em $BANCA_DISPATCH_TOKEN,
#             padrão $GIT_2LP_TOKEN).
set -eo pipefail

DIR=""
CHANNEL=""
VERSION=""
COMMIT=""
DO_UPLOAD=0
DO_DISPATCH=0
DRY_RUN=0
FORGE_BASE="${FORGE_BASE:-https://gambi.2lp.in}"
BUCKET="${BANCA_BUCKET:-twolp-bucket}"

while [ $# -gt 0 ]; do
    case "$1" in
        --dir) DIR="$2"; shift 2 ;;
        --channel) CHANNEL="$2"; shift 2 ;;
        --version) VERSION="$2"; shift 2 ;;
        --commit) COMMIT="$2"; shift 2 ;;
        --upload) DO_UPLOAD=1; shift ;;
        --dispatch) DO_DISPATCH=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        *) echo "argumento desconhecido: $1" >&2; exit 2 ;;
    esac
done

[ -n "$DIR" ] && [ -n "$CHANNEL" ] && [ -n "$VERSION" ] || {
    echo "uso: notify-banca.sh --dir DIR --channel CANAL --version VERSAO [--commit SHA] [--upload] [--dispatch] [--dry-run]" >&2
    exit 2
}

# Plataforma do contrato v1 -> target do catálogo unificado da Banca.
target_for() {
    case "$1" in
        linux-amd64) echo "linux-x86_64" ;;
        linux-arm64) echo "linux-arm64" ;;
        windows-amd64) echo "windows-x86_64" ;;
        *) return 1 ;;
    esac
}

ASSETS_JSON=""
FIRST=1
for PLATFORM in linux-amd64 linux-arm64 windows-amd64; do
    FILE="${DIR}/mocambo-${VERSION}-${PLATFORM}"
    [ -f "$FILE" ] || continue
    TARGET="$(target_for "$PLATFORM")"
    SHA="$(sha256sum "$FILE" | awk '{print $1}')"
    SIZE="$(stat -c%s "$FILE")"
    NAME="$(basename "$FILE")"

    if [ $DO_UPLOAD -eq 1 ]; then
        if [ $DRY_RUN -eq 1 ]; then
            echo "[dry-run] put ${BUCKET}/downloads/mocambo/${CHANNEL}/${NAME}"
            echo "[dry-run] put ${BUCKET}/downloads/mocambo/${CHANNEL}/${NAME}.sha256"
        else
            npx wrangler r2 object put "${BUCKET}/downloads/mocambo/${CHANNEL}/${NAME}" \
                --file="$FILE" --remote
            TMP_SHA="$(mktemp)"
            printf '%s  %s\n' "$SHA" "$NAME" > "$TMP_SHA"
            npx wrangler r2 object put "${BUCKET}/downloads/mocambo/${CHANNEL}/${NAME}.sha256" \
                --file="$TMP_SHA" --remote
            rm -f "$TMP_SHA"
        fi
    fi

    [ $FIRST -eq 1 ] || ASSETS_JSON="${ASSETS_JSON},"
    FIRST=0
    ASSETS_JSON="${ASSETS_JSON}{\"target\":\"${TARGET}\",\"type\":\"binary\",\"format\":\"raw\",\"filename\":\"${NAME}\",\"sha256\":\"${SHA}\",\"size\":${SIZE}}"
done

if [ $FIRST -eq 1 ]; then
    echo "nenhum binário puro mocambo-${VERSION}-* encontrado em ${DIR}" >&2
    exit 1
fi

PAYLOAD="{\"app\":\"mocambo\",\"channel\":\"${CHANNEL}\",\"version\":\"${VERSION}\",\"commit\":\"${COMMIT}\",\"repo_slug\":\"lumen/mocambo\",\"run_id\":\"${GITHUB_RUN_ID:-}\",\"assets\":[${ASSETS_JSON}]}"

if [ $DO_DISPATCH -eq 1 ]; then
    TOKEN="${BANCA_DISPATCH_TOKEN:-${GIT_2LP_TOKEN:-}}"
    if [ $DRY_RUN -eq 0 ] && [ -z "$TOKEN" ]; then
        echo "token de dispatch ausente (BANCA_DISPATCH_TOKEN/GIT_2LP_TOKEN)" >&2
        exit 1
    fi
    BODY="{\"event_type\":\"release-published\",\"client_payload\":${PAYLOAD}}"
    if [ $DRY_RUN -eq 1 ]; then
        echo "[dry-run] POST ${FORGE_BASE}/api/v1/repos/lumen/banca/dispatches"
        echo "$BODY"
    else
        curl -sf -X POST "${FORGE_BASE}/api/v1/repos/lumen/banca/dispatches" \
            -H "Authorization: token ${TOKEN}" \
            -H "Content-Type: application/json" \
            -d "$BODY"
        echo "✔ dispatch release-published enviado para lumen/banca (${CHANNEL} ${VERSION})"
    fi
else
    echo "$PAYLOAD"
fi
