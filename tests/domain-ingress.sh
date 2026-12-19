#!/bin/bash
# Real macOS check against a disposable Kiri feature daemon:
# KIRI_DOMAIN_MODE=isolated KIRI_TEST_DOMAIN_DNS_PORT=15353
# The daemon must have its own HOME, data, guest assets and Docker socket.
# This test never changes /etc/resolver, system trust, or the default context.
set -euo pipefail
: "${KIRI_TEST_SOCKET:?give the Unix socket of the isolated dev daemon}"
: "${KIRI_TEST_DOMAIN_DNS_PORT:?give the test DNS port of the dev daemon}"
: "${KIRI_TEST_CA:?give the private dev daemon CA path}"
[ -S "$KIRI_TEST_SOCKET" ]
[ "$KIRI_TEST_DOMAIN_DNS_PORT" != 53535 ]
case "$KIRI_TEST_SOCKET" in
    "$HOME/.kiri/run/docker.sock"|/run/kiri/docker.sock|/var/run/docker.sock) echo "refusing the installed engine" >&2; exit 1 ;;
esac
api() { curl --fail --silent --show-error --unix-socket "$KIRI_TEST_SOCKET" "http://d/kiri/domains"; }
api | python3 -c 'import json,sys; assert json.load(sys.stdin)["mode"] == "isolated", "not the isolated dev engine"'
socket_pids=$(lsof -t "$KIRI_TEST_SOCKET" | sort -u)
dns_pids=$(lsof -t -iUDP:"$KIRI_TEST_DOMAIN_DNS_PORT" | sort -u)
[ -n "$socket_pids" ] && [ -n "$dns_pids" ] && [ "$socket_pids" = "$dns_pids" ] || {
    echo "test DNS socket and Docker socket must belong to the same dev daemon" >&2
    exit 1
}
kiri_docker() { env -u DOCKER_CONTEXT -u DOCKER_HOST docker --host "unix://$KIRI_TEST_SOCKET" "$@"; }
. "$(dirname "$0")/lib/images.sh"
check() {
    local check_name=$1
    shift
    if "$@"; then
        echo "PASS $check_name"
    else
        echo "FAIL $check_name (guards #1311)" >&2
        exit 1
    fi
}
contains() { local want=$1; shift; local got; got=$("$@") || return 1; [[ "$got" == *"$want"* ]]; }
dns() { dig +short +tries=1 +time=3 @127.0.0.1 -p "$KIRI_TEST_DOMAIN_DNS_PORT" "$1" A; }
cold_index() {
    local addr
    addr=$(dig +short +tries=1 +time=10 @127.0.0.1 -p "$KIRI_TEST_DOMAIN_DNS_PORT" index.kiri.local A)
    [ -n "$addr" ] && [ "$addr" != 127.0.0.1 ] &&
        contains "No running containers" curl --fail --silent --show-error --noproxy '*' --max-time 5 \
            --resolve "index.kiri.local:80:$addr" http://index.kiri.local/
}
if api | python3 -c 'import json,sys; sys.exit(json.load(sys.stdin)["address"] is not None)'; then
    check isolated-domain-cold-index cold_index
fi
kiri_seed_images busybox:1.37

name="domain-ingress-$$"
project="domain$$"
body="isolated domain ingress"
id=$(kiri_docker run -d --name "$name" -p 127.0.0.1::80 --label "com.docker.compose.project=$project" --label "com.docker.compose.service=web" \
    --label dev.kiri.http.port=80 busybox:1.37 sh -c '
    mkdir -p /tmp/www/cgi-bin
    echo "$1" >/tmp/www/index.html
    dd if=/dev/zero of=/tmp/www/blob bs=65536 count=32 2>/dev/null
    cat >/tmp/www/cgi-bin/echo <<EOF
#!/bin/sh
printf "Content-Type: application/octet-stream\r\n\r\n"
cat
EOF
    chmod +x /tmp/www/cgi-bin/echo
    exec httpd -f -p 80 -h /tmp/www
' sh "$body")
[ -n "$id" ]
cleanup() { kiri_docker rm -f "$id" >/dev/null 2>&1 || true; }
trap cleanup EXIT

ip=$(dns "$name.kiri.local")
[ -n "$ip" ]
[ "$ip" != 127.0.0.1 ]
[ "$ip" = "$(api | python3 -c 'import json,sys; print(json.load(sys.stdin)["address"])')" ]
[ "$ip" = "$(dns "web.$project.kiri.local")" ]
[ "$ip" = "$(dns kiri.local)" ]
# A request with the real Host and SNI, without the installed system resolver.
http() { local host=$1; curl --fail --silent --show-error --noproxy '*' --max-time "${2:-5}" --resolve "$host:80:$ip" "http://$host/"; }
ready() {
    local attempt
    for attempt in $(seq 10); do
        if contains "$body" http "$name.kiri.local" 1 2>/dev/null; then
            return 0
        fi
        sleep 0.2
    done
    return 1
}
https() { local host=$1; curl --fail --silent --show-error --noproxy '*' --max-time 5 --cacert "$KIRI_TEST_CA" --resolve "$host:443:$ip" "https://$host/"; }
no_host_listener() {
    local pids pid sockets
    pids=$(lsof -t "$KIRI_TEST_SOCKET") || return 1
    [ -n "$pids" ] || return 1
    while IFS= read -r pid; do
        sockets=$(lsof -nP -p "$pid" -F nT) || return 1
        if printf '%s\n' "$sockets" | awk '
            /^n/ { webport = ($0 ~ /:(80|443)$/) }
            /^TST=LISTEN$/ && webport { found = 1 }
            END { exit !found }
        '; then
            return 1
        fi
    done <<< "$pids"
}
check isolated-domain-http ready
check isolated-domain-index contains "Running containers" http kiri.local
check isolated-domain-index-alias contains "Running containers" http index.kiri.local
published=$(kiri_docker port "$id" 80/tcp)
check isolated-domain-published-port contains "$body" curl --fail --silent --show-error --noproxy '*' --max-time 5 "http://$published/"
check isolated-domain-no-host-bind no_host_listener
# First handshake creates the private CA; do not add it to the system keychain.
curl -kfSs --noproxy '*' --max-time 5 --resolve "$name.kiri.local:443:$ip" "https://$name.kiri.local/" >/dev/null
check isolated-domain-tls contains "$body" https "web.$project.kiri.local"
check isolated-domain-tls-index contains "Running containers" https kiri.local
if [ -n "${KIRI_TEST_DOMAIN_APEX:-}" ]; then
    native_index() {
        local attempt
        for attempt in $(seq 3); do
            if contains "Running containers" curl --fail --silent --show-error --noproxy '*' --max-time 10 \
                --cacert "$KIRI_TEST_CA" --connect-to "kiri.local:443:$KIRI_TEST_DOMAIN_APEX:443" https://kiri.local/ 2>/dev/null; then
                return 0
            fi
            sleep 0.2
        done
        return 1
    }
    check isolated-domain-native-index native_index
fi
transfer() {
    local scheme=$1 host="$name.kiri.local" port=80
    local dir
    dir=$(mktemp -d) || return 1
    if [ "$scheme" = https ]; then port=443; fi
    local rc=0
    dd if=/dev/zero of="$dir/input" bs=65536 count=32 2>/dev/null &&
        curl --fail --silent --show-error --noproxy '*' --max-time 15 --cacert "$KIRI_TEST_CA" \
            --resolve "$host:$port:$ip" "$scheme://$host/blob" -o "$dir/download" &&
        cmp "$dir/input" "$dir/download" &&
        curl --fail --silent --show-error --noproxy '*' --max-time 15 --cacert "$KIRI_TEST_CA" \
            --resolve "$host:$port:$ip" --data-binary "@$dir/input" "$scheme://$host/cgi-bin/echo" -o "$dir/upload" &&
        cmp "$dir/input" "$dir/upload" || rc=$?
    rm -f "$dir/input" "$dir/download" "$dir/upload"
    rmdir "$dir"
    return "$rc"
}
check isolated-domain-http-transfer transfer http
check isolated-domain-tls-transfer transfer https
parallel_requests() {
    local pids=() i pid failed=0
    for i in $(seq 24); do
        if (( i % 2 == 0 )); then
            contains "$body" https "$name.kiri.local" &
        else
            contains "$body" http "$name.kiri.local" &
        fi
        pids+=("$!")
    done
    for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
    return "$failed"
}
check isolated-domain-parallel parallel_requests
move_ports() {
    local host="$name.kiri.local" rc=0
    curl --fail --silent --show-error --unix-socket "$KIRI_TEST_SOCKET" \
        -H 'Content-Type: application/json' -d '{"http":18080,"https":18443}' http://d/kiri/domains >/dev/null || return 1
    contains "$body" curl --fail --silent --show-error --noproxy '*' --max-time 5 --resolve "$host:18080:$ip" "http://$host:18080/" &&
        contains "$body" curl --fail --silent --show-error --noproxy '*' --max-time 5 --cacert "$KIRI_TEST_CA" \
            --resolve "$host:18443:$ip" "https://$host:18443/" || rc=$?
    curl --fail --silent --show-error --unix-socket "$KIRI_TEST_SOCKET" -X DELETE http://d/kiri/domains | \
        python3 -c 'import json,sys; r=json.load(sys.stdin); assert r["mode"] == "isolated" and r["http"]["port"] == 80 and r["https"]["port"] == 443' || rc=1
    contains "$body" http "$host" || rc=1
    return "$rc"
}
check isolated-domain-port-move move_ports
denied() {
    kiri_docker run --rm --network "$1" busybox:1.37 sh -c '
        if output=$(wget -qO- -T 3 --header "Host: $1" "http://$2:80/" 2>&1); then
            exit 1
        fi
        printf "%s\n" "$output"
        case "$output" in
            *"Connection refused"*|*"timed out"*|*"No route to host"*|*"Network is unreachable"*) ;;
            *) exit 1 ;;
        esac
    ' sh "$name.kiri.local" "$ip"
}
check isolated-domain-bridge-denied denied bridge
check isolated-domain-hostnet-denied denied host
websocket() (
    local scheme=$1 ws_id=""
    local ws_name="domain-ws-$scheme-$$"
    trap 'if [ -n "$ws_id" ]; then kiri_docker rm -f "$ws_id" >/dev/null 2>&1 || true; fi' EXIT
    ws_id=$(kiri_docker run -d --name "$ws_name" --label dev.kiri.http.port=80 busybox:1.37 sh -c '
        cat >/tmp/ws <<EOF
#!/bin/sh
while IFS= read -r line; do
    [ "\$line" = "\$(printf "\r")" ] && break
done
printf "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n"
frame=\$(dd bs=1 count=10 2>/dev/null | od -An -tx1 | tr -d " \n")
[ "\$frame" = 828401020304716b6d63 ] || exit 1
printf "\202\004pong"
EOF
        chmod +x /tmp/ws
        exec nc -l -p 80 -e /tmp/ws
    ') || exit 1
    sleep .2
    WS_HOST="$ws_name.kiri.local" WS_IP="$ip" WS_SCHEME="$scheme" WS_CA="$KIRI_TEST_CA" python3 - <<'PY'
import os
import socket
import ssl

host = os.environ["WS_HOST"]
tls = os.environ["WS_SCHEME"] == "https"
with socket.create_connection((os.environ["WS_IP"], 443 if tls else 80), timeout=5) as raw:
    s = ssl.create_default_context(cafile=os.environ["WS_CA"]).wrap_socket(raw, server_hostname=host) if tls else raw
    s.sendall(
        f"GET / HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n".encode()
    )
    head = b""
    while b"\r\n\r\n" not in head:
        data = s.recv(4096)
        assert data, "closed before upgrade"
        head += data
    assert b"101 Switching Protocols" in head and b"s3pPLMBiTxaQ9kYGzzhZRbK+xOo=" in head, head
    s.sendall(bytes.fromhex("828401020304716b6d63"))
    data = b""
    while len(data) < 6:
        got = s.recv(6 - len(data))
        assert got, "closed before frame"
        data += got
    assert data == bytes.fromhex("8204706f6e67"), data
    if tls:
        s.close()
PY
)
check isolated-domain-websocket-http websocket http
check isolated-domain-websocket-tls websocket https
