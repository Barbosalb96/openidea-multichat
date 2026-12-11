#!/bin/sh
# Desfaz a instalação: desvincula o plugin do OpenIDEA e remove o registro da ponte no Chrome.
# NÃO apaga o código, o Rust, a extensão do Chrome (remova em chrome://extensions) nem as conversas guardadas no IDE.
set -eu
. "$(dirname "$0")/lib.sh"
cd "$RAIZ"
titulo "Desfazendo"
openidea-plugin unlink . 2>/dev/null && ok "plugin desvinculado do OpenIDEA" || aviso "o plugin já não estava vinculado"
"$RAIZ/bridge/install.sh" --uninstall && ok "ponte removida do Chrome" || true
[ -x "$RAIZ/bridge/autostart.sh" ] && "$RAIZ/bridge/autostart.sh" off >/dev/null 2>&1 && ok "início automático do Chrome desligado" || true
echo
aviso "Para terminar: remova a extensão 'Multi Chat Bridge' em chrome://extensions."
