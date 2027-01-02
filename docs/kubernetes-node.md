# Kiri as a Linux Kubernetes Node Runtime

Kiri runs natively on Linux hosts (`x86_64` and `arm64`, Debian/Ubuntu, Fedora/RHEL/Rocky, Alpine/OpenRC, Buildroot, and other cgroup v2 Linux distributions) as a standalone Kubernetes CRI v1 container runtime on `unix:///run/kiri/cri.sock`.

## Setup (systemd Linux)

1. Install Kiri (`kiri-lite` or `kiri` `.deb`/`.rpm`, or `/usr/bin/kiri` + `/usr/bin/kiri-init` + `kiri.service`).
2. Install CNI plugins into `/opt/cni/bin` and configure a CNI network in `/etc/cni/net.d` (for example Cilium, Calico, Flannel, or bridge/portmap/loopback).
3. Enable node mode:

```sh
sudo kiri node enable --yes
```

`kiri node enable` writes `node = true` in `/etc/kiri/cri.toml` and installs the systemd drop-in (`/etc/systemd/system/kiri.service.d/node.conf`) setting `KillMode=process`, `RestartPreventExitStatus=78`, and `ManagedOOMPreference=omit`, so per-pod `kiri-keeper` processes survive daemon upgrades and restarts without restarting running pods.

In node mode, Kiri leaves its `*.kiri.local` HTTP/HTTPS domain routers off by default so host ports `80` and `443` remain free for Kubernetes `hostNetwork` ingress controllers (Traefik, NGINX, Envoy). Run `sudo kiri domains on` or `sudo kiri domains set --http 8080 --https 8443` to opt back in.

4. Point kubelet (`kubeadm`, `KubeSolo`, `k3s`, `RKE2`, `k0s`, `MicroK8s`, AWS EKS custom AMI / nodeadm, or standalone kubelet) at Kiri's CRI socket:

- **KubeSolo**: `kubesolo --container-runtime-endpoint=unix:///run/kiri/cri.sock`
- **kubeadm**: `kubeadm init --cri-socket=unix:///run/kiri/cri.sock` (or `nodeRegistration.criSocket: unix:///run/kiri/cri.sock` in `InitConfiguration`/`JoinConfiguration`)
- **k3s**: `k3s server --container-runtime-endpoint=unix:///run/kiri/cri.sock`
- **RKE2**: `container-runtime-endpoint: unix:///run/kiri/cri.sock` in `/etc/rancher/rke2/config.yaml`
- **k0s**: `k0s controller --single --cri-socket remote:unix:///run/kiri/cri.sock` (or `k0s worker --cri-socket remote:unix:///run/kiri/cri.sock`)
- **AWS EKS (`nodeadm` / custom kubelet)**: set `containerRuntimeEndpoint: unix:///run/kiri/cri.sock` in `KubeletConfiguration` (or `--container-runtime-endpoint=unix:///run/kiri/cri.sock`)

Verify runtime readiness and advertised features:

```sh
sudo crictl -r unix:///run/kiri/cri.sock info
```

## Setup (non-systemd Linux: Alpine / OpenRC, runit, s6, Buildroot)

Kiri does not require systemd to run a Kubernetes node. When `/run/systemd/system` is absent, Kiri automatically uses the `cgroupfs` driver (Docker/agent containers under `/sys/fs/cgroup/kiri`, CRI pod keepers under `/sys/fs/cgroup/kiri-pods` or the kubelet-supplied `cgroup_parent`), leaves ports `80` and `443` free in node mode, and runs per-pod `kiri-keeper` processes independently of the daemon supervisor.

### Quick start (`kiri daemon --node`)

1. Install the static `kiri` and `kiri-init` binaries onto the host (for example `/usr/local/bin/kiri` and `/usr/local/bin/kiri-init`, extracted from the `kiri-lite` `.deb`/`.rpm` package or built from source with `cargo xtask linux`) and make sure cgroup v2 is mounted at `/sys/fs/cgroup`.
2. Install CNI plugins into `/opt/cni/bin` and configure a CNI network in `/etc/cni/net.d` (otherwise CRI reports `NetworkPluginNotReady`; KubeSolo installs its own CNI configuration automatically).
3. Start the daemon directly in node mode under your supervisor (runit, s6, supervisord, sysvinit, or OpenRC):

```sh
sudo KIRI_SOCKET=/run/kiri/docker.sock HOME=/var/lib/kiri-daemon kiri daemon --node
```

Alternatively, persist `node = true` in `/etc/kiri/cri.toml` with `sudo kiri node enable --yes` and start `kiri daemon` without `--node`. Note that `--node` takes precedence over `/etc/kiri/cri.toml`.

4. Point KubeSolo (or kubelet) at `unix:///run/kiri/cri.sock`:

```sh
kubesolo --container-runtime-endpoint=unix:///run/kiri/cri.sock
```

### Alpine Linux (OpenRC)

A sample OpenRC service script ships at `contrib/linux/kiri.openrc`:

```sh
sudo install -m 0755 contrib/linux/kiri.openrc /etc/init.d/kiri
sudo rc-update add kiri default
sudo rc-service kiri start
```

Override defaults (`KIRI_BIN`, `KIRI_OPTS`, `KIRI_SOCKET`, `KIRI_SOCKET_GROUP`, `KIRI_HOME`, `rc_ulimit`) in `/etc/conf.d/kiri`. `KIRI_SOCKET_GROUP` is unset by default so the service starts cleanly on stock Alpine (create a group with `addgroup -S kiri` and set `KIRI_SOCKET_GROUP="kiri"` in `/etc/conf.d/kiri` if non-root users need Docker socket access). Because the script sets `rc_cgroup_cleanup="no"` and uses `supervise-daemon`, running per-pod `kiri-keeper` processes survive daemon restarts without restarting pods even when `/etc/rc.conf` enables `rc_cgroup_cleanup="yes"`. To run standalone Docker mode or let `/etc/kiri/cri.toml` control node mode, set `KIRI_OPTS=""` in `/etc/conf.d/kiri` and restart the service.

## Node Configuration (`/etc/kiri/cri.toml`)

All Linux node runtime settings live in `/etc/kiri/cri.toml`:

```toml
node = true

# Optional: custom kubelet --root-dir (for example NVMe instance storage on EKS
# or a relocated kubelet). Automatically allows CSI raw block volumes under
# <kubelet_root>/ and defaults seccomp_root to <kubelet_root>/seccomp.
# Standard kubelet paths (/var/lib/kubelet, /var/lib/k0s/kubelet,
# /var/lib/rancher/k3s/agent/kubelet, /var/lib/rancher/rke2/agent/kubelet,
# /var/snap/microk8s/common/var/lib/kubelet) are built in.
# Changing kubelet_root takes effect after `sudo systemctl restart kiri` for
# newly created pods (recreate existing pods whose keeper predates the change).
# kubelet_root = "/mnt/kubelet"

# Optional: explicit Localhost seccomp profile root (overrides <kubelet_root>/seccomp).
# seccomp_root = "/var/lib/kubelet/seccomp"

# Optional: custom CNI paths (defaults: /etc/cni/net.d and /opt/cni/bin).
# cni_conf_dir = "/etc/cni/net.d"
# cni_bin_dirs = "/opt/cni/bin"

# Optional: extra trusted Localhost seccomp roots (for example Security Profiles Operator).
# [[seccomp_trusted_root]]
# path = "/var/lib/security-profiles-operator"
# owners = [0, 65535]
```

## Using Cilium as CNI (kubeadm, k3s, RKE2, k0s, AWS EKS)

Kiri CRI supports Cilium across standard Linux Kubernetes distributions and cloud nodes (live-tested with Cilium 1.20 on both `k3s` and `k0s` / Kubernetes 1.37), including eBPF TCX datapath, L3/L4 and L7 Envoy NetworkPolicy, `kubeProxyReplacement=true` (cgroup v2 socket-LB), eBPF masquerading (`bpf.masquerade=true`), CNI chaining (such as AWS VPC CNI + Cilium), and zero-restart Kiri daemon upgrades while Cilium pods stay running.

### Prerequisites

- Linux kernel with eBPF and cgroup v2 (`stat -fc %T /sys/fs/cgroup` prints `cgroup2fs`).
- `bpffs` mounted at `/sys/fs/bpf` (if not already mounted: `sudo mount -t bpf bpf /sys/fs/bpf`).
- If kubelet uses a non-default `--root-dir` (for example `k0s`'s `/var/lib/k0s/kubelet` or an EKS NVMe volume `/mnt/kubelet`) and pods use `Localhost` seccomp profiles or CSI raw block volumes, set `kubelet_root = "<path>"` in `/etc/kiri/cri.toml`.

### kubeadm + Cilium

```sh
sudo kubeadm init --cri-socket=unix:///run/kiri/cri.sock --skip-phases=addon/kube-proxy
cilium install \
  --set kubeProxyReplacement=true \
  --set k8sServiceHost=<API_SERVER_IP> \
  --set k8sServicePort=6443 \
  --set bpf.masquerade=true
cilium status --wait
```

(To keep kube-proxy, omit `--skip-phases=addon/kube-proxy`, `--set kubeProxyReplacement=true`, and `--set bpf.masquerade=true`.)

### k3s + Cilium

```sh
curl -sfL https://get.k3s.io | sh -s - \
  --container-runtime-endpoint=unix:///run/kiri/cri.sock \
  --flannel-backend=none \
  --disable-network-policy \
  --disable-kube-proxy

sudo KUBECONFIG=/etc/rancher/k3s/k3s.yaml cilium install \
  --set kubeProxyReplacement=true \
  --set k8sServiceHost=<NODE_IP> \
  --set k8sServicePort=6443 \
  --set bpf.masquerade=true
sudo KUBECONFIG=/etc/rancher/k3s/k3s.yaml cilium status --wait
```

### RKE2 + Cilium

In `/etc/rancher/rke2/config.yaml`:

```yaml
container-runtime-endpoint: unix:///run/kiri/cri.sock
cni: cilium
```

To run RKE2 with kube-proxy-less Cilium, add `disable-kube-proxy: true` to `/etc/rancher/rke2/config.yaml` and create `/var/lib/rancher/rke2/server/manifests/rke2-cilium-config.yaml` before starting RKE2:

```yaml
apiVersion: helm.cattle.io/v1
kind: HelmChartConfig
metadata:
  name: rke2-cilium
  namespace: kube-system
spec:
  valuesContent: |-
    kubeProxyReplacement: true
    k8sServiceHost: localhost
    k8sServicePort: 6443
```

### k0s + Cilium

1. Configure `k0s` to delegate CNI networking to Cilium (`/etc/k0s/k0s.yaml`):

```yaml
apiVersion: k0s.k0sproject.io/v1beta1
kind: ClusterConfig
metadata:
  name: kiri-cilium
spec:
  network:
    provider: custom
    # Uncomment for kube-proxy-less Cilium (kubeProxyReplacement=true):
    # kubeProxy:
    #   disabled: true
```

2. Install and start `k0s` pointing at Kiri's CRI socket:

```sh
sudo k0s install controller --single -c /etc/k0s/k0s.yaml --cri-socket remote:unix:///run/kiri/cri.sock
sudo k0s start
```

3. Install Cilium:

```sh
mkdir -p ~/.kube
[ ! -e ~/.kube/k0s.yaml ] && (umask 077; tmp=$(mktemp ~/.kube/k0s.yaml.XXXXXX) && sudo k0s kubeconfig admin > "$tmp" && mv "$tmp" ~/.kube/k0s.yaml || { rm -f "$tmp"; exit 1; })
KUBECONFIG=~/.kube/k0s.yaml cilium install
# Or with kube-proxy replacement and eBPF masquerading:
# KUBECONFIG=~/.kube/k0s.yaml cilium install --set kubeProxyReplacement=true --set k8sServiceHost=<NODE_IP> --set k8sServicePort=6443 --set bpf.masquerade=true
KUBECONFIG=~/.kube/k0s.yaml cilium status --wait
```

### AWS EKS + Cilium (ENI Mode or AWS VPC CNI Chaining)

Kiri's CNI implementation supports both Cilium deployment models on EKS worker nodes:

- **Cilium ENI native mode** (replaces `aws-node`):
  ```sh
  cilium install --set eni.enabled=true --set ipam.mode=eni --set routingMode=native
  ```
- **AWS VPC CNI chaining mode** (keeps `aws-node` IPAM; Cilium reads `10-aws.conflist`, preserves its existing plugins, for example `aws-cni`, `egress-cni`, and `portmap`, appends `cilium-cni` at the end, and writes `05-cilium.conflist` with verbatim `prevResult` forwarding):
  ```sh
  cilium install --set cni.chainingMode=aws-cni --set cni.exclusive=false \
    --set enableIPv4Masquerade=false --set routingMode=native
  ```

Cilium installs `/opt/cni/bin/cilium-cni` and `/etc/cni/net.d/05-cilium.conflist` (backing up prior configs as `*.cilium_bak`, which Kiri ignores, or chaining prior plugins into `05-cilium.conflist`). Kiri automatically reloads any CNI plugin binary when upgraded in place even if the `.conflist` file is unchanged, and honors `CAP_SYS_ADMIN` / `CAP_BPF` / `CAP_PERFMON` / `CAP_SYSLOG` under `RuntimeDefault` seccomp.

## Supported Kubernetes CRI Features (Tested Through Kubernetes 1.37)

- **Per-pod keepers (`kiri-keeper`)**: Each pod runs under an isolated keeper process with `CLONE_PIDFD` process tracking, zero-allocation CRI log streaming, and daemon restart adoption with zero pod restarts.
- **CNI networking**: Full CNI v0.3.1 through v1.0.0 lifecycle (`ADD`, `DEL`, `CHECK`, `STATUS`, `GC`, `VERSION`), dual-stack IPv4/IPv6, `portMappings`, bandwidth annotations, and Cilium/Calico/Flannel compatibility.
- **Systemd and cgroupfs cgroup v2 drivers**: Transient systemd scopes per container and pod sandbox on systemd hosts (`cgroup_parent`, `cpu`, `memory`, `pids`, `oom_score_adj`, `cpuset.cpus`, `cpuset.mems`, and `hugetlb.<size>.max`), with automatic fallback to `cgroupfs` under `/sys/fs/cgroup/kiri` on non-systemd Linux hosts (Alpine/OpenRC, runit, s6, Buildroot) or when `KIRI_CGROUP_DRIVER=cgroupfs` is set.
- **User Namespaces (`hostUsers: false`, KEP-127)**:
  - Advertised via `RuntimeHandlerFeatures.user_namespaces: true` when the host kernel supports `open_tree`, `move_mount`, and `mount_setattr(MOUNT_ATTR_IDMAP)`.
  - Zero-copy ID-mapped overlayfs lower layers (`MOUNT_ATTR_IDMAP`), container-owned `upper`/`work`, ID-mapped volume bind mounts (`uid_mappings`/`gid_mappings`), and `exec` into user-namespace containers.
  - Refuses privileged containers, `hostPID`, and `hostIPC` inside user-namespace pods.
- **Recursive Read-Only Mounts (`recursiveReadOnly: Enabled`, KEP-3857)**:
  - Advertised via `RuntimeHandlerFeatures.recursive_read_only_mounts: true` and enforced with `mount_setattr(MOUNT_ATTR_RDONLY, AT_RECURSIVE)`.
- **Supplemental Groups Policy (`Merge` and `Strict`, KEP-3619)**:
  - Resolves effective `ContainerStatus.User.Linux` (`uid`, `gid`, `supplemental_groups`) from image `/etc/passwd` and `/etc/group`.
- **Container Device Interface (CDI `cdi_devices`)**:
  - Loads JSON CDI specs from `/etc/cdi` and `/var/run/cdi` (override with `KIRI_CDI_SPEC_DIRS`), merges spec-level and device-level environment variables, device nodes, bind mounts, and `additionalGids` from both `cdi_devices` and `cdi.k8s.io/*` annotations.
  - Rejects world-writable CDI directories/files and refuses host-executed CDI hooks by policy.
- **Devices and CSI raw block volumes**: Supports renamed device paths and unprivileged CSI raw block volumes under standard Linux kubelet roots (`/var/lib/kubelet`, `/var/lib/k0s/kubelet`, `/var/lib/rancher/k3s/agent/kubelet`, `/var/lib/rancher/rke2/agent/kubelet`, `/var/snap/microk8s/common/var/lib/kubelet`) plus any custom `kubelet_root` configured in `/etc/kiri/cri.toml`.
- **Mandatory Access Control (AppArmor and SELinux)**:
  - **AppArmor** (Ubuntu/Debian): Loads `kiri-default` and honors CRI `RuntimeDefault`, `Unconfined`, and `Localhost` profiles.
  - **SELinux Enforcing** (Fedora/RHEL/Rocky with `container-selinux`): Assigns unique MCS pairs per pod sandbox, inherits the pod MCS context across all containers in a pod, supports `:Z` / `selinux_relabel` with `EROFS` tolerance on read-only mounts, skips `:Z` relabeling for unconfined privileged containers, and automatically labels unpacked lower layers under `/var/lib/kiri/layers` with `system_u:object_r:container_ro_file_t:s0`.
- **Seccomp**: Enforces Kiri's host-boundary filter (blocking `io_uring`, `AF_VSOCK`, and foreign-architecture syscalls) on all containers, plus Docker-compatible `RuntimeDefault` and trusted `seccomp_root` `Localhost` profiles.

## Validation

Run the official CRI conformance suite (`critest v1.37.0`) on a Linux host with Kiri running in node mode:

```sh
sudo bash tests/cri/critest.sh
```
