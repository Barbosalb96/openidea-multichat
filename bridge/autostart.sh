#!/bin/sh
# OPCIONAL. Faz o Chrome abrir sozinho, escondido, quando você entra no Mac, para o Gemini estar sempre pronto sem você
# abrir nada. Cria um agente de login (LaunchAgent) do seu usuário: um arquivo em ~/Library/LaunchAgents.
#   ./autostart.sh on       liga
#   ./autostart.sh off      desliga e remove o arquivo
#   ./autostart.sh status
# Limites: o Chrome precisa estar logado no Google; ao fechar o Chrome com ⌘Q ele para até o próximo login; e o Chrome
# pode mostrar uma janela se restaurar a sessão anterior.
set -eu
ROTULO="com.multichat.chrome"
PLIST="$HOME/Library/LaunchAgents/$ROTULO.plist"
UID_ATUAL=$(id -u)

case "${1:-status}" in
  on)
    mkdir -p "$HOME/Library/LaunchAgents"
    cat > "$PLIST" <<EOF2
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$ROTULO</string>
  <key>ProgramArguments</key><array>
    <string>/usr/bin/open</string><string>-g</string><string>-j</string><string>-a</string><string>Google Chrome</string>
  </array>
  <key>RunAtLoad</key><true/>
</dict></plist>
EOF2
    launchctl bootout "gui/$UID_ATUAL/$ROTULO" 2>/dev/null || true
    launchctl bootstrap "gui/$UID_ATUAL" "$PLIST"
    echo "Ligado: o Chrome abrirá escondido no seu próximo login. ($PLIST)"
    ;;
  off)
    launchctl bootout "gui/$UID_ATUAL/$ROTULO" 2>/dev/null || true
    rm -f "$PLIST"
    echo "Desligado e removido."
    ;;
  *)
    [ -f "$PLIST" ] && echo "Ligado ($PLIST)" || echo "Desligado"
    ;;
esac
