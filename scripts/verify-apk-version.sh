#!/bin/bash
# verify-apk-version.sh — conferência fail-fast da versão canônica (gost#87).
#
# Lê o manifesto do APK gerado (aapt dump badging) e compara:
#   versionName == conteúdo exato de VERSION na raiz do repo
#   versionCode == contador dev da versão canônica (dev.NN); sem contador
#                  dev, o número de commits do histórico (mesma derivação
#                  de scripts/package-apk.sh)
# Divergiu, falha com código ERR_* ruidoso. Sem ferramenta de leitura,
# falha com ERR_APK_TOOL_MISSING — a conferência nunca é pulada em silêncio.
#
# Uso: scripts/verify-apk-version.sh [CAMINHO_DO_APK]
#   APK padrão: site/mocambo.apk
#   AAPT: caminho de um binário aapt/aapt2 alternativo (testes e runners
#   sem SDK no PATH). Sem AAPT e sem aapt no PATH, usa a imagem hermética
#   gost-ci-flutter via docker, quando disponível localmente.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
APK="${1:-$REPO_ROOT/site/mocambo.apk}"

fail() {
    echo "❌ $1" >&2
    exit 1
}

[[ -f "$APK" ]] || fail "ERR_APK_NOT_FOUND: APK não encontrado em $APK"
[[ -f "$REPO_ROOT/VERSION" ]] || fail "ERR_VERSION_NOT_FOUND: VERSION ausente em $REPO_ROOT"

EXPECTED_VERSION="$(tr -d '[:space:]' < "$REPO_ROOT/VERSION")"
EXPECTED_CODE=""
if [[ "$EXPECTED_VERSION" =~ dev\.([0-9]+) ]]; then
    EXPECTED_CODE="${BASH_REMATCH[1]}"
else
    EXPECTED_CODE="$(git -C "$REPO_ROOT" rev-list --count HEAD 2>/dev/null || echo "")"
fi
[[ -n "$EXPECTED_CODE" && "$EXPECTED_CODE" != "0" ]] \
    || fail "ERR_VERSION_CODE_UNDERIVABLE: não foi possível derivar versionCode de $EXPECTED_VERSION"

# --- Extração do badging -------------------------------------------------
BADGING=""
if [[ -n "${AAPT:-}" ]]; then
    BADGING="$("$AAPT" dump badging "$APK" 2>/dev/null | head -n 1 || true)"
elif command -v aapt >/dev/null 2>&1; then
    BADGING="$(aapt dump badging "$APK" 2>/dev/null | head -n 1 || true)"
elif command -v aapt2 >/dev/null 2>&1; then
    BADGING="$(aapt2 dump badging "$APK" 2>/dev/null | head -n 1 || true)"
elif command -v docker >/dev/null 2>&1; then
    for IMG in \
        "gambi.2lp.in/lumen/gost-ci-flutter:latest" \
        "ghcr.io/lumenpink/gost-ci-flutter:latest"; do
        if docker image inspect "$IMG" >/dev/null 2>&1; then
            APK_DIR="$(cd "$(dirname "$APK")" && pwd)"
            APK_NAME="$(basename "$APK")"
            BADGING="$(docker run --rm -v "$APK_DIR:/apk:ro" "$IMG" \
                bash -c 'AAPT_BIN="$(command -v aapt || ls /opt/android-sdk/build-tools/*/aapt 2>/dev/null | head -n 1)"; "$AAPT_BIN" dump badging "/apk/$1"' _ "$APK_NAME" 2>/dev/null | head -n 1 || true)"
            [[ -n "$BADGING" ]] && break
        fi
    done
fi

[[ -n "$BADGING" ]] \
    || fail "ERR_APK_TOOL_MISSING: nenhuma ferramenta para ler o manifesto do APK (aapt/aapt2/imagem gost-ci-flutter); conferência não pode ser pulada (gost#87)"

APK_VERSION_NAME="$(echo "$BADGING" | sed -n "s/.*versionName='\([^']*\)'.*/\1/p")"
APK_VERSION_CODE="$(echo "$BADGING" | sed -n "s/.*versionCode='\([^']*\)'.*/\1/p")"
[[ -n "$APK_VERSION_NAME" && -n "$APK_VERSION_CODE" ]] \
    || fail "ERR_APK_BADGING_UNREADABLE: badging sem versionName/versionCode legíveis: $BADGING"

# --- Conferência -----------------------------------------------------------
if [[ "$APK_VERSION_NAME" != "$EXPECTED_VERSION" ]]; then
    fail "ERR_APK_VERSION_MISMATCH: versionName do APK ('$APK_VERSION_NAME') != VERSION do commit ('$EXPECTED_VERSION') — proibido carimbo divergente (gost#87)"
fi
if [[ "$APK_VERSION_CODE" != "$EXPECTED_CODE" ]]; then
    fail "ERR_APK_VERSION_CODE_MISMATCH: versionCode do APK ('$APK_VERSION_CODE') != contador dev da versão canônica ('$EXPECTED_CODE') (gost#87)"
fi

echo "✓ Versão canônica conferida: versionName=$APK_VERSION_NAME versionCode=$APK_VERSION_CODE (VERSION do commit)"
