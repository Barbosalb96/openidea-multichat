#!/bin/sh
# Registers the local relay as a Chrome "native messaging host", so Chrome starts it together with the Multi Chat Bridge
# extension. It writes two small files and nothing else:
#
#   <this folder>/relay/host.sh                                                        (launcher with the full path to node)
#   ~/Library/Application Support/Google/Chrome/NativeMessagingHosts/com.multichat.relay.json
#
# Undo it with:  ./install.sh --uninstall
set -eu

DIR=$(cd "$(dirname "$0")" && pwd)
HOST_NAME="com.multichat.relay"
HOST_DIR="$HOME/Library/Application Support/Google/Chrome/NativeMessagingHosts"
MANIFEST="$HOST_DIR/$HOST_NAME.json"

if [ "${1:-}" = "--uninstall" ]; then
  rm -f "$MANIFEST" "$DIR/relay/host.sh"
  echo "Removed $MANIFEST"
  exit 0
fi

# Chrome starts the host with a minimal PATH, so store the absolute path of node now.
NODE=$(command -v node || true)
if [ -z "$NODE" ] || [ ! -x "$NODE" ]; then
  echo "node was not found. Install Node.js (for example: brew install node) and run this again." >&2
  exit 1
fi

EXT_ID=$(tr -d '[:space:]' < "$DIR/extension/.id")
case "$EXT_ID" in
  [a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p][a-p]) ;;
  *) echo "extension/.id does not hold a valid Chrome extension id." >&2; exit 1 ;;
esac

mkdir -p "$HOST_DIR"

cat > "$DIR/relay/host.sh" <<EOF
#!/bin/sh
exec "$NODE" "$DIR/relay/relay.js"
EOF
chmod +x "$DIR/relay/host.sh"

cat > "$MANIFEST" <<EOF
{
  "name": "$HOST_NAME",
  "description": "Multi Chat local relay between OpenIDEA and the Multi Chat Bridge extension",
  "path": "$DIR/relay/host.sh",
  "type": "stdio",
  "allowed_origins": ["chrome-extension://$EXT_ID/"]
}
EOF

echo "Installed the native messaging host:"
echo "  $MANIFEST"
echo "  launcher: $DIR/relay/host.sh  (node: $NODE)"
echo "  allowed extension: $EXT_ID"
echo
echo "Next: load the extension folder in Chrome (chrome://extensions > Developer mode > Load unpacked):"
echo "  $DIR/extension"
