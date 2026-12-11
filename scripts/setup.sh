#!/bin/sh
# Primeira instalação. Confere o que falta e, só com a sua autorização, instala.
#   scripts/setup.sh              confere e pergunta antes de instalar qualquer coisa
#   scripts/setup.sh --yes        não pergunta (instala Rust, a ferramenta openidea-plugin e a ponte do Chrome)
#   scripts/setup.sh --bridge     inclui a ponte e a extensão do Chrome
set -eu
. "$(dirname "$0")/lib.sh"
cd "$RAIZ"
SIM=0; PONTE_CHROME=0
for a in "$@"; do case "$a" in --yes) SIM=1;; --bridge) PONTE_CHROME=1;; esac; done

pergunta() {
  [ "$SIM" = 1 ] && return 0
  printf '  ? %s [s/N] ' "$1"; read -r r; [ "$r" = "s" ] || [ "$r" = "S" ]
}

titulo "Ferramentas"
if ! command -v cargo >/dev/null 2>&1; then
  falha "Rust não encontrado"
  if pergunta "Instalar o Rust (rustup, em ~/.cargo, com o alvo wasm32-wasip2)?"; then
    curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path -t wasm32-wasip2
    . "$HOME/.cargo/env" 2>/dev/null || true
  else exit 1; fi
else ok "Rust: $(cargo --version)"; fi
rustup target list --installed 2>/dev/null | grep -q wasm32-wasip2 && ok "alvo wasm32-wasip2" || { aviso "faltando o alvo wasm32-wasip2"; pergunta "Instalar?" && rustup target add wasm32-wasip2; }

TAG=$(sed -n 's/.*tag = "\(v[0-9.]*\)".*/\1/p' Cargo.toml | head -1)
if ! command -v openidea-plugin >/dev/null 2>&1; then
  falha "openidea-plugin não encontrado"
  if pergunta "Compilar e instalar a ferramenta openidea-plugin ($TAG)? Leva uns 10 a 20 minutos."; then
    cargo install --locked --git https://github.com/l0ng-ai/openidea --tag "$TAG" ide-host --bin openidea-plugin
  else exit 1; fi
else ok "$(openidea-plugin --version)"; fi
command -v node >/dev/null 2>&1 && ok "node: $(node --version)" || aviso "node não encontrado: a ponte do Chrome precisa dele (brew install node)"

"$RAIZ/scripts/build.sh"

if [ "$PONTE_CHROME" = 1 ]; then
  titulo "Ponte e extensão do Chrome"
  if pergunta "Registrar a ponte local no Chrome (escreve um arquivo em ~/Library/Application Support/Google/Chrome/NativeMessagingHosts)?"; then
    "$RAIZ/bridge/install.sh"
    echo
    aviso "Falta um passo manual: em chrome://extensions, ligue o Modo do desenvolvedor e use 'Carregar sem compactação' em:"
    echo "      $RAIZ/bridge/extension"
  fi
fi
echo; ok "setup terminado. Veja o estado com: scripts/status.sh"
