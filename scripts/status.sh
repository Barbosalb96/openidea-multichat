#!/bin/sh
# Diagnóstico de tudo: plugin, permissões, ponte local, extensão e logs. Só lê; não muda nada.
. "$(dirname "$0")/lib.sh"

titulo "Plugin Multi Chat"
V=$(versao_do_plugin)
ok "versão no código: $V"
if command -v openidea-plugin >/dev/null 2>&1; then
  if openidea-plugin links 2>/dev/null | grep -q "lucas.multichat"; then ok "vinculado ao OpenIDEA"; else falha "NÃO está vinculado: rode scripts/build.sh"; fi
else
  falha "openidea-plugin não está instalado: rode scripts/setup.sh"
fi
[ -f "$RAIZ/dist/plugin.wasm" ] && ok "dist/plugin.wasm existe ($(du -h "$RAIZ/dist/plugin.wasm" | cut -f1))" || falha "dist/plugin.wasm não existe: rode scripts/build.sh"

titulo "Permissões (o que o OpenIDEA já liberou)"
python3 - "$RAIZ" "$DADOS_IDE" <<'PY'
import json, os, sys
raiz, dados = sys.argv[1], sys.argv[2]
try:
    import tomllib
    m = tomllib.load(open(os.path.join(raiz, "plugin.toml"), "rb"))
except Exception as e:
    print("  ! não consegui ler plugin.toml:", e); sys.exit(0)
pedidas = set(m.get("capabilities", {}).get("required", [])) | set(m.get("capabilities", {}).get("optional", []))
try:
    grants = json.load(open(os.path.join(dados, "plugins", "grants.json")))
except Exception:
    print("  ! o OpenIDEA ainda não registrou permissões (abra Settings > Plugins)"); sys.exit(0)
achado = []
def walk(x):
    if isinstance(x, list):
        for i in x: walk(i)
    elif isinstance(x, dict):
        if x.get("pluginId") == "lucas.multichat": achado.append(x)
        for v in x.values(): walk(v)
walk(grants)
if not achado:
    print("  ! o plugin ainda não aparece nas permissões: abra Settings > Plugins e autorize o Multi Chat"); sys.exit(0)
g = achado[-1]
print(f"  \033[32m✔\033[0m versão autorizada no OpenIDEA: {g.get('version')} (no código: {m['version']})")
if g.get("version") != m["version"]:
    print("  \033[33m!\033[0m versões diferentes: em Settings > Plugins, clique em Reload from disk e autorize")
faltam = sorted(c for c in pedidas if c not in g.get("granted", []))
if faltam:
    print("  \033[33m!\033[0m permissões ainda NÃO liberadas:", ", ".join(faltam))
    print("      (em Settings > Plugins > Multi Chat > Review Permissions)")
else:
    print("  \033[32m✔\033[0m todas as permissões pedidas estão liberadas")
PY

titulo "Ponte local e extensão do Chrome"
MANIFESTO="$HOME/Library/Application Support/Google/Chrome/NativeMessagingHosts/com.multichat.relay.json"
[ -f "$MANIFESTO" ] && ok "ponte registrada no Chrome" || falha "ponte NÃO registrada: rode bridge/install.sh"
command -v node >/dev/null 2>&1 && ok "node: $(command -v node)" || falha "node não encontrado (brew install node)"
RESP=$(curl -s -m 2 -H "X-Multichat-Client: plugin" "$PONTE/ping" 2>/dev/null)
if [ -n "$RESP" ]; then
  ok "ponte respondendo em $PONTE"
  case "$RESP" in *'"extension":true'*) ok "a extensão do Chrome está conectada";; *) falha "a ponte está de pé, mas a extensão não se apresentou (abra o Chrome; confira chrome://extensions)";; esac
else
  falha "ponte não responde (o Chrome inicia a ponte junto com a extensão: abra o Chrome e confira a extensão)"
fi
if pgrep -fl "relay/relay.js" >/dev/null 2>&1; then ok "processo da ponte rodando"; else aviso "nenhum processo da ponte rodando agora"; fi

titulo "Últimas linhas do plugin no log do OpenIDEA"
if [ -f "$LOG_IDE" ]; then
  grep "multichat" "$LOG_IDE" | tail -8 | cut -c1-220 || true
  grep -q "multichat" "$LOG_IDE" || echo "  (nenhuma linha do Multi Chat hoje)"
else
  echo "  (sem log de hoje em $LOG_IDE)"
fi
LOG_PONTE="$(node -e "console.log(require('os').tmpdir())" 2>/dev/null)/multichat-relay.log"
titulo "Log da ponte"
[ -f "$LOG_PONTE" ] && grep -v "evil.example" "$LOG_PONTE" | tail -6 | cut -c1-200 || echo "  (vazio)"
echo
