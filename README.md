<div align="center">
<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/logo/kiri-logo-on-dark.svg">
    <img src="brand/logo/kiri-logo-on-light.svg" alt="Kiri" width="260">
  </picture>
</h1>
<p>A drop-in, Docker-compatible Rust container runtime for macOS, Windows, and Linux (Docker API 1.48 and, on Linux, Kubernetes CRI v1).<br>
Starts containers 8x faster than Docker Desktop on macOS (<a href="https://github.com/libracoder/kiri-bench">15 of 17 benchmarks</a> against Docker Desktop, OrbStack, and Colima), with native <code>--gpus</code> via hook-free CDI (beta), built-in Kubernetes, and instant public links via <code>kiri share</code>.</p>
<p align="center">
  <a href="https://github.com/libracoder/kiri/actions/workflows/ui-tests.yml?query=branch%3Amain"><img src="https://img.shields.io/github/actions/workflow/status/libracoder/kiri/ui-tests.yml?branch=main&style=for-the-badge&label=CI" alt="CI status"></a>
  <a href="https://github.com/libracoder/kiri/releases/latest"><img src="https://img.shields.io/github/v/release/libracoder/kiri?style=for-the-badge&label=release&color=2f6feb" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache%202.0-blue.svg?style=for-the-badge" alt="Apache 2.0 License"></a>
  <a href="https://discord.gg/K5A8wuqcC"><img src="https://img.shields.io/badge/Discord-Join%20Us-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Discord"></a>
  <a href="crates/kiri/src/ui/lang"><img src="https://img.shields.io/badge/languages-42-2ea043?style=for-the-badge" alt="42 languages"></a>
  <a href="https://www.bestpractices.dev/projects/18872"><img src="https://www.bestpractices.dev/projects/18872/baseline" alt="OpenSSF Baseline badge"></a>
</p>
<p align="center">
  <strong>
    <a href="#install">Install</a> ·
    <a href="https://docs.runkiri.com">Docs</a> ·
    <a href="docs/features.md">Features</a> ·
    <a href="https://runkiri.com/releases/">Download</a> ·
    <a href="SECURITY.md">Security</a> ·
    <a href="README.zh-CN.md">简体中文</a>
  </strong>
</p>
<p align="center">
  <img src="docs/images/kiri-window.png" alt="The Kiri 0.4.0 window with sample containers, showing their state, ports, local domains and size" width="900">
</p>
</div>

---

> **Latest release: Kiri 0.4.0.** Adds full Kiri Machines (desktop UI, mounts, SSH agent, multi-editor launcher, clone, snapshots, YAML/`#cloud-config`, and opt-in host browser/clipboard bridge), Hypervisor.framework (`hvf`) default on Apple silicon with major VirtioFS/network speedups, on-demand static QEMU 10.2.3 multi-arch emulation on macOS, `kiri box` agent sandboxes and Linux KVM microVMs, interactive xterm.js PTY terminals, and transactional `redb` state storage. See the [release notes](docs/releases/0.4.0.md) and [downloads](https://github.com/libracoder/kiri/releases/tag/v0.4.0).

This README describes `main`. Items marked **(unreleased)** are merged on `main` but are not part of 0.4.0.

## What Kiri is

This repository is **Kiri Runtime**, a container engine written in Rust. It implements the Docker Engine API (1.48, minimum 1.24) and, on Linux, the Kubernetes CRI v1. It has its own container runtime, image store, build engine (Kiri Forge) and, on macOS, its own virtual machine monitor. It does not use `dockerd`, `containerd`, `runc` or a per-container shim.

The engine and CLI run headlessly everywhere (Linux servers, CI, Kubernetes nodes and developer machines), with an optional native desktop UI. For the separate immutable, API-managed Linux OS built for servers and clusters, see [Kiri Linux](https://os.runkiri.com) (and the full [Repositories](#repositories) list below).

Components:

- **Daemon (`crates/kiri`)**: serves the Docker Engine API, the CRI v1 socket (`cri.sock`), local domain routing (`*.kiri.local`) and the optional desktop application (42 languages).
- **Container runtime (`crates/kiri-init`)**: a static Rust binary (under 1 MB) that creates and supervises containers directly.
- **Image store (`crates/kiri-image`)**: host-side registry client, blob store and image index, stored in embedded `redb` databases (`state.db` and `images.db`).
- **Build engine ([Kiri Forge](https://github.com/libracoder/kiri-forge))**: bundled Dockerfile builder used by `kiri build`, with an on-demand BuildKit container for unsupported builds and `docker build`.
- **macOS VMM (`crates/kiri-vmm`)**: Hypervisor.framework (`hvf`) and Apple Virtualization.framework (`vz`) backends, a custom 10 MB Linux 6.18 guest kernel and a userspace NAT.

## Install

Requirements: Linux on x86-64 or arm64 (systemd; `.deb` and `.rpm` tested on Ubuntu and Fedora, plus NixOS), macOS 12.3 or later (Apple silicon or Intel), or Windows 10 or 11 with WSL 2 (x86-64 or Arm).

Install the **headless engine and CLI** first, or install the **desktop app** if you want the native window and menu bar item. See the [full install guide](https://docs.runkiri.com/kiri-runtime/install/) for `apt`/`dnf` repositories, uninstall steps and installed file paths.

### Headless (engine and CLI)

**Linux** (servers, CI, workstations and Kubernetes nodes; no desktop dependencies):

```bash
# Engine, docker CLI, Compose and buildx (starts systemd service kiri.service):
curl -fsSL https://runkiri.com/install.sh | bash

# Engine only, if you already have the docker CLI (kiri-lite):
curl -fsSL https://runkiri.com/install.sh | KIRI_LITE=1 bash
```

Direct headless `.deb` and `.rpm` packages (`kiri` and `kiri-lite`, x86-64 and arm64) are on [runkiri.com/releases](https://runkiri.com/releases/), and NixOS users can enable the flake `github:libracoder/kiri` (`services.kiri.enable = true;`). To use Kiri as a Kubernetes CRI v1 node runtime (`unix:///run/kiri/cri.sock`), run `sudo kiri node enable` (see [`docs/kubernetes-node.md`](docs/kubernetes-node.md)).

**macOS** (CLI and background daemon managed by `brew services`):

```bash
brew install libracoder/kiri/kiri
brew services start kiri
kiri setup --use --no-agent
```

`--no-agent` lets `brew services` manage `kiri daemon` without adding a duplicate LaunchAgent. Update with `brew upgrade kiri`.

### Desktop app (engine and UI)

Bundles the same engine with the native desktop window (42 languages) and menu bar or system tray item. On macOS, install either the headless formula above or the desktop cask below, not both.

| Platform | Package |
|----------|---------|
| **macOS** 12.3 or later (Apple silicon or Intel) | `brew install --cask libracoder/kiri/kiri`, `curl -fsSL https://runkiri.com/install.sh \| bash`, or `.dmg` from [runkiri.com/releases](https://runkiri.com/releases/) |
| **Linux** (x86-64 desktop) | `curl -fsSL https://runkiri.com/install.sh \| KIRI_UI=1 bash`, `kiri-ui` `.deb`/`.rpm` alongside `kiri`, or `.AppImage` from [runkiri.com/releases](https://runkiri.com/releases/) |
| **Windows** 10 and 11 (x86-64 or Arm, with WSL 2) | `.msi` from [runkiri.com/releases](https://runkiri.com/releases/) |

### Verify

Setup creates a `kiri` Docker context (`docker --context kiri`, or default when no other engine owns `/var/run/docker.sock`). Start a container:

```bash
kiri run --rm alpine echo hello
```

## Architecture

```
kiri CLI ─────────┐
kiri UI ──────────┼─ Docker Engine API ─► kiri daemon ── vsock ──► guest agent (PID 1)
docker, compose ──┘                       owns the VM              clone3 → container
                                               │
                                          Kiri Forge (kiri build)
```

**Request path.** Clients connect over `~/.kiri/run/docker.sock` (macOS), `/run/kiri/docker.sock` (packaged Linux) or `npipe:////./pipe/kiri` relayed to `kiri bridge` in WSL 2 (Windows). The daemon pulls and pushes images on the host, persists state in `redb` (`state.db`, `images.db`), and sends container operations to `kiri-init` over vsock (macOS) or a Unix socket (Linux and WSL 2). `kiri build` runs through a `kiri-forge worker` process in the daemon; unsupported builds and `docker build` run in an on-demand BuildKit container.

**Container start.** `kiri-init` starts each container with one `clone3` call (`CLONE_INTO_CGROUP`) into new namespaces and its cgroup v2, without `runc` or a per-container shim. The child mounts overlayfs, calls `pivot_root`, keeps Docker's default capabilities and installs a seccomp filter (plus AppArmor `kiri-default` on Linux hosts with AppArmor enabled). Networking is configured directly with rtnetlink and `nf_tables`. One `poll()` loop in `kiri-init` reaps children, streams output, relays ports, answers DNS and runs DHCP.

**Platforms.** On **macOS**, containers run inside one Linux VM booting a custom 10 MB Linux 6.18 kernel with `kiri-init` (~900 KB) as PID 1; the VM stops after 60 seconds idle (daemon uses about 15 MB) and restarts in about 0.15 seconds. On **Linux**, there is no VM: `kiri-init` runs as a host process on the host kernel with host storage, and in Kubernetes node mode (`kiri node enable`, `unix:///run/kiri/cri.sock`) Kiri runs one `kiri-keeper` process per pod so pods survive daemon restarts. On **Windows**, the Linux engine runs in a WSL 2 distribution on the WSL 2 kernel behind `kiri-win.exe`.

### macOS VM backends

| | `hvf` | `vz` |
|---|---|---|
| Framework | Hypervisor.framework (Kiri's own VMM) | Apple Virtualization.framework |
| Default | Apple silicon with macOS 15 or later | Intel Macs, macOS earlier than 15, or nested virtualization enabled |
| amd64 images on Apple silicon | Supported through on-demand QEMU 10.2.3 | Supported through Rosetta (faster) or on-demand QEMU |
| Nested virtualization (`/dev/kvm`) | Not supported | Apple M3 or later, macOS 15 or later |
| VM network | Kiri userspace NAT (always) | macOS shared NAT by default, userspace NAT optional |
| Memory returned to macOS | While the VM runs (virtio balloon) and when it stops | When the VM stops |

Switch backends with `kiri vm set --vmm auto|hvf|vz` followed by `kiri engine restart`. See [docs/development.md](docs/development.md#architecture) and [docs/features.md](docs/features.md#macos-vm-backends).

## Features

| Area | Support |
|------|---------|
| **Containers** | `run`, `exec`, `logs`, `attach`, `stop`, `kill`, `restart`, `pause`, `update`, `stats`, `top`, `diff`, `export`, `commit`, bidirectional `cp`, health checks. Records persist across daemon restarts. |
| **Limits and isolation** | `--memory`, `--cpus`, `--cpu-shares`, `--pids-limit`, `--shm-size`, Docker default capabilities, default seccomp filter, Linux AppArmor (`kiri-default`), `--cap-add`, `--cap-drop`, `--privileged`, `--read-only`, `no-new-privileges`. Blocks vsock sockets and `io_uring`. |
| **Networking** | Default bridge, user-defined networks with DNS by name and alias, `-p`/`-P` (TCP and UDP), `--network host\|none\|container:<name>`, IPAM, IPv6, `--internal`, `host.docker.internal` (disable loopback via `KIRI_HOST_LOOPBACK=off`). |
| **Local domains** | `http://<name>.kiri.local` and `<service>.<project>.kiri.local` (plus `*.kiri.localhost`), with HTTPS from a local CA. |
| **Storage** | Named and anonymous volumes, bind mounts, `--tmpfs`, `--mount`, NFSv3/v4 volumes. macOS bind mounts use an FSEvents-backed metadata cache and persist `chown`/`chgrp` across VM restarts. |
| **Images** | `pull`, `push`, `tag`, `save`, `load`, `history`, `search`, insecure registries and mirrors (`~/.kiri/daemon.json`), `kiri scan` (Grype). Built-in `docker-credential-osxkeychain` and `docker-credential-wincred`. |
| **Builds and Compose** | `kiri build` uses Forge first, BuildKit for unsupported builds; `docker build` and `buildx` use BuildKit. Compose: `up`, `down`, `ps`, `logs`, `exec`, health checks, multiple networks, events. |
| **Kubernetes** | `kiri k8s start` runs a single-node k3s cluster (ready in about 20 s, LoadBalancer on `localhost`). Linux CRI v1 node runtime ([docs/kubernetes-node.md](docs/kubernetes-node.md)). |
| **Linux machines** | `kiri machine create dev --distro ubuntu` creates a persistent environment with your user, `sudo`, host or local home and optional systemd. |
| **Agent sandboxes** | `kbx` (`kiri box`) runs isolated microVM sandboxes with a stripped sandbox kernel, read-only EROFS base images, warm pool, L7 egress proxy, and Python SDK (macOS HVF/VZ and Linux KVM). |
| **GPU (beta) and USB (beta)** | `--gpus` and CDI (macOS Apple silicon Metal bridge and inference proxy, Windows WSL 2 CUDA/DirectX, Linux CDI specs, Kubernetes 1.37 DRA plugin); host USB passthrough via `kiri usb`. |
| **Share and import** | `kiri share 3000` publishes a local port or container at a public URL; `kiri import` copies images, volumes and containers from OrbStack (macOS) or Docker Desktop (macOS and Windows). |
| **State, UI and updates** | `redb` metadata databases with automatic JSON migration; desktop app in 42 languages (logs, terminal, file browser); verified updates on macOS and Windows, version checks on Linux. |

See [docs/features.md](docs/features.md) for all options, limits and known issues.

## Commands

Commands such as `kiri run`, `kiri ps`, `kiri exec` and `kiri compose` run the bundled Docker CLI (or `docker` on `PATH`) against Kiri's daemon, ignoring the active Docker context ([`crates/kiri/src/docker.rs`](crates/kiri/src/docker.rs)). `kiri build` uses Forge first and falls back to BuildKit for builds Forge does not support.

```bash
kiri run -d --name web -p 8080:80 nginx     # then open http://web.kiri.local
kiri ps
kiri logs -f web
kiri exec -it web sh
kiri compose up -d
kiri build -t myapp .
kiri k8s start                              # single-node k3s, kubectl context `kiri`
kiri machine create dev --distro ubuntu && kiri machine shell dev
```

<details>
<summary>All Kiri-specific commands</summary>

| Command | Description |
|---------|-------------|
| `kiri start` | Start Kiri after it was stopped |
| `kiri engine start \| stop \| restart \| status [--json]` | Control or inspect the engine |
| `kiri vm [status \| set OPTIONS]` | Show or change macOS VM settings: `--vmm auto\|hvf\|vz`, `--shared-nat on\|off`, `--userspace-nat on\|off`, `--nested-virtualization on\|off`, `--fast-cores on\|off` |
| `kiri k8s start \| stop \| status [--json] \| delete \| set OPTIONS` | Manage the single-node Kubernetes cluster |
| `kiri node enable [--yes] \| disable [--yes]` | Enable or disable Linux Kubernetes CRI node mode (systemd or non-systemd Linux; `kiri daemon --node` also activates it directly) |
| `kiri machine create NAME [--distro D] \| list [--json] \| shell NAME \| stop NAME \| delete NAME` | Manage Linux machines |
| `kiri box \| kbx ...` | Create and run isolated microVM agent sandboxes (`create`, `run`, `exec`, `cp`, `snapshot`, `policy`, `claude`, `codex`) |
| `kiri hive \| kiri fleet ...` | Manage Kiri Linux clusters and node fleets (`kiri-node-ctl`) |
| `kiri share PORT\|CONTAINER [--name N]` | Publish a local port or container at a public URL |
| `kiri import [orbstack \| desktop-linux]` | Import images, volumes and containers (macOS and Windows; `orbstack` on macOS only) |
| `kiri domains [on \| off \| set --http N --https N \| reset] [--json]` | Show, toggle, or change local domain router ports |
| `kiri registry [insecure \| mirror] [list \| add X \| remove X]` | Manage insecure registries and Docker Hub mirrors |
| `kiri proxy [status \| set OPTIONS \| system \| off \| import PATH \| example]` | Manage proxy settings |
| `kiri gpu [status \| enable \| disable \| setup \| inference \| test \| dra-plugin \| dra-manifest]` | Manage GPU passthrough (beta), Linux CDI specs and the Kubernetes DRA plugin |
| `kiri usb [list [--json]] \| attach DEVICE \| detach DEVICE` | Manage USB devices for containers (beta) |
| `kiri scan [--json] [--history] IMAGE` | Scan an image for known CVEs with Grype |
| `kiri storage [status \| reclaim]` | Show disk usage or return unused VM disk space to the host |
| `kiri build-with [docker \| kiri]` | Select the engine whose BuildKit runs `docker build` |
| `kiri builder use [forge \| buildkit]` | Select the builder for `kiri build` (default `forge`; override per build with `kiri build --builder forge\|buildkit`) |
| `kiri update [--check]` | Install the latest release (macOS), or check for one with `--check` (all platforms) |
| `kiri doctor [--json]` | Check the installation and print a fix for each failed check |
| `kiri diag logs \| report` | Show logs, or create a redacted report file |
| `kiri bench [--runs N] [--network none\|bridge]` | Measure container start time (macOS) |
| `kiri ui` | Open the desktop window |

`--json` prints machine-readable output on one line (`kiri registry` and `kiri share status` also accept it).

</details>

To use the standard `docker` CLI directly, pass `--context kiri` or switch the default context with `docker context use kiri`:

| Area | Supported commands |
|------|--------------------|
| Containers | `run` `create` `start` `stop` `kill` `restart` `rm` `exec` `logs` `attach` `wait` `rename` `pause` `unpause` `update` `stats` `top` `diff` `export` `commit` `cp` `ps` `inspect` `container prune` |
| Images | `pull` `push` `tag` `images` `rmi` `save` `load` `history` `search` `login` `image prune` |
| Builds and Compose | `build` `buildx build` `compose up` `down` `ps` `logs` `exec` |
| Networks, volumes, system | `network create\|ls\|rm\|inspect\|connect\|disconnect`, `volume create\|ls\|rm\|inspect\|prune`, `system df` `events` `info` `version` |

## Benchmarks

Kiri starts containers 8x faster than Docker Desktop via `docker run` on macOS. Results, methods and the suite to run them yourself are in [kiri-bench](https://github.com/libracoder/kiri-bench). The equal-compute comparison with Docker Desktop, OrbStack and Colima is at [runkiri.com/benchmarks](https://runkiri.com/benchmarks/).

## Limitations

- **Foreign architectures on macOS**: Apple silicon `vz` translates `amd64` through Rosetta (faster); Apple silicon `hvf` (`amd64`, `386`, `arm`) and Intel Macs (`arm64`, `arm`, `386`) download a SHA-256-verified static QEMU 10.2.3 binary on first use (or read `KIRI_QEMU_DIR` in the daemon environment offline). Switch to `vz` (`kiri vm set --vmm vz && kiri engine restart`) with Rosetta installed for faster `amd64` translation on Apple silicon.
- **Nested virtualization on macOS**: requires Apple M3 or later, macOS 15 or later, and `vz` (refused under `hvf`).
- **Published port throughput on Linux**: slower than Docker Engine on loopback ([`bench/ubuntu-2026-10-26.md`](bench/ubuntu-2026-10-26.md)).
- **Builds**: `--platform` accepts one platform per build; multi-platform manifest lists cannot be loaded directly via the `docker` exporter. Forge does not build from Git URLs or `ADD <git>` (falls back to BuildKit).
- **Storage and mounts**: VM disks grow online at boot and never shrink (`kiri storage reclaim` returns unused space). SMB (`cifs`) volumes are not supported on macOS.
- **GPU (beta) and USB (beta)**: Intel Macs are not supported for GPU passthrough. On Apple silicon, containers get `/run/kiri/gpu.sock` (Metal compute bridge and OpenAI-compatible inference proxy), not a raw GPU device or CUDA; Linux does not execute CDI hooks. On macOS, USB devices disconnect during sleep and reattach on wake.
- **macOS shared NAT ICMP**: on some macOS 15+ setups, `vz` shared NAT drops ICMP echo packets; switch to `--userspace-nat on`.

## Comparison

| | Kiri | Docker Desktop | OrbStack | Colima |
|---|:---:|:---:|:---:|:---:|
| Open source | ✅ Apache-2.0 | ❌ | ❌ | ✅ MIT |
| Free for work use | ✅ | Paid for larger companies | Paid | ✅ |
| macOS | ✅ | ✅ | ✅ | ✅ |
| Windows | ✅ | ✅ | ❌ | ❌ |
| Linux | ✅ | ✅ | ❌ | ✅ |
| Works with the `docker` CLI, Compose and buildx | ✅ | ✅ | ✅ | ✅ |
| Desktop application | ✅ | ✅ | ✅ | ❌ |
| Kubernetes | ✅ | ✅ | ✅ | ✅ |
| Linux machines | ✅ | ❌ | ✅ | ❌ |
| Local domains with HTTPS | ✅ | ❌ | ✅ | ❌ |
| VM stops when idle | ✅ | ✅ | ❌ | ❌ |
| Import from other engines | ✅ | ❌ | ✅ | ❌ |

## Documentation

- [docs.runkiri.com](https://docs.runkiri.com): user guides
- [docs.runkiri.com/llms.txt](https://docs.runkiri.com/llms.txt): the same guides as plain text for AI agents, also [in one file](https://docs.runkiri.com/llms-full.txt)
- [docs/features.md](docs/features.md): supported features, settings, release files and known issues
- [docs/development.md](docs/development.md): building from source, architecture and repository layout
- [docs/kubernetes-node.md](docs/kubernetes-node.md): Kiri as a CRI v1 runtime on Linux nodes
- [docs/releases](docs/releases): release notes

## Repositories

The Kiri project is made up of these repositories:

| Repository | Purpose | Status | Included in a Kiri release |
|------------|---------|--------|----------------------------|
| [kiri](https://github.com/libracoder/kiri) | The runtime, CLI and desktop app (this repository) | Active | Yes |
| [kiri-forge](https://github.com/libracoder/kiri-forge) | Dockerfile build engine, also released on its own | Active | Yes, at a pinned version |
| [kiri-plugins](https://github.com/libracoder/kiri-plugins) | Official plugins | Active. Cloudflare Tunnel is released, the others are in development | No, installed separately |
| [homebrew-kiri](https://github.com/libracoder/homebrew-kiri) | Homebrew tap that installs Kiri | Active | No |
| [kiri-forge-action](https://github.com/libracoder/kiri-forge-action) | GitHub Action that builds images with Kiri Forge | Active | No |
| [kiri-linux](https://github.com/libracoder/kiri-linux) | Immutable Linux OS and fleet console | Alpha | No, released separately |
| [kiri-bench](https://github.com/libracoder/kiri-bench) | Correctness and performance suite for container runtimes | Active | No |
| [kiri-forge-bench](https://github.com/libracoder/kiri-forge-bench) | Build benchmarks for Kiri Forge | Benchmark only | No |
| [docker-vmm-vs-kiri](https://github.com/libracoder/docker-vmm-vs-kiri) | Benchmark of Kiri against Docker VMM on macOS | Benchmark only | No |

## Roadmap

The latest release is [0.3.4](docs/releases/0.3.4.md). Work merged on `main` since then includes the `hvf` default on macOS, `redb` state storage, `docker-credential-wincred` and security hardening. The next milestone is [0.4.0](https://github.com/libracoder/kiri/milestone/8) (Coolify support). See [ROADMAP.md](ROADMAP.md).

## Community

Issues and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md), the [Code of Conduct](CODE_OF_CONDUCT.md) and [`good first issue`](https://github.com/libracoder/kiri/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22).

<p>
  <a href="https://discord.gg/K5A8wuqcC">
    <img src="https://img.shields.io/badge/Join%20our%20Discord-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Join our Discord" />
  </a>
</p>

<p align="center">
  <a href="https://www.star-history.com/#libracoder/kiri&Date">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=libracoder/kiri&type=Date&theme=dark">
      <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=libracoder/kiri&type=Date">
    </picture>
  </a>
</p>

Contributors:

<a href="https://github.com/libracoder/kiri/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=libracoder/kiri&max=200" alt="Contributors" />
</a>

## Security

To report a security issue privately, see [SECURITY.md](SECURITY.md). For release signing and verification, see [RELEASES.md](RELEASES.md).

## License

[Apache-2.0](LICENSE). Third-party licenses are in [NOTICE](NOTICE). The guest kernel is Linux (GPL-2.0); its config, patches and source offer are in [`guest/kernel`](guest/kernel).

The name "Kiri" and the Kiri logo are not covered by the license. Forks must use a different name and logo.
