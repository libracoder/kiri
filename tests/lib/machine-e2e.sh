#!/usr/bin/env bash
# End-to-end live verification for Kiri Machines (CLI + daemon):
#   1. Create machine with --distro alpine --home local --cpus 1.5 --memory 512m
#   2. Verify isolated home (host /Users or /home is NOT mounted) + user & passwordless sudo
#   3. Start a real HTTP server inside the machine -> verify automatic loopback localhost forwarding
#      and that curl http://127.0.0.1:<host_port> receives the live HTTP response
#   4. Update limits + autoports off + rename -> verify limits, renamed label, and teardown of forward
#   5. Clear limits (--cpus all --memory none) -> verify NanoCpus=0 and Memory=0
#   6. Stop, start, and delete cleanly
set -euo pipefail

KIRI_BIN="${KIRI_BIN:-}"
if [ -z "$KIRI_BIN" ]; then
  if [ -x "./target/debug/kiri" ]; then KIRI_BIN="./target/debug/kiri"
  elif [ -x "./target/release/kiri" ]; then KIRI_BIN="./target/release/kiri"
  elif command -v kiri >/dev/null 2>&1; then KIRI_BIN="$(command -v kiri)"
  else echo "FAIL: no kiri binary found"; exit 1; fi
fi

SOCK="${KIRI_SOCKET:-}"
if [ -z "$SOCK" ]; then
  for cand in \
    "$HOME/.kiri-repro/run/docker.sock" \
    "$HOME/.kiri-repro/docker.sock" \
    "$HOME/.kiri/run/docker.sock" \
    "$HOME/.kiri/docker.sock" \
    "/root/.kiri/run/docker.sock" \
    "/run/kiri/docker.sock"; do
    if [ -S "$cand" ]; then SOCK="$cand"; break; fi
  done
fi
echo "Using KIRI_BIN=$KIRI_BIN KIRI_SOCKET=${SOCK:-<default>}"
if [ -z "$SOCK" ] || [ ! -S "$SOCK" ]; then
  echo "FAIL: no Kiri daemon socket found"
  exit 1
fi
export KIRI_SOCKET="$SOCK"

SUF="$(date +%s)-$$-${RANDOM:-0}"
M1="e2e-mach-$SUF"
M2="e2e-mach2-$SUF"
CREATED_M1=0
CREATED_M2=0
cleanup() {
  if [ "$CREATED_M1" = "1" ]; then "$KIRI_BIN" machine delete "$M1" >/dev/null 2>&1 || true; fi
  if [ "$CREATED_M2" = "1" ]; then "$KIRI_BIN" machine delete "$M2" >/dev/null 2>&1 || true; fi
}
trap cleanup EXIT

api_get() {
  curl -fsS --unix-socket "$SOCK" "http://localhost$1"
}

if api_get "/containers/machine-$M1/json" >/dev/null 2>&1 || api_get "/containers/machine-$M2/json" >/dev/null 2>&1; then
  echo "FAIL: test machine names $M1 / $M2 already exist; refusing to touch pre-existing containers"
  exit 1
fi

echo "[1/6] Creating machine $M1 (alpine, local home, 1.5 CPU, 512m)..."
"$KIRI_BIN" machine create "$M1" --distro alpine --home local --cpus 1.5 --memory 512m
CREATED_M1=1

echo "[2/6] Verifying shell, sudo, and isolated home..."
WHO=$("$KIRI_BIN" machine shell "$M1" -- whoami | tr -d '\r\n')
SUDO_UID=$("$KIRI_BIN" machine shell "$M1" -- sudo id -u | tr -d '\r\n')
echo "  whoami=$WHO sudo_uid=$SUDO_UID"
[ "$SUDO_UID" = "0" ] || { echo "FAIL: sudo id -u returned $SUDO_UID"; exit 1; }

# Verify local home: $HOME inside machine is on Kiri's disk (not the host $HOME),
# and non-root HostConfig.Binds never mounts all of /Users or /home.
MACH_HOME=$("$KIRI_BIN" machine shell "$M1" -- sh -c 'echo "$HOME"' | tr -d '\r\n')
BINDS=$(api_get "/containers/machine-$M1/json" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(" ".join(d.get("HostConfig",{}).get("Binds") or []))')
echo "  machine_home='$MACH_HOME' binds='$BINDS'"
if [ "$(id -u)" != "0" ]; then
  [ "$MACH_HOME" != "$HOME" ] || { echo "FAIL: local home machine unexpectedly used host HOME ($MACH_HOME)"; exit 1; }
  case "$BINDS" in
    *"/Users:/Users"*|*"/home:/home"*) echo "FAIL: non-root machine unexpectedly mounted all host homes: $BINDS"; exit 1 ;;
  esac
fi

echo "[3/6] Starting HTTP server inside $M1 and verifying automatic localhost forwarding..."
"$KIRI_BIN" machine shell "$M1" -- sh -c 'nohup sh -c "while true; do printf \"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nkiri-mach!\" | nc -l -p 18080 -w 2; done" >/dev/null 2>&1 &'

HOST_PORT=""
for _ in $(seq 1 15); do
  api_get "/kiri/machines/machine-$M1/ports" >/dev/null 2>&1 || true
  PORTS_JSON=$(curl -fsS --unix-socket "$SOCK" -X POST "http://localhost/kiri/machines/machine-$M1/ports/sync" 2>/dev/null || api_get "/kiri/machines/machine-$M1/ports")
  HOST_PORT=$(echo "$PORTS_JSON" | python3 -c 'import json,sys; d=json.load(sys.stdin); ps=[p for p in d.get("ports",[]) if p.get("port")==18080 and p.get("host_port")]; print(ps[0]["host_port"] if ps else "")')
  if [ -n "$HOST_PORT" ]; then break; fi
  sleep 1
done
echo "  forwarded port: 18080 -> localhost:${HOST_PORT:-NONE}"
[ -n "$HOST_PORT" ] || { echo "FAIL: port 18080 was not auto-forwarded ($PORTS_JSON)"; exit 1; }

BODY=$(curl -fsS --max-time 5 "http://127.0.0.1:$HOST_PORT/" || true)
echo "  HTTP response: '$BODY'"
[ "$BODY" = "kiri-mach!" ] || { echo "FAIL: expected 'kiri-mach!' from localhost:$HOST_PORT, got '$BODY'"; exit 1; }

echo "[4/6] Updating limits, turning autoports off, and renaming $M1 -> $M2..."
"$KIRI_BIN" machine update "$M1" --cpus 2 --memory 768m --autoports off --rename "$M2"
CREATED_M1=0
CREATED_M2=1
INSPECT=$(api_get "/containers/machine-$M2/json")
echo "$INSPECT" | python3 -c '
import json, sys
d = json.load(sys.stdin)
lbl = d["Config"]["Labels"]
hc = d["HostConfig"]
assert lbl.get("dev.kiri.machine") == sys.argv[1], f"bad label: {lbl}"
assert lbl.get("dev.kiri.machine.autoports") == "off", f"bad autoports: {lbl}"
assert hc.get("NanoCpus") == 2_000_000_000, f"bad NanoCpus: {hc}"
assert hc.get("Memory") == 768 * 1024 * 1024, f"bad Memory: {hc}"
print("  verified renamed label, autoports=off, 2 CPU, 768 MB")
' "$M2"

# After autoports off, localhost forward must be closed.
if curl -fsS --max-time 2 "http://127.0.0.1:$HOST_PORT/" >/dev/null 2>&1; then
  echo "FAIL: port $HOST_PORT stayed open after --autoports off"; exit 1
fi
echo "  verified localhost:$HOST_PORT closed after --autoports off"

echo "[5/6] Clearing CPU & memory limits (--cpus all --memory none)..."
"$KIRI_BIN" machine update "$M2" --cpus all --memory none
api_get "/containers/machine-$M2/json" | python3 -c '
import json, sys
hc = json.load(sys.stdin)["HostConfig"]
assert (hc.get("NanoCpus") or 0) == 0, f"NanoCpus not cleared: {hc}"
assert (hc.get("Memory") or 0) == 0, f"Memory not cleared: {hc}"
print("  verified limits cleared to unlimited (NanoCpus=0, Memory=0)")
'

echo "[6/7] Stop, start, list, and delete $M2..."
"$KIRI_BIN" machine stop "$M2"
"$KIRI_BIN" machine start "$M2"
"$KIRI_BIN" machine list --json | python3 -c '
import json, sys
rows = json.load(sys.stdin)
assert any(r.get("name") == sys.argv[1] and r.get("state") == "running" for r in rows), f"missing running {sys.argv[1]} in {rows}"
print("  verified machine list --json shows running", sys.argv[1])
' "$M2"
"$KIRI_BIN" machine delete "$M2"
CREATED_M2=0

echo "[7/7] Verifying per-machine storage limit (512m -> live grow to 1g, shrink refused)..."
"$KIRI_BIN" machine create "$M1" --distro alpine --home local --storage 512m
CREATED_M1=1
DF_512=$("$KIRI_BIN" machine shell "$M1" -- sh -c "df -m / | awk 'NR==2{print \$2}'" | tr -d '\r\n')
echo "  rootfs size at 512m: ${DF_512}M"
[ "$DF_512" -ge 400 ] && [ "$DF_512" -le 560 ] || { echo "FAIL: expected ~512M rootfs, got ${DF_512}M"; exit 1; }
"$KIRI_BIN" machine update "$M1" --storage 1g
DF_1G=$("$KIRI_BIN" machine shell "$M1" -- sh -c "df -m / | awk 'NR==2{print \$2}'" | tr -d '\r\n')
echo "  rootfs size after live grow to 1g: ${DF_1G}M"
[ "$DF_1G" -ge 850 ] && [ "$DF_1G" -le 1100 ] || { echo "FAIL: expected ~1024M rootfs after live grow, got ${DF_1G}M"; exit 1; }
if "$KIRI_BIN" machine update "$M1" --storage 512m >/dev/null 2>&1; then
  echo "FAIL: shrinking storage limit should have been refused"
  exit 1
fi
"$KIRI_BIN" machine delete "$M1"
CREATED_M1=0

echo "PASS: all live machine E2E checks succeeded!"
