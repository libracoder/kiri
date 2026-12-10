#!/usr/bin/env bash
# Launch a completely separate, isolated Kiri desktop app + daemon with the
# 6 bundled Wasm plugins available in Plugins -> Catalog (never touches ~/.kiri).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
KIRI="$ROOT/target/debug/kiri"
SANDBOX="${KIRI_SANDBOX_DIR:-/tmp/kiri-plugin-sandbox}"

if [[ ! -x "$KIRI" ]]; then
  echo "Building kiri..."
  (cd "$ROOT" && cargo build -p kiri)
fi

export HOME="$SANDBOX/home"
export KIRI_SOCKET="$SANDBOX/kiri.sock"
export KIRI_NO_FINDER=1
export KIRI_PLUGIN_CATALOG="${KIRI_PLUGIN_CATALOG:-$ROOT/../kiri-plugins}"
mkdir -p "$HOME/.kiri"

# Start isolated daemon if not already running on this sandbox socket.
if ! curl -fsS --unix-socket "$KIRI_SOCKET" http://kiri/_ping >/dev/null 2>&1; then
  rm -f "$KIRI_SOCKET"
  nohup "$KIRI" daemon >"$SANDBOX/daemon.log" 2>&1 &
  echo $! >"$SANDBOX/daemon.pid"
  for _ in $(seq 1 50); do
    if [[ -S "$KIRI_SOCKET" ]] && curl -fsS --unix-socket "$KIRI_SOCKET" http://kiri/_ping >/dev/null 2>&1; then
      break
    fi
    sleep 0.1
  done
fi

echo "Isolated Kiri plugin sandbox running:"
echo "  HOME:    $HOME"
echo "  SOCKET:  $KIRI_SOCKET"
echo "  CATALOG: $KIRI_PLUGIN_CATALOG"
echo "Open Plugins -> Catalog in the window to install and test all 6 Wasm plugins."

exec "$KIRI" ui
