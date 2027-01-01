#!/usr/bin/env bash
# kiri box end to end, on a Mac: every command against real boxes.
#
#   tests/box-e2e.sh [path/to/kiri]
#
# Uses its own box names (e2e-*) and leaves the pool as it found it.
# Default kiri: the Kiri Sandbox feature build in this checkout.

set -o pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
K="${1:-${SCRIPT_DIR}/../target/dev/Kiri Sandbox.app/Contents/MacOS/kiri}"
K="$(cd "$(dirname "$K")" && pwd)/$(basename "$K")"
STATE_DIR="${KIRI_STATE_DIR:-$HOME/.kiri}"
[[ "$K" == *"Kiri Sandbox.app"* ]] && STATE_DIR="$HOME/.kiri-boxes"
T="$(mktemp -d)"
pass=0
fail=0
ok()  { printf '\033[32mPASS\033[0m %s\n' "$1"; pass=$((pass + 1)); }
bad() { printf '\033[31mFAIL\033[0m %s: %s\n' "$1" "$2"; fail=$((fail + 1)); }
eq()  { [[ "$2" == "$3" ]] && ok "$1" || bad "$1" "got [$2] want [$3]"; }
has() { [[ "$2" == *"$3"* ]] && ok "$1" || bad "$1" "[$2] has no [$3]"; }
kb()  { "$K" box "$@"; }
cleanup() {
    local b
    while IFS= read -r b; do
        [[ -n "$b" ]] && kb remove "$b" >/dev/null 2>&1
    done < <(kb ls -q 2>/dev/null | grep '^e2e-\|^claude-my-shop$' || true)
    rm -rf "$T"
}
trap cleanup EXIT
cleanup
T="$(mktemp -d)"

printf '== create and settings\n'
kb create --name e2e-a -e GREETING=hello -w /tmp -u nobody --label team=core --label tier=test >/dev/null 2>&1
eq "create prints nothing else on stdout" "$(kb ls -q | grep -c '^e2e-a$')" "1"
eq "--env reaches commands" "$(kb exec e2e-a sh -c 'echo $GREETING')" "hello"
eq "--workdir is where commands start" "$(kb exec e2e-a pwd)" "/tmp"
eq "--user is who commands run as" "$(kb exec e2e-a id -un)" "nobody"
eq "exec -u overrides it" "$(kb exec -u root e2e-a id -un)" "root"
eq "exec -e adds to the box's env" "$(kb exec -e X=1 e2e-a sh -c 'echo $GREETING$X')" "hello1"
eq "exec -w overrides the workdir" "$(kb exec -w / e2e-a pwd)" "/"
eq "ls --label filters" "$(kb ls -q --label team=core | grep -c '^e2e-')" "1"
eq "ls --label with no match" "$(kb ls -q --label team=none | grep -c '^e2e-')" "0"
has "inspect shows labels" "$(kb inspect e2e-a)" '"team": "core"'
has "inspect shows it running" "$(kb inspect e2e-a)" '"running": true'
kb create --name e2e-a >/dev/null 2>&1 && bad "a second box with a taken name" "allowed" || ok "a second box with a taken name is refused"
kb create --name e2e-a --replace >/dev/null 2>&1
eq "--replace swaps the box (env gone)" "$(kb exec e2e-a sh -c 'echo ${GREETING:-none}')" "none"

printf '== hostname and the pool\n'
out="$(kb create --name e2e-h --hostname web 2>&1)"
eq "--hostname sets the box's hostname" "$(kb exec e2e-h hostname)" "web"
[[ "$out" != *"from the pool"* ]] && ok "a box with a hostname boots cold" || bad "a box with a hostname boots cold" "$out"

printf '== exec\n'
kb exec e2e-a sh -c 'exit 7'; eq "exit codes come back" "$?" "7"
eq "stderr stays stderr" "$(kb exec e2e-a sh -c 'echo out; echo err >&2' 2>/dev/null)" "out"
eq "stdin with -i" "$(printf 'a\nb\nc\n' | kb exec -i e2e-a wc -l | tr -d ' ')" "3"
start=$SECONDS; kb exec --timeout 1s e2e-a sleep 30 2>"$T/err"; code=$?
eq "--timeout ends the command with 124" "$code" "124"
has "--timeout says why" "$(cat "$T/err")" "timed out"
(( SECONDS - start < 5 )) && ok "--timeout doesn't wait for the command" || bad "--timeout doesn't wait" "$((SECONDS - start)) s"
eq "tty with -t" "$(printf 'tty\nexit\n' | script -q /dev/null "$K" box exec -it e2e-a sh | tr -d '\r' | grep -c '/dev/pts')" "1"

printf '== jobs\n'
job="$(kb exec -d e2e-a sh -c 'echo started; sleep 1; echo finished; exit 3')"
has "exec -d answers with a job id" "$job" "-x"
has "jobs lists it running" "$(kb jobs e2e-a)" "running"
sleep 1.6
has "jobs shows how it ended" "$(kb jobs e2e-a)" "exited 3"
eq "logs BOX JOB is the job's output" "$(kb logs e2e-a "$job" | tr '\n' ' ')" "started finished "
job2="$(kb exec -d e2e-a sleep 60)"
kb kill e2e-a "$job2"; sleep 0.3
has "kill stops a job (SIGTERM)" "$(kb jobs e2e-a | grep "$job2")" "exited"
kb kill e2e-a nope 2>/dev/null && bad "kill of an unknown job" "allowed" || ok "kill of an unknown job is refused"

printf '== logs\n'
lg="$(kb logs e2e-a)"
has "logs has every command" "$lg" "sh -c exit 7"
has "logs has exit codes" "$lg" "exit 7"
has "logs has jobs" "$lg" "[job "

printf '== cp\n'
mkdir -p "$T/in/sub"; echo one > "$T/in/a.txt"; echo two > "$T/in/sub/b.txt"
kb cp "$T/in/a.txt" e2e-a:/tmp/
eq "cp file into a directory" "$(kb exec e2e-a cat /tmp/a.txt)" "one"
kb cp "$T/in/a.txt" e2e-a:/tmp/renamed.txt
eq "cp file to a new name" "$(kb exec e2e-a cat /tmp/renamed.txt)" "one"
kb cp "$T/in" e2e-a:/tmp/
eq "cp a folder in" "$(kb exec e2e-a cat /tmp/in/sub/b.txt)" "two"
kb exec e2e-a sh -c 'mkdir -p /tmp/out && echo three > /tmp/out/c.txt'
kb cp e2e-a:/tmp/out "$T/"
eq "cp a folder out" "$(cat "$T/out/c.txt")" "three"
kb cp e2e-a:/tmp/out/c.txt "$T/c2.txt"
eq "cp a file out to a new name" "$(cat "$T/c2.txt")" "three"
eq "cp to - is a tar stream" "$(kb cp e2e-a:/tmp/out/c.txt - | tar -xOf -)" "three"
kb cp "$T/in/a.txt" e2e-a:/new/dir/
eq "cp into a path ending in / makes the folder" "$(kb exec e2e-a cat /new/dir/a.txt)" "one"
kb cp e2e-a:/nope "$T/" 2>"$T/err"; code=$?
[[ $code != 0 ]] && has "cp of a missing file says so" "$(cat "$T/err")" "no such file" || bad "cp of a missing file" "succeeded"

printf '== create --copy and --script\n'
kb create --name e2e-s --copy "$T/in/a.txt:/work/" --script 'echo ready > /work/flag' >/dev/null 2>&1
eq "--copy puts files in at create" "$(kb exec e2e-s cat /work/a.txt)" "one"
eq "--script runs at create" "$(kb exec e2e-s cat /work/flag)" "ready"
kb create --name e2e-f --script 'exit 4' >/dev/null 2>&1 && bad "a failing --script" "box kept" || ok "a failing --script fails the create"
eq "and removes the box" "$(kb ls -q | grep -c '^e2e-f$')" "0"

printf '== stats, top, ping, touch\n'
has "stats has memory" "$(kb stats e2e-a)" "memory_bytes"
has "top lists the box's shell" "$(kb top e2e-a)" "sh"
has "ping answers" "$(kb ping e2e-a)" "answered in"
kb touch e2e-a && ok "touch works" || bad "touch" "failed"

printf '== pause and resume\n'
kb pause e2e-a
kb exec e2e-a true 2>"$T/err" && bad "exec while paused" "ran" || has "exec while paused is refused" "$(cat "$T/err")" "paused"
has "inspect shows paused" "$(kb inspect e2e-a)" '"paused": true'
kb resume e2e-a
eq "resume brings it back" "$(kb exec e2e-a echo back)" "back"

printf '== run\n'
eq "run prints the command's output" "$(kb run echo hi 2>/dev/null)" "hi"
kb run sh -c 'exit 5' 2>/dev/null; eq "run passes the exit code" "$?" "5"
eq "run removes its box" "$(kb ls -q | grep -c '^box-')" "0"
kb run --keep --name e2e-k true 2>/dev/null
eq "run --keep keeps it" "$(kb ls -q | grep -c '^e2e-k$')" "1"
eq "run with create options" "$(kb run -e A=b sh -c 'echo $A' 2>/dev/null)" "b"
eq "run -i" "$(echo piped | kb run -i cat 2>/dev/null)" "piped"

printf '== idle timeout, max duration, wait\n'
kb create --name e2e-idle --idle-timeout 2s >/dev/null 2>&1
start=$SECONDS; kb wait e2e-idle
eq "an idle box removes itself" "$(kb ls -q | grep -c '^e2e-idle$')" "0"
(( SECONDS - start <= 5 )) && ok "after about its idle timeout" || bad "idle timeout" "$((SECONDS - start)) s"
kb create --name e2e-busy --idle-timeout 2s >/dev/null 2>&1
kb exec e2e-busy sleep 3
eq "a running command counts as busy" "$(kb ls -q | grep -c '^e2e-busy$')" "1"
kb create --name e2e-max --max-duration 2s >/dev/null 2>&1
kb exec -d e2e-max sleep 60 >/dev/null; kb wait e2e-max
eq "a box past its maximum lifetime removes itself, busy or not" "$(kb ls -q | grep -c '^e2e-max$')" "0"

printf '== isolation\n'
eq "no network card" "$(kb exec e2e-a sh -c 'ls /sys/class/net')" "lo"
kb exec e2e-a sh -c 'wget -T 2 -q -O- http://1.1.1.1' >/dev/null 2>&1 && bad "no internet" "reached" || ok "no internet"
eq "no Mac files" "$(kb exec e2e-a sh -c 'ls /mnt/mac 2>/dev/null | wc -l' | tr -d ' ')" "0"

printf '== mounts and volumes\n'
mkdir -p "$T/share"; echo mac > "$T/share/m.txt"
kb create --name e2e-m --mount "$T/share:/data" >/dev/null 2>&1
eq "--mount shows a Mac folder" "$(kb exec e2e-m cat /data/m.txt)" "mac"
kb exec e2e-m sh -c 'echo x > /data/new.txt' 2>/dev/null && bad "--mount is read-only by default" "wrote" || ok "--mount is read-only by default"
[[ ! -e "$T/share/new.txt" ]] && ok "and nothing reached the Mac" || bad "read-only mount" "file appeared"
kb create --name e2e-mw --mount "$T/share:/data:rw" >/dev/null 2>&1
kb exec e2e-mw sh -c 'echo fromthebox > /data/w.txt'
eq ":rw writes through to the Mac" "$(cat "$T/share/w.txt" 2>/dev/null)" "fromthebox"
eq "the box sees only its folder, not the Mac" "$(kb exec e2e-mw sh -c 'ls /mnt 2>/dev/null | wc -l' | tr -d ' ')" "0"
kb create --name e2e-m2 --mount /:/x >/dev/null 2>&1 && bad "--mount of /" "allowed" || ok "--mount of / is refused"
kb remove e2e-m e2e-mw >/dev/null
kb volume rm e2e-vol >/dev/null 2>&1
kb create --name e2e-v1 --volume e2e-vol:/cache >/dev/null 2>&1
kb exec e2e-v1 sh -c 'echo kept > /cache/k.txt'
has "volume ls lists it with its box" "$(kb volume ls)" "e2e-v1"
kb volume rm e2e-vol 2>/dev/null && bad "volume rm while a box uses it" "allowed" || ok "volume rm while a box uses it is refused"
kb remove e2e-v1 >/dev/null
kb create --name e2e-v2 --volume e2e-vol:/other >/dev/null 2>&1
eq "a volume outlives its box" "$(kb exec e2e-v2 cat /other/k.txt)" "kept"
kb remove e2e-v2 >/dev/null
kb volume rm e2e-vol >/dev/null
[[ "$(kb volume ls)" != *e2e-vol* ]] && ok "volume rm deletes it" || bad "volume rm" "still listed"

printf '== stop, start, restart\n'
kb create --name e2e-p -e KEEP=1 >/dev/null 2>&1
kb exec e2e-p sh -c 'echo survived > /root/state; rm /etc/motd'
kb stop e2e-p >/dev/null
has "a stopped box is listed stopped" "$(kb ls | grep e2e-p)" "stopped"
kb exec e2e-p true 2>"$T/err" && bad "exec into a stopped box" "ran" || has "exec into a stopped box says so" "$(cat "$T/err")" "stopped"
kb start e2e-p >/dev/null 2>&1
eq "files survive stop and start" "$(kb exec e2e-p cat /root/state)" "survived"
eq "deletions survive too" "$(kb exec e2e-p sh -c 'test -e /etc/motd && echo there || echo gone')" "gone"
eq "settings survive" "$(kb exec e2e-p sh -c 'echo $KEEP')" "1"
kb exec e2e-p sh -c 'echo again >> /root/state'
kb restart e2e-p >/dev/null 2>&1
eq "restart keeps files across two stops" "$(kb exec e2e-p cat /root/state | tr '\n' ' ')" "survived again "

printf '== snapshots and fork\n'
kb snapshot rm e2e-snap >/dev/null 2>&1; kb snapshot rm e2e-snap2 >/dev/null 2>&1
before_blobs="$(find "$STATE_DIR/sandbox-snapshots/blobs" -maxdepth 1 -name '*tar*' 2>/dev/null | wc -l | tr -d ' ')"
kb snapshot create e2e-p e2e-snap >/dev/null
has "snapshot ls lists it" "$(kb snapshot ls)" "e2e-snap"
kb create --name e2e-from --from e2e-snap >/dev/null 2>&1
eq "create --from has the snapshot's files" "$(kb exec e2e-from cat /root/state | tr '\n' ' ')" "survived again "
eq "and its settings" "$(kb exec e2e-from sh -c 'echo $KEEP')" "1"
kb exec e2e-from sh -c 'echo changed > /root/state'
eq "a box from a snapshot doesn't change its source" "$(kb exec e2e-p cat /root/state | head -1)" "survived"
kb fork e2e-p e2e-fork >/dev/null 2>&1
eq "fork copies the files" "$(kb exec e2e-fork head -1 /root/state)" "survived"
kb exec e2e-fork sh -c 'echo forked > /root/f'
kb exec e2e-p test -e /root/f && bad "fork is separate" "file leaked" || ok "fork is separate from its source"
kb snapshot export e2e-snap "$T/snap.tar"
[[ -s "$T/snap.tar" ]] && ok "snapshot export writes a file" || bad "snapshot export" "empty"
kb snapshot import "$T/snap.tar" e2e-snap2 >/dev/null
kb create --name e2e-imp --from e2e-snap2 >/dev/null 2>&1
eq "an imported snapshot boots with its files" "$(kb exec e2e-imp head -1 /root/state)" "survived"
kb snapshot import "$T/snap.tar" e2e-snap2 2>/dev/null && bad "import over an existing name" "allowed" || ok "import over an existing name is refused"
kb remove e2e-from e2e-fork e2e-imp e2e-p >/dev/null
kb snapshot rm e2e-snap e2e-snap2 >/dev/null
eq "unused layers are deleted" "$(find "$STATE_DIR/sandbox-snapshots/blobs" -maxdepth 1 -name '*tar*' 2>/dev/null | wc -l | tr -d ' ')" "$before_blobs"

printf '== network\n'
# A plain box: no network card, no proxy settings, and its proxy refuses all.
kb create --name e2e-n0 >/dev/null 2>&1
eq "a plain box has only loopback" "$(kb exec e2e-n0 sh -c 'ip -o link | grep -vc " lo:"')" "0"
eq "a plain box has no proxy settings" "$(kb exec e2e-n0 sh -c 'env | grep -ci proxy')" "0"
has "a plain box's proxy allows nothing" "$(kb exec e2e-n0 sh -c 'printf "CONNECT example.com:443 HTTP/1.1\r\n\r\n" | timeout 5 nc 127.0.0.1 1044')" "403"
eq "the Mac's port relay is not listening in a box" "$(kb exec e2e-n0 sh -c 'echo x | timeout 3 nc 127.0.0.1 1026 >/dev/null 2>&1; echo $?')" "1"
eq "no Mac services in a box" "$(kb exec e2e-n0 sh -c 'ls /run/host-services 2>/dev/null | wc -l' | tr -d ' ')" "0"
kb remove e2e-n0 >/dev/null

kb create --name e2e-n1 --allow-host example.com --allow-host '*.alpinelinux.org' --allow-host localtest.me >/dev/null 2>&1
has "an allowed host answers (http)" "$(kb exec e2e-n1 wget -qO- -T 10 http://example.com/)" "Example Domain"
has "a host not allowed is refused" "$(kb exec e2e-n1 sh -c 'wget -qO- -T 10 http://github.com/ 2>&1')" "403"
has "an address is refused" "$(kb exec e2e-n1 sh -c 'printf "GET http://1.1.1.1/ HTTP/1.1\r\nHost: 1.1.1.1\r\n\r\n" | timeout 5 nc 127.0.0.1 1044')" "not an allowed host name"
has "cloud metadata is refused" "$(kb exec e2e-n1 sh -c 'printf "GET http://169.254.169.254/latest/meta-data/ HTTP/1.1\r\nHost: 169.254.169.254\r\n\r\n" | timeout 5 nc 127.0.0.1 1044')" "403"
has "an allowed name that leads to this Mac is refused" "$(kb exec e2e-n1 sh -c 'printf "GET http://localtest.me/ HTTP/1.1\r\nHost: localtest.me\r\n\r\n" | timeout 5 nc 127.0.0.1 1044')" "private or local address"
has "an allowed host on another port is refused" "$(kb exec e2e-n1 sh -c 'printf "CONNECT example.com:22 HTTP/1.1\r\n\r\n" | timeout 5 nc 127.0.0.1 1044')" "403"
kb exec e2e-n1 apk add -q curl >/dev/null 2>&1 && ok "packages install from an allowed mirror" || bad "apk add through the proxy" "failed"
eq "https to an allowed host" "$(kb exec e2e-n1 curl -sS -o /dev/null -w '%{http_code}' https://example.com/)" "200"
has "policy check allows example.com" "$(kb policy check e2e-n1 GET https://example.com/)" "ALLOW"
kb policy offline e2e-n1 >/dev/null
has "policy offline blocks example.com" "$(kb exec e2e-n1 sh -c 'wget -qO- -T 10 http://example.com/ 2>&1')" "403"
kb remove e2e-n1 >/dev/null

printf '== Phase 1 hardening (--clone, --read-only-rootfs, export --policy-check)\n'
mkdir -p "$T/repo/.git/hooks"
echo "orig" > "$T/repo/file.txt"
echo "#!/bin/sh" > "$T/repo/.git/hooks/pre-commit"
kb create --name e2e-hard --clone "$T/repo:/work" --read-only-rootfs --pids-limit 128 --nofile 512 >/dev/null 2>&1
eq "--clone sees repo files" "$(kb exec e2e-hard cat /work/file.txt)" "orig"
eq "--clone strips .git/hooks" "$(kb exec e2e-hard sh -c 'test -e /work/.git/hooks && echo yes || echo no')" "no"
kb exec e2e-hard sh -c 'echo mutated > /work/file.txt && mkdir -p /work/out && echo patch > /work/out/patch.diff'
eq "--clone never mutates original host repo" "$(cat "$T/repo/file.txt")" "orig"
kb exec e2e-hard sh -c 'touch /etc/should-fail' 2>/dev/null && bad "--read-only-rootfs" "wrote to /etc" || ok "--read-only-rootfs blocks rootfs writes"
kb exec e2e-hard sh -c 'echo ok > /tmp/scratch' && ok "--read-only-rootfs keeps /tmp writable" || bad "--read-only-rootfs /tmp" "not writable"
kb export e2e-hard /work/out "$T/exported" --policy-check --keep-running >/dev/null
eq "export --policy-check delivers clean files" "$(cat "$T/exported/out/patch.diff")" "patch"
kb export e2e-hard /work "$T/exported-git" --policy-check --keep-running 2>"$T/exp-git.err" && bad "export --policy-check blocks .git" "allowed" || has "export --policy-check blocks .git" "$(cat "$T/exp-git.err")" ".git"
kb exec e2e-hard sh -c 'mkdir -p /work/out/.github/workflows && echo pwn > /work/out/.github/workflows/ci.yml'
kb export e2e-hard /work/out "$T/exported-bad" --policy-check 2>"$T/exp.err" && bad "export --policy-check blocks CI workflows" "allowed" || has "export --policy-check blocks CI workflows" "$(cat "$T/exp.err")" "CI workflow"
[[ ! -e "$T/exported-bad" ]] && ok "blocked export leaves no destination" || bad "blocked export" "left destination"
kb remove e2e-hard >/dev/null

printf '== secrets\n'
export E2E_TOKEN="e2e-real-secret-$RANDOM"
kb create --name e2e-sec --secret TOKEN=E2E_TOKEN@httpbin.org --allow-host '*.alpinelinux.org' --allow-host postman-echo.com >/dev/null 2>"$T/s.err" || printf 'create: %s\n' "$(cat "$T/s.err")"
ph="$(kb exec e2e-sec sh -c 'echo $TOKEN')"
has "the box sees a placeholder" "$ph" "kiri-secret-token-"
[[ "$ph" != *"$E2E_TOKEN"* ]] && ok "the real value is not in the box" || bad "secret in the box env" "$ph"
kb exec e2e-sec apk add -q curl >/dev/null 2>&1
has "reflected secret in upstream response is scrubbed back to placeholder" "$(kb exec e2e-sec sh -c 'curl -sS https://httpbin.org/headers -H "Authorization: Bearer $TOKEN"')" "Bearer kiri-secret-token-"
[[ "$(kb exec e2e-sec sh -c 'curl -sS https://httpbin.org/headers -H "Authorization: Bearer $TOKEN"')" != *"$E2E_TOKEN"* ]] && ok "real secret never reflects back into guest" || bad "secret reflection" "leaked real secret"
has "another host gets the placeholder only" "$(kb exec e2e-sec sh -c 'curl -sS https://postman-echo.com/headers -H "Authorization: Bearer $TOKEN"')" "Bearer kiri-secret-token-"
has "placeholder in URL query is refused" "$(kb exec e2e-sec sh -c 'curl -sS -i "https://httpbin.org/get?k=$TOKEN" 2>&1')" "403"
d="$(dirname "$(grep -l '"e2e-sec"' "$STATE_DIR"/sandboxes/*/box.json | head -n 1)")"
eq "the value is kept 0600 on the Mac" "$(stat -f %Lp "$d/secrets.json")" "600"
grep -q "$E2E_TOKEN" "$d/box.json" && bad "box.json" "has the value" || ok "box.json does not have the value"
eq "the box's authority key stays on the Mac" "$(kb exec e2e-sec sh -c 'grep -rl "PRIVATE KEY" /etc/ssl /usr/local/share 2>/dev/null | wc -l' | tr -d ' ')" "0"
kb remove e2e-sec >/dev/null

printf '== ports\n'
kb create --name e2e-p8 -p 18471:8080 >/dev/null 2>&1
kb exec -d e2e-p8 sh -c 'while true; do printf "HTTP/1.0 200 OK\r\n\r\nhi-from-box\n" | nc -l -p 8080; done' >/dev/null
sleep 0.5
eq "-p reaches a server in the box" "$(curl -sS -m 5 http://127.0.0.1:18471/)" "hi-from-box"
kb port e2e-p8 18472:8080 >/dev/null
eq "kiri box port adds one while it runs" "$(curl -sS -m 5 http://127.0.0.1:18472/)" "hi-from-box"
has "inspect shows its ports" "$(kb inspect e2e-p8)" '"18472:8080"'
lsof -nP -iTCP:18471 -sTCP:LISTEN | grep -q '127.0.0.1:18471' && ok "ports listen on this Mac's loopback only" || bad "loopback only" "$(lsof -nP -iTCP:18471 -sTCP:LISTEN)"
kb remove e2e-p8 >/dev/null; sleep 0.5
curl -sS -m 3 http://127.0.0.1:18471/ >/dev/null 2>&1 && bad "port after rm" "still answers" || ok "a removed box's ports close"

printf '== agents (kiri box claude)\n'
A="$T/My Shop"; mkdir -p "$A"; echo hello > "$A/README.md"
out="$(cd "$A" && env -u ANTHROPIC_API_KEY -u CLAUDE_CODE_OAUTH_TOKEN "$K" box claude -p hi 2>&1)"; code=$?
eq "no key on this Mac: refused" "$code" "1"
has "no key: says which variable to set" "$out" "ANTHROPIC_API_KEY"
out="$(cd ~ && ANTHROPIC_API_KEY=x "$K" box claude -p hi 2>&1)"; code=$?
eq "the home folder is refused" "$code" "1"
has "the home folder: says why" "$out" "home folder"
has "--help names the agent" "$(kb claude --help)" "Runs Claude Code in an isolated box"
export E2E_KEY_REAL="sk-ant-api03-e2e-not-a-real-key"
out="$(cd "$A" && ANTHROPIC_API_KEY="$E2E_KEY_REAL" "$K" box claude --name claude-my-shop --live --keep --allow-host example.com -p hi 2>&1 </dev/null)"
has "it starts in a box named after the folder" "$out" "box claude-my-shop"
has "a made-up key reaches the API and is refused there" "$out" "Invalid API key"
eq "the folder is the box's /work/NAME" "$(kb exec claude-my-shop cat /work/my-shop/README.md)" "hello"
eq "it runs as a plain user" "$(kb exec claude-my-shop id -un)" "node"
[[ "$(kb exec claude-my-shop sh -c 'echo $ANTHROPIC_API_KEY')" != *e2e-not-a-real* ]] && ok "the box holds a placeholder, not the key" || bad "placeholder" "the key is in the box"
has "--allow-host adds to its list" "$(kb inspect claude-my-shop)" '"example.com"'
has "its model's host is on the list" "$(kb inspect claude-my-shop)" '"api.anthropic.com"'
kb exec claude-my-shop sh -c 'echo made > /work/my-shop/from-box'
eq "what it writes lands in the folder" "$(cat "$A/from-box")" "made"
kb exec claude-my-shop curl -sS -m 5 -o /dev/null https://not-allowed.example.org 2>/dev/null && bad "a host off the list" "reached" || ok "a host off the list is refused"
kb remove claude-my-shop >/dev/null
out="$(cd "$A" && ANTHROPIC_API_KEY="$E2E_KEY_REAL" "$K" box claude --read-only --only-model --version 2>&1 </dev/null)"
has "arguments go to the agent" "$out" "(Claude Code)"
eq "the box is gone afterwards" "$(kb ls -q | grep -c '^claude-my-shop$')" "0"

printf '== rm\n'
kb remove e2e-a >/dev/null
eq "rm deletes the box" "$(kb ls -q | grep -c '^e2e-a$')" "0"
kb exec e2e-a true 2>/dev/null && bad "exec into a removed box" "ran" || ok "exec into a removed box is refused"

printf '\n%s passed, %s failed\n' "$pass" "$fail"
(( fail == 0 ))
