#!/usr/bin/env bash
# kiri box end-to-end test on Linux (bare metal, shared cloud VMs without
# /dev/kvm, Lima, or WSL 2).
#
#   tests/box-linux-e2e.sh [path/to/kiri]
#
# Runs entirely inside an isolated temporary HOME (reusing cached images from
# the caller's .local via a symlink into the test's isolated sandbox-store) so
# it never touches or reaps the caller's real ~/.kiri state, boxes, or pool
# settings.
set -uo pipefail

K=${1:-$(command -v kiri || echo /usr/local/bin/kiri)}
ORIG_HOME="$HOME"
PREFIX="lxe2e-$$"
T=$(mktemp -d) || exit 1
[ -n "$T" ] && [ -d "$T" ] || exit 1
TEST_HOME="$T/home"
SYM_HOME="$T/sym-home"
STATE_DIR="$TEST_HOME/.kiri"
pass=0
fail=0

mkdir -p "$TEST_HOME/.kiri/sandboxes" || { rm -rf "$T"; exit 1; }
if [ -d "$ORIG_HOME/.local" ]; then
    ln -s "$ORIG_HOME/.local" "$TEST_HOME/.local" || { rm -rf "$T"; exit 1; }
fi
printf '{"size":0,"image":"alpine","cpus":2,"memory_mib":1024}\n' > "$TEST_HOME/.kiri/sandboxes/pool.json" || { rm -rf "$T"; exit 1; }
export HOME="$TEST_HOME"

ok()  { printf 'PASS %s\n' "$1"; pass=$((pass + 1)); }
bad() { printf 'FAIL %s: %s\n' "$1" "$2"; fail=$((fail + 1)); }
eq()  { if [ "$2" = "$3" ]; then ok "$1"; else bad "$1" "got [$2] want [$3]"; fi; }
has() { case "$2" in *"$3"*) ok "$1" ;; *) bad "$1" "[$2] has no [$3]" ;; esac; }
kb()  { HOME="$TEST_HOME" "$K" box "$@"; }

cleanup() {
    for b in $(HOME="$TEST_HOME" "$K" box ls -q 2>/dev/null | grep "^${PREFIX}-" || true); do
        HOME="$TEST_HOME" "$K" box remove "$b" >/dev/null 2>&1 || true
    done
    if [ -L "$SYM_HOME/.kiri" ]; then
        for b in $(HOME="$SYM_HOME" "$K" box ls -q 2>/dev/null | grep "^${PREFIX}-" || true); do
            HOME="$SYM_HOME" "$K" box remove "$b" >/dev/null 2>&1 || true
        done
    fi
    rm -rf "$T"
}
trap cleanup EXIT

echo "== create, isolated netns, and portable cp/--copy"
mkdir -p "$T/in/sub"
printf 'one\n' > "$T/in/a.txt"
printf 'two\n' > "$T/in/sub/b.txt"
kb create --name "${PREFIX}-a" --copy "$T/in:/copied" >/dev/null 2>&1
eq "create succeeds on Linux without /dev/kvm" "$(kb ls -q | grep -c "^${PREFIX}-a$")" "1"
eq "--copy packs directory portably (no bsdtar dependency)" "$(kb exec "${PREFIX}-a" cat /copied/sub/b.txt)" "two"
eq "isolated netns has lo only" "$(kb exec "${PREFIX}-a" sh -c 'ls /sys/class/net | tr "\n" " "')" "lo "
kb cp "$T/in/a.txt" "${PREFIX}-a":/tmp/
eq "cp file into directory" "$(kb exec "${PREFIX}-a" cat /tmp/a.txt)" "one"
kb cp "$T/in/a.txt" "${PREFIX}-a":/tmp/renamed.txt
eq "cp file with rename" "$(kb exec "${PREFIX}-a" cat /tmp/renamed.txt)" "one"
kb cp "$T/in" "${PREFIX}-a":/tmp/tree
eq "cp directory tree" "$(kb exec "${PREFIX}-a" cat /tmp/tree/sub/b.txt)" "two"
kb cp "${PREFIX}-a":/tmp/renamed.txt "$T/out.txt"
eq "cp out single file" "$(cat "$T/out.txt")" "one"
kb cp / "${PREFIX}-a":/tmp/ 2>/dev/null && bad "cp / refused" "allowed" || ok "cp / is refused"

echo "== mounts (ro, rw, nosuid, nodev) and clone/export"
mkdir -p "$T/rodir" "$T/rwdir" "$T/repo/.git/hooks"
printf 'ro-data\n' > "$T/rodir/f"
printf 'orig\n' > "$T/repo/file.txt"
printf '#!/bin/sh\n' > "$T/repo/.git/hooks/pre-commit"
kb create --name "${PREFIX}-m" \
    --mount "$T/rodir:/ro:ro" \
    --mount "$T/rwdir:/rw:rw" \
    --clone "$T/repo:/work" \
    --read-only-rootfs \
    --pids-limit 128 \
    --nofile 512 >/dev/null 2>&1
eq "ro mount readable" "$(kb exec "${PREFIX}-m" cat /ro/f)" "ro-data"
kb exec "${PREFIX}-m" sh -c 'echo x > /ro/f' 2>/dev/null && bad "ro mount writable" "allowed" || ok "ro mount blocks writes"
kb exec "${PREFIX}-m" sh -c 'echo ok > /rw/w' && eq "rw mount writable" "$(cat "$T/rwdir/w")" "ok" || bad "rw mount" "write failed"
has "rw bind mount has nosuid,nodev" "$(kb exec "${PREFIX}-m" sh -c 'awk "\$2==\"/rw\"{print \$4}" /proc/mounts')" "nosuid"
has "rw bind mount has nodev" "$(kb exec "${PREFIX}-m" sh -c 'awk "\$2==\"/rw\"{print \$4}" /proc/mounts')" "nodev"
eq "--clone strips .git/hooks" "$(kb exec "${PREFIX}-m" sh -c 'test -e /work/.git/hooks && echo yes || echo no')" "no"
kb exec "${PREFIX}-m" sh -c 'echo mutated > /work/file.txt && mkdir -p /work/out && echo patch > /work/out/p.diff'
eq "--clone never mutates host repo" "$(cat "$T/repo/file.txt")" "orig"
kb exec "${PREFIX}-m" sh -c 'touch /etc/should-fail' 2>/dev/null && bad "--read-only-rootfs" "wrote /etc" || ok "--read-only-rootfs blocks rootfs writes"
kb export "${PREFIX}-m" /work/out "$T/exported" --policy-check --keep-running >/dev/null
eq "export --policy-check delivers clean files" "$(cat "$T/exported/out/p.diff")" "patch"
kb remove "${PREFIX}-m" >/dev/null

echo "== non-root clone ownership, fork, symlinked ~/.kiri, and confinement"
kb create --name "${PREFIX}-nr" -u 1000:1000 --clone "$T/repo:/work" --pids-limit 128 >/dev/null 2>&1
eq "non-root user reads cloned workspace" "$(kb exec "${PREFIX}-nr" cat /work/file.txt)" "orig"
kb exec "${PREFIX}-nr" sh -c 'echo nr-write > /work/from-nr.txt' && eq "non-root user writes cloned workspace" "$(kb exec "${PREFIX}-nr" cat /work/from-nr.txt)" "nr-write" || bad "non-root clone write" "failed"
kb fork "${PREFIX}-nr" "${PREFIX}-nr-fork" >/dev/null 2>&1
eq "fork preserves non-root workspace readability" "$(kb exec "${PREFIX}-nr-fork" cat /work/from-nr.txt)" "nr-write"
kb exec "${PREFIX}-nr-fork" sh -c 'echo fork-write > /work/from-fork.txt' && eq "fork preserves non-root workspace writability" "$(kb exec "${PREFIX}-nr-fork" cat /work/from-fork.txt)" "fork-write" || bad "fork non-root write" "failed"
has "seccomp filter active" "$(kb exec "${PREFIX}-nr" grep '^Seccomp:' /proc/self/status)" "2"
if [ "$(cat /sys/module/apparmor/parameters/enabled 2>/dev/null || echo N)" = "Y" ]; then
    has "AppArmor kiri-default enforced" "$(kb exec "${PREFIX}-nr" cat /proc/self/attr/current)" "kiri-default (enforce)"
fi
kb remove "${PREFIX}-nr-fork" >/dev/null
kb remove "${PREFIX}-nr" >/dev/null

# Real symlinked `$HOME/.kiri` (via isolated `$SYM_HOME`) must work with
# `--clone`, `--volume`, and `--read-only-rootfs` without touching real `$HOME`.
mkdir -p "$T/real-state/sandboxes" "$SYM_HOME"
ln -s "$T/real-state" "$SYM_HOME/.kiri"
if [ -d "$TEST_HOME/.kiri/sandbox-store" ]; then
    cp -a "$TEST_HOME/.kiri/sandbox-store" "$T/real-state/sandbox-store" || { rm -rf "$T"; exit 1; }
elif [ -d "$ORIG_HOME/.local" ]; then
    ln -s "$ORIG_HOME/.local" "$SYM_HOME/.local"
fi
printf '{"size":0,"image":"alpine","cpus":2,"memory_mib":1024}\n' > "$T/real-state/sandboxes/pool.json"
HOME="$SYM_HOME" "$K" box create --name "${PREFIX}-sym" --clone "$T/repo:/work" --volume "${PREFIX}-vol:/vol" --read-only-rootfs >/dev/null 2>&1
eq "symlinked ~/.kiri stores box in symlink target" "$(find "$T/real-state/sandboxes" -maxdepth 2 -name box.json 2>/dev/null | wc -l | tr -d ' ')" "1"
eq "symlinked ~/.kiri boots cloned box" "$(HOME="$SYM_HOME" "$K" box exec "${PREFIX}-sym" cat /work/file.txt)" "orig"
HOME="$SYM_HOME" "$K" box exec "${PREFIX}-sym" sh -c 'echo vol-ok > /vol/check' && eq "symlinked ~/.kiri volume writable" "$(cat "$T/real-state/sandbox-volumes/${PREFIX}-vol/check")" "vol-ok" || bad "symlinked ~/.kiri volume write" "failed"
has "symlinked ~/.kiri volume ls shows USED BY" "$(HOME="$SYM_HOME" "$K" box volume ls)" "${PREFIX}-sym"
HOME="$SYM_HOME" "$K" box remove "${PREFIX}-sym" >/dev/null
HOME="$SYM_HOME" "$K" box volume rm "${PREFIX}-vol" >/dev/null

echo "== L7 network policy and ports"
kb create --name "${PREFIX}-net" --allow-host example.com -p 18571:8080 >/dev/null 2>&1
kb exec -d "${PREFIX}-net" sh -c 'while true; do printf "HTTP/1.0 200 OK\r\n\r\nhello-linux-box\n" | nc -l -p 8080; done' >/dev/null
sleep 0.4
eq "-p forwards loopback port" "$(curl -sS -m 5 http://127.0.0.1:18571/)" "hello-linux-box"
kb exec "${PREFIX}-net" sh -c 'wget -qO- -T 5 http://169.254.169.254/latest/meta-data/' 2>/dev/null && bad "metadata blocked" "reached" || ok "metadata IP blocked"
kb policy offline "${PREFIX}-net" >/dev/null
kb exec "${PREFIX}-net" sh -c 'wget -qO- -T 5 http://example.com/' 2>/dev/null && bad "offline policy" "reached" || ok "policy offline blocks egress"
kb remove "${PREFIX}-net" >/dev/null

echo "== double SIGKILL orphan cgroup and mount sweep"
kb create --name "${PREFIX}-kill" >/dev/null 2>&1
box_id=$(kb inspect "${PREFIX}-kill" | sed -n 's/.*"id": *"\([^"]*\)".*/\1/p' | head -1)
box_dir="$STATE_DIR/sandboxes/$box_id"
kb exec -d "${PREFIX}-kill" sh -c 'sleep 300' >/dev/null
sleep 0.3
serve_pid=$(cat "$box_dir/pid")
cg_path=$(cat "$box_dir/agent-data/box.cgroup" 2>/dev/null || true)
has "box.cgroup uses box-<id> naming" "$cg_path" "box-$box_id"
before_procs=$(find "$cg_path" -name cgroup.procs -exec cat {} + 2>/dev/null | wc -l | tr -d ' ')
[ "$before_procs" -ge 1 ] && ok "container process runs inside box-<id> cgroup" || bad "container cgroup" "no procs in $cg_path"
pkill -9 -P "$serve_pid" 2>/dev/null || true
kill -9 "$serve_pid" 2>/dev/null || true
sleep 0.2
kb remove "${PREFIX}-kill" >/dev/null 2>&1
eq "rm cleans directory after double SIGKILL" "$(test -e "$box_dir" && echo exists || echo gone)" "gone"
if [ -n "$cg_path" ]; then
    eq "rm removes box cgroup after double SIGKILL" "$(test -e "$cg_path" && echo exists || echo gone)" "gone"
fi
leftover=$(grep -F "$box_dir" /proc/self/mountinfo 2>/dev/null | wc -l | tr -d ' ')
eq "no leftover mounts in /proc/self/mountinfo" "$leftover" "0"

kb remove "${PREFIX}-a" >/dev/null
echo
printf '%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" -eq 0 ]
