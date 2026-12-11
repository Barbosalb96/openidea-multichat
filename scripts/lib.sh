# Funções comuns aos scripts. Não é executável por si: os outros scripts fazem `. scripts/lib.sh`.
RAIZ=$(cd "$(dirname "$0")/.." && pwd)
export PATH="$HOME/.cargo/bin:$PATH"
DADOS_IDE="$HOME/Library/Application Support/ai.l0ng.openidea"
LOG_IDE="$HOME/Library/Logs/ai.l0ng.openidea/openidea.$(date +%Y-%m-%d).log"
PONTE="http://127.0.0.1:47831"

ok()    { printf '  \033[32m✔\033[0m %s\n' "$*"; }
falha() { printf '  \033[31m✘\033[0m %s\n' "$*"; }
aviso() { printf '  \033[33m!\033[0m %s\n' "$*"; }
titulo(){ printf '\n\033[1m%s\033[0m\n' "$*"; }

versao_do_plugin() { sed -n 's/^version = "\(.*\)"/\1/p' "$RAIZ/plugin.toml" | head -1; }
