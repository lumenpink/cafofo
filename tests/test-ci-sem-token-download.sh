#!/bin/bash
# Contrato do ticket #83: nenhum workflow escreve credentials.toml com
# token — os jobs deste repo só baixam crates do registro da Gambi
# (auth-required: false); token é só para publish/push, que a CI não
# faz (desenho do #99/gossnab#111: a CI não publica; quem entrega é o
# Kombinat). A configuração do registro (config.toml com a URL)
# permanece. Desde o #99 o workflow único é o do GitHub.
set -eo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKFLOWS_DIR="${ROOT_DIR}/.github/workflows"

echo "=== [TEST] CI sem token de download (mocambo#83) ==="

audit_workflow_file() {
    local file="$1"
    # Escrita de credentials.toml em qualquer forma é proibida aqui
    # (linhas de comentário não contam).
    if grep -vE '^[[:space:]]*#' "$file" | grep -nE 'credentials\.toml'; then
        return 1
    fi
    return 0
}

FAILED=0

for wf in "${WORKFLOWS_DIR}"/*.yml "${WORKFLOWS_DIR}"/*.yaml; do
    [ -f "$wf" ] || continue
    if ! audit_workflow_file "$wf"; then
        echo "  [FAIL] $(basename "$wf") escreve credentials.toml"
        FAILED=1
    else
        echo "  [PASS] $(basename "$wf") sem credentials.toml"
    fi
done

# A configuração do registro (URL do índice) precisa continuar presente.
if ! grep -q 'registries.gambi' "${WORKFLOWS_DIR}/ci.yml"; then
    echo "  [FAIL] ci.yml perdeu a configuração do registro Gambi"
    FAILED=1
else
    echo "  [PASS] ci.yml mantém a configuração do registro Gambi"
fi

if [ $FAILED -ne 0 ]; then
    echo "❌ [RED TEST] Auditoria falhou: token de download presente na CI."
    exit 1
fi

echo "=== [MUTATION] Testes de Mutação (Sensibilidade a credentials.toml) ==="
TMP_MUTANT=$(mktemp --suffix=.yml)
trap 'rm -f "$TMP_MUTANT"' EXIT

cat << 'EOF' > "$TMP_MUTANT"
name: Mutante Token
on: push
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - run: |
          printf '[registries.gambi]\ntoken = "x"\n' > "$HOME/.cargo/credentials.toml"
EOF

if audit_workflow_file "$TMP_MUTANT" >/dev/null 2>&1; then
    echo "  [FAIL] Mutante não foi detectado!"
    exit 1
else
    echo "  [PASS] Mutante (credentials.toml com token) detectado com sucesso"
fi

echo "✔ [GREEN TEST] Nenhum job de download escreve credentials.toml com token."
