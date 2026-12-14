#!/bin/sh
# Inicia tudo, em ordem: compila o agente gemfix, atualiza o plugin no OpenIDEA, abre o Chrome com a ponte
# do Gemini e, se você passar um projeto Rust, abre a sessão interativa do gemfix nele.
#   scripts/iniciar.sh                        agente + plugin + Chrome/ponte
#   scripts/iniciar.sh ~/meu-projeto-rust     o mesmo e, no fim, abre o gemfix (sessão interativa) nesse projeto
#   scripts/iniciar.sh --sem-plugin           não recompila nem revincula o plugin (mais rápido)
#   scripts/iniciar.sh --sem-chrome           não abre o Chrome nem espera a ponte
# Pode rodar quantas vezes quiser: o que já está de pé é só conferido.
set -eu
. "$(dirname "$0")/lib.sh"
cd "$RAIZ"

PLUGIN=1; CHROME=1; PROJETO=""
for a in "$@"; do
  case "$a" in
    --sem-plugin) PLUGIN=0 ;;
    --sem-chrome) CHROME=0 ;;
    -h|--help) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    -*) falha "opção desconhecida: $a"; exit 2 ;;
    *) PROJETO="$a" ;;
  esac
done
if [ -n "$PROJETO" ] && [ ! -f "$PROJETO/Cargo.toml" ]; then
  falha "$PROJETO não é um projeto Rust (não tem Cargo.toml)"; exit 2
fi

titulo "1/4 Ferramentas"
command -v cargo >/dev/null 2>&1 && ok "Rust: $(cargo --version)" || { falha "Rust não encontrado: rode scripts/setup.sh"; exit 1; }
if [ "$PLUGIN" = 1 ]; then
  command -v openidea-plugin >/dev/null 2>&1 && ok "$(openidea-plugin --version)" || { falha "openidea-plugin não encontrado: rode scripts/setup.sh (ou use --sem-plugin)"; exit 1; }
  command -v node >/dev/null 2>&1 && ok "node: $(node --version)" || { falha "node não encontrado (brew install node)"; exit 1; }
fi

titulo "2/4 Agente gemfix (daemon/)"
( cd daemon && cargo test --quiet >/dev/null 2>&1 ) || { falha "os testes do agente falharam: rode 'cd daemon && cargo test'"; exit 1; }
ok "testes do agente passaram"
( cd daemon && cargo build --release --quiet ) || { falha "o agente não compilou"; exit 1; }
GEMFIX="$RAIZ/daemon/target/release/gemfix"
ok "compilado: $GEMFIX"

titulo "3/4 Plugin no OpenIDEA"
if [ "$PLUGIN" = 1 ]; then
  "$RAIZ/scripts/build.sh" || { falha "a atualização do plugin falhou"; exit 1; }
else
  aviso "pulado (--sem-plugin)"
fi

titulo "4/4 Chrome e ponte do Gemini"
ponte() { curl -s -m 2 -H "X-Multichat-Client: plugin" "$PONTE/ping" 2>/dev/null || true; }
if [ "$CHROME" = 0 ]; then
  aviso "pulado (--sem-chrome)"
else
  MANIFESTO="$HOME/Library/Application Support/Google/Chrome/NativeMessagingHosts/com.multichat.relay.json"
  [ -f "$MANIFESTO" ] || { falha "a ponte não está registrada no Chrome: rode scripts/setup.sh --bridge"; exit 1; }
  case "$(ponte)" in
    *'"extension":true'*) ok "ponte e extensão já estavam de pé" ;;
    *)
      # Abre o Chrome em segundo plano; a extensão sobe a ponte sozinha.
      if pgrep -xq "Google Chrome"; then ok "Chrome já aberto"; else open -g -j -a "Google Chrome"; ok "Chrome aberto em segundo plano"; fi
      i=0; ESTADO=""
      while [ $i -lt 20 ]; do
        ESTADO=$(ponte)
        case "$ESTADO" in *'"extension":true'*) break ;; esac
        sleep 1; i=$((i + 1))
      done
      case "$ESTADO" in
        *'"extension":true'*) ok "ponte respondendo em $PONTE com a extensão conectada" ;;
        "") falha "a ponte não respondeu em 20 s: confira a extensão em chrome://extensions (scripts/status.sh mostra o log)" ;;
        *) falha "a ponte está de pé, mas a extensão não se conectou: abra chrome://extensions e recarregue a Multi Chat Bridge" ;;
      esac
      ;;
  esac
fi

echo
ok "tudo iniciado"
[ "$PLUGIN" = 1 ] && echo "  No OpenIDEA: Settings > Plugins > Multi Chat > Reload from disk (ou ⌘⇧A > Reload Plugins)."
echo "  Estado completo: scripts/status.sh"
echo "  Para usar o agente num projeto: $GEMFIX -C <projeto>   (ou /caminho/do/gemfix status --token)"

if [ -n "$PROJETO" ]; then
  titulo "gemfix em $PROJETO"
  exec "$GEMFIX" -C "$PROJETO"
fi
