#!/bin/sh
# Ciclo do dia a dia: testa, compila, valida e (re)vincula o plugin ao OpenIDEA. Depois, recarregue o plugin no IDE.
#   scripts/build.sh            testa, compila, valida e revincula
#   scripts/build.sh --bump     antes, sobe a versão de correção (0.3.3 -> 0.3.4): o IDE então pede para revisar o plugin
set -eu
. "$(dirname "$0")/lib.sh"
cd "$RAIZ"

if [ "${1:-}" = "--bump" ]; then
  ATUAL=$(versao_do_plugin)
  NOVA=$(echo "$ATUAL" | awk -F. '{printf "%s.%s.%d", $1, $2, $3+1}')
  sed -i '' "s/^version = \"$ATUAL\"/version = \"$NOVA\"/" plugin.toml Cargo.toml
  ok "versão $ATUAL -> $NOVA"
fi

titulo "1/4 Testes"
cargo test --lib 2>&1 | grep -E "test result|error" || true
cargo test --lib >/dev/null 2>&1 || { falha "os testes falharam: rode 'cargo test --lib' para ver"; exit 1; }
ok "testes passaram"

titulo "2/4 Conferindo o JavaScript"
for f in web/index.html; do
  node -e "const h=require('fs').readFileSync('$f','utf8');const m=h.match(/<script>([\s\S]*)<\/script>/);new Function(m[1]);" && ok "$f"
done
for f in bridge/relay/relay.js bridge/extension/background.js bridge/extension/content.js bridge/extension/modelo.js bridge/extension/popup.js bridge/extension/seletores.js bridge/extension/gemfix.js; do
  node --check "$f" && ok "$f"
done
node scripts/test-bridge.js >/dev/null 2>&1 && ok "testes da ponte (relay e nomes de modelo)" || { falha "os testes da ponte falharam: rode 'node scripts/test-bridge.js'"; exit 1; }
node scripts/test-painel.js >/dev/null 2>&1 && ok "testes do painel (realce, botões e rolagem; pulados sem o Chrome)" || { falha "os testes do painel falharam: rode 'node scripts/test-painel.js'"; exit 1; }
node scripts/test-gemfix-ext.js >/dev/null 2>&1 && ok "testes do gemfix com a extensão (pulados se o gemfix não foi compilado)" || { falha "os testes do gemfix com a extensão falharam: rode 'node scripts/test-gemfix-ext.js'"; exit 1; }

titulo "3/4 Compilando e validando o plugin"
openidea-plugin build 2>&1 | grep -E "lucas.multichat|^ok|error" || true

titulo "4/4 Vinculando ao OpenIDEA"
openidea-plugin unlink . >/dev/null 2>&1 || true
openidea-plugin link . 2>&1 | head -1
echo
ok "pronto: no OpenIDEA, Settings > Plugins > Multi Chat > Reload from disk (ou ⌘⇧A > Reload Plugins)"
