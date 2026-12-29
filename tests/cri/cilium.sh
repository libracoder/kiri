#!/usr/bin/env bash
# Live validation for Cilium CNI on a Linux Kubernetes node running Kiri CRI
# (kubeadm, k3s, or k0s; see issue #1710 and docs/kubernetes-node.md).
#
# Prerequisites:
#   - Running Kubernetes node backed by Kiri CRI (`unix:///run/kiri/cri.sock`)
#   - Cilium installed and `KUBECTL` (default: `kubectl`, or `k0s kubectl`)
#     and `cilium` CLI on PATH.
#
# Usage:
#   sudo KUBECTL="k0s kubectl" KUBECONFIG=/root/.kubeconfig bash tests/cri/cilium.sh
set -euo pipefail

KUBECTL=${KUBECTL:-kubectl}
CILIUM_IMAGE=${CILIUM_IMAGE:-quay.io/cilium/cilium:v1.20.3}
NS="kiri-cilium-test-$$"

cleanup() {
  $KUBECTL delete namespace "$NS" --ignore-not-found --wait=false >/dev/null 2>&1 || true
}

pass() { printf 'PASS %s\n' "$*"; }
fail() { printf 'FAIL %s\n' "$*" >&2; exit 1; }

echo "=== 1. Cilium readiness ==="
cilium status --wait --wait-duration=120s
pass "cilium status OK"

$KUBECTL create namespace "$NS"
trap cleanup EXIT

echo "=== 2. Pod-to-pod, ClusterIP Service, and CoreDNS ==="
$KUBECTL -n "$NS" run srv --image=nginx:alpine --port=80 --expose=true --restart=Never
$KUBECTL -n "$NS" wait --for=condition=Ready pod/srv --timeout=90s
$KUBECTL -n "$NS" run cli --image=busybox:1.36 --rm --attach --restart=Never -- sh -c "
  set -e
  nslookup srv.${NS}.svc.cluster.local
  wget -qO- -T5 http://srv.${NS}.svc.cluster.local/ | grep -q 'Welcome to nginx'
  out=\$(wget -S -O /dev/null -T5 http://srv.${NS}.svc.cluster.local/index.html 2>&1)
  printf '%s\n' \"\$out\" | grep -Eq '^[[:space:]]*HTTP/[0-9.]+ 200([[:space:]]|\$)'
" </dev/null
pass "pod-to-service and CoreDNS over Cilium"

echo "=== 3. Cilium L3/L4 + L7 Envoy NetworkPolicy ==="
cat <<EOF | $KUBECTL -n "$NS" apply -f -
apiVersion: cilium.io/v2
kind: CiliumNetworkPolicy
metadata:
  name: allow-only-get-root
spec:
  endpointSelector:
    matchLabels:
      run: srv
  ingress:
  - fromEndpoints:
    - matchLabels:
        app: allowed-client
    toPorts:
    - ports:
      - port: "80"
        protocol: TCP
      rules:
        http:
        - method: GET
          path: "/"
EOF
sleep 3
$KUBECTL -n "$NS" run cli-ok --labels=app=allowed-client --image=busybox:1.36 --rm --attach --restart=Never -- sh -c "
  set -e
  wget -qO- -T5 http://srv.${NS}.svc.cluster.local/ | grep -q 'Welcome to nginx'
  # /index.html returns HTTP 200 directly from nginx (verified in step 2), so
  # a non-zero exit with an HTTP 403 status line proves Cilium Envoy is
  # actively enforcing the L7 HTTP path rule.
  rc=0
  out=\$(wget -S -O /dev/null -T5 http://srv.${NS}.svc.cluster.local/index.html 2>&1) || rc=\$?
  [ \"\$rc\" -ne 0 ]
  printf '%s\n' \"\$out\" | grep -Eq '^[[:space:]]*HTTP/[0-9.]+ 403([[:space:]]|\$)'
" </dev/null
$KUBECTL -n "$NS" run cli-no --labels=app=denied-client --image=busybox:1.36 --rm --attach --restart=Never -- sh -c "
  if wget -qO- -T3 http://srv.${NS}.svc.cluster.local/ 2>/dev/null; then
    exit 1
  fi
" </dev/null
$KUBECTL -n "$NS" delete ciliumnetworkpolicy allow-only-get-root
pass "Cilium L3/L4 + L7 Envoy NetworkPolicy"

echo "=== 4. RuntimeDefault seccomp with Cilium capabilities (CAP_SYS_ADMIN + CAP_SYSLOG) ==="
cat <<EOF | $KUBECTL -n "$NS" apply -f -
apiVersion: v1
kind: Pod
metadata:
  name: bpf-seccomp-probe
spec:
  hostNetwork: true
  restartPolicy: Never
  securityContext:
    seccompProfile:
      type: RuntimeDefault
  containers:
  - name: probe
    image: ${CILIUM_IMAGE}
    command: ["sh", "-c", "bpftool prog list >/dev/null && echo BPF_ALLOWED"]
    securityContext:
      capabilities:
        drop: ["ALL"]
        add: ["SYS_ADMIN", "NET_ADMIN", "SYSLOG"]
EOF
for _ in $(seq 1 60); do
  phase=$($KUBECTL -n "$NS" get pod bpf-seccomp-probe -o jsonpath='{.status.phase}' 2>/dev/null || true)
  [ "$phase" = "Succeeded" ] || [ "$phase" = "Failed" ] && break
  sleep 1
done
logs=$($KUBECTL -n "$NS" logs bpf-seccomp-probe 2>&1 || true)
printf '%s\n' "$logs" | grep -q 'BPF_ALLOWED' || fail "RuntimeDefault seccomp blocked bpf(2) with CAP_SYS_ADMIN: $logs"
pass "RuntimeDefault seccomp allows bpf(2) with CAP_SYS_ADMIN"

if command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet kiri; then
  echo "=== 5. Zero-restart Kiri daemon restart with running Cilium pods ==="
  before=$($KUBECTL -n kube-system get pods -l k8s-app=cilium -o jsonpath='{range .items[*]}{.metadata.name}={.status.containerStatuses[0].restartCount} {end}')
  [ -n "$before" ] || fail "no running Cilium pods found before kiri.service restart"
  systemctl restart kiri
  sleep 5
  cilium status --wait --wait-duration=60s >/dev/null
  after=$($KUBECTL -n kube-system get pods -l k8s-app=cilium -o jsonpath='{range .items[*]}{.metadata.name}={.status.containerStatuses[0].restartCount} {end}')
  [ "$before" = "$after" ] || fail "Cilium pods restarted across kiri.service restart ($before -> $after)"
  pass "zero-restart daemon adoption with Cilium"
fi

echo "ALL CILIUM CRI CHECKS PASSED"
