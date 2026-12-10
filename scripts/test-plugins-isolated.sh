#!/usr/bin/env bash
# Isolated end-to-end smoke test for Kiri plugins (never touches ~/.kiri).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
KIRI="$ROOT/target/debug/kiri"
PLUGIN="${KIRI_TEST_PLUGIN:-$ROOT/../kiri-plugins/container-radar}"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/kiri-plugins-iso.XXXXXX")"

cleanup() {
  if [[ -n "${DAEMON_PID:-}" ]]; then
    kill "$DAEMON_PID" 2>/dev/null || true
    wait "$DAEMON_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP"
}
trap cleanup EXIT

export HOME="$TMP/home"
export KIRI_SOCKET="$TMP/kiri.sock"
export KIRI_NO_FINDER=1
mkdir -p "$HOME/.kiri"

echo "==> 1. Validate manifest (kiri plugin check)"
"$KIRI" plugin check "$PLUGIN"

echo "==> 2. Start isolated kiri daemon in $TMP"
"$KIRI" daemon >"$TMP/daemon.log" 2>&1 &
DAEMON_PID=$!

for _ in $(seq 1 50); do
  if [[ -S "$KIRI_SOCKET" ]] && curl -fsS --unix-socket "$KIRI_SOCKET" http://kiri/_ping >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

echo "==> 3. Install container-radar Wasm plugin"
"$KIRI" plugin install "$PLUGIN" --yes

echo "==> 4. List plugins (kiri plugin ls)"
"$KIRI" plugin ls

echo "==> 5. Run plugin CLI command (kiri plugin container-radar summary)"
"$KIRI" plugin container-radar summary

echo "==> 6. Run page job via /kiri/plugins/container-radar/job"
PAGE_RES="$(curl -fsS --unix-socket "$KIRI_SOCKET" -X POST \
  -H 'Content-Type: application/json' \
  -d '{"kind":"page","page":"overview"}' \
  http://kiri/kiri/plugins/container-radar/job)"
echo "$PAGE_RES" | grep -q '"Container Radar"' || { echo "FAIL: unexpected page response: $PAGE_RES"; exit 1; }
echo "  page job ok: Container Radar rendered"

echo "==> 7. Verify before-pull check blocks :latest"
HTTP_CODE="$(curl -sS -o "$TMP/pull.out" -w '%{http_code}' --unix-socket "$KIRI_SOCKET" \
  -X POST 'http://kiri/images/create?fromImage=nginx&tag=latest')"
if [[ "$HTTP_CODE" != "403" ]]; then
  echo "FAIL: expected 403 for blocked :latest pull, got $HTTP_CODE: $(cat "$TMP/pull.out")"
  exit 1
fi
echo "  before-pull check ok (403): $(cat "$TMP/pull.out")"

echo "==> 8. Check activity log (kiri plugin activity)"
"$KIRI" plugin activity

echo "==> 9. Remove plugin"
"$KIRI" plugin rm container-radar
"$KIRI" plugin ls

echo "PASS: isolated plugin end-to-end test succeeded"
