#!/bin/bash
# Contrato do ticket #85: o deploy-banca publica os binários puros no
# storage da Banca e emite o repository_dispatch release-published.
set -eo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CI_YML="${ROOT_DIR}/.forgejo/workflows/ci.yml"
SCRIPT="${ROOT_DIR}/scripts/notify-banca.sh"

echo "=== [TEST] deploy-banca -> Banca release-published (mocambo#85) ==="
FAILED=0

check_grep() {
    local desc="$1" pattern="$2" file="$3"
    if grep -qE "$pattern" "$file"; then
        echo "  [PASS] $desc"
    else
        echo "  [FAIL] $desc"
        FAILED=1
    fi
}

# 1. Fiação do workflow
check_grep "ci.yml chama notify-banca.sh no deploy-banca" 'notify-banca\.sh' "$CI_YML"
check_grep "passo usa --upload --dispatch" '\-\-upload \-\-dispatch' "$CI_YML"
check_grep "passo expõe CLOUDFLARE_API_TOKEN" 'CLOUDFLARE_API_TOKEN' "$CI_YML"

# 2. Script existe e é executável
if [ -x "$SCRIPT" ]; then
    echo "  [PASS] scripts/notify-banca.sh executável"
else
    echo "  [FAIL] scripts/notify-banca.sh ausente ou não executável"
    FAILED=1
fi

# 3. Comportamento do script contra um dist fictício
if [ -x "$SCRIPT" ]; then
    TMPD=$(mktemp -d)
    trap 'rm -rf "$TMPD"' EXIT
    mkdir -p "$TMPD/dist"
    printf 'binario-linux-amd64' > "$TMPD/dist/mocambo-9.9.9-linux-amd64"
    printf 'binario-linux-arm64!!' > "$TMPD/dist/mocambo-9.9.9-linux-arm64"
    printf 'binario-win' > "$TMPD/dist/mocambo-9.9.9-windows-amd64"
    # Arquivos que NÃO são binários puros não podem entrar no payload.
    printf 'tarball' > "$TMPD/dist/mocambo-9.9.9-linux-amd64.tar.gz"

    PAYLOAD="$("$SCRIPT" --dir "$TMPD/dist" --channel nightly --version 9.9.9 --commit abc1234)"

    TMPD="$TMPD" PAYLOAD="$PAYLOAD" python3 - <<'PYEOF'
import hashlib, json, os
from pathlib import Path

p = json.loads(os.environ["PAYLOAD"])
assert p["app"] == "mocambo", p
assert p["channel"] == "nightly", p
assert p["version"] == "9.9.9", p
assert p["commit"] == "abc1234", p
assert p["repo_slug"] == "lumen/mocambo", p
assets = {a["target"]: a for a in p["assets"]}
assert set(assets) == {"linux-x86_64", "linux-arm64", "windows-x86_64"}, assets
dist = Path(os.environ["TMPD"]) / "dist"
for a in assets.values():
    assert a["type"] == "binary" and a["format"] == "raw", a
    raw = (dist / a["filename"]).read_bytes()
    assert a["sha256"] == hashlib.sha256(raw).hexdigest(), a
    assert a["size"] == len(raw), a
print("  [PASS] payload com 3 binários puros, sha256/size conferidos")
PYEOF

    # Dry-run de upload + dispatch mostra os puts e o POST sem executar.
    DRY="$("$SCRIPT" --dir "$TMPD/dist" --channel nightly --version 9.9.9 \
        --commit abc1234 --upload --dispatch --dry-run)"
    echo "$DRY" | grep -q 'twolp-bucket/downloads/mocambo/nightly/mocambo-9.9.9-linux-amd64' \
        && echo "  [PASS] dry-run upload aponta para o bucket/canal certos" \
        || { echo "  [FAIL] dry-run upload"; FAILED=1; }
    echo "$DRY" | grep -q 'mocambo-9.9.9-linux-amd64.sha256' \
        && echo "  [PASS] dry-run upload inclui o .sha256" \
        || { echo "  [FAIL] dry-run sem .sha256"; FAILED=1; }
    echo "$DRY" | grep -q 'release-published' \
        && echo "  [PASS] dry-run dispatch com event_type release-published" \
        || { echo "  [FAIL] dry-run dispatch"; FAILED=1; }

    # Sem binário puro, o script falha em vez de despachar payload vazio.
    mkdir -p "$TMPD/vazio"
    if "$SCRIPT" --dir "$TMPD/vazio" --channel nightly --version 9.9.9 >/dev/null 2>&1; then
        echo "  [FAIL] script aceitou dist sem binários puros"
        FAILED=1
    else
        echo "  [PASS] dist vazio -> exit != 0"
    fi
fi

if [ $FAILED -ne 0 ]; then
    echo "❌ [RED TEST] Contrato do #85 falhou."
    exit 1
fi
echo "✔ [GREEN TEST] deploy-banca publica no storage e despacha release-published."
