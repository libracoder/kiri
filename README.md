<div align="center">

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/logo/kiri-horizontal-dark.svg">
    <img src="brand/logo/kiri-horizontal-light.svg" alt="Kiri" width="300">
  </picture>
</p>

<h1>Kiri: a tiny, fast container runtime for macOS, Windows and Linux</h1>

<p>Kiri is an open source container runtime written in Rust. It implements the Docker Engine API and works with the <code>docker</code> CLI, Compose and buildx.</p>

<p align="center">
  <a href="https://github.com/libracoder/kiri/actions/workflows/ui-tests.yml?query=branch%3Amain"><img src="https://img.shields.io/github/actions/workflow/status/libracoder/kiri/ui-tests.yml?branch=main&style=for-the-badge&label=CI" alt="CI status"></a>
  <a href="https://github.com/libracoder/kiri/releases/latest"><img src="https://img.shields.io/github/v/release/libracoder/kiri?style=for-the-badge&label=release&color=2f6feb" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache%202.0-blue.svg?style=for-the-badge" alt="Apache 2.0 License"></a>
  <a href="https://discord.gg/K5A8wuqcC"><img src="https://img.shields.io/badge/Discord-Join%20Us-5865F2?style=for-the-badge&logo=discord&logoColor=white" alt="Discord"></a>
  <a href="crates/kiri/src/ui/lang"><img src="https://img.shields.io/badge/languages-42-2ea043?style=for-the-badge" alt="42 languages"></a>
</p>

<p align="center">
  <strong>
    <a href="#quick-start">Quickstart</a> ·
    <a href="https://docs.runkiri.com">Docs</a> ·
    <a href="docs/features.md">Features</a> ·
    <a href="https://runkiri.com/releases/">Download</a> ·
    <a href="SECURITY.md">Security</a> ·
    <a href="README.zh-CN.md">简体中文</a>
  </strong>
</p>

<p align="center">
  <img src="docs/images/kiri-window.png" alt="The Kiri window, showing containers grouped by Compose project with their state, ports, local domains and size" width="900">
</p>

</div>

---

> **Latest release: Kiri 0.3.4.** It adds GPU passthrough (beta) on macOS, Windows and Linux, faster macOS bind mounts with persistent ownership, opt-in nested virtualization (`/dev/kvm`), a built-in `docker-credential-osxkeychain`, and Docker Engine API 1.48. See the [release post](https://runkiri.com/blog/posts/kiri-0-3-4/), [release notes](docs/releases/0.3.4.md) and [downloads](https://github.com/libracoder/kiri/releases/tag/v0.3.4).

This README describes `main`. Items marked **(unreleased)** are merged but are not part of 0.3.4.

## Before you begin

Kiri requires one of:

- macOS 12.3 or later, on Apple silicon or Intel
- Windows 10 or 11 with WSL 2, on x86-64 or Arm
- Linux on x86-64 or arm64 (packages are tested on Ubuntu and Fedora)

## Step 1: Install and start Kiri

On macOS, with Homebrew:

```bash
brew install --cask libracoder/kiri/kiri   # desktop app in /Applications
# or the headless CLI and daemon service:
brew install libracoder/kiri/kiri && brew services start kiri && kiri setup
```

Or download an installer:

| Platform | Package |
|----------|---------|
| macOS 12.3 or later (Apple silicon or Intel) | `.dmg` from [runkiri.com/releases](https://runkiri.com/releases/) |
| Windows 10 and 11 (x86-64 or Arm, with WSL 2) | `.msi` from [runkiri.com/releases](https://runkiri.com/releases/) |
| Linux | `.deb`, `.rpm` or `.AppImage` from [runkiri.com/releases](https://runkiri.com/releases/), or the Nix flake `github:libracoder/kiri` (`services.kiri.enable = true;`) |

On first launch, Kiri creates a Docker context named `kiri`. Run a container with it:

```bash
docker --context kiri run --rm alpine echo hello
```

---

## Table of Contents

- [Before you begin](#before-you-begin)
- [Install and start Kiri](#step-1-install-and-start-kiri)
- [Why Kiri?](#why-kiri)
- [Quick Start](#quick-start)
- [Features](#features)
- [Docker commands](#docker-commands)
- [Benchmarks](#benchmarks)
- [Comparison](#comparison)
- [How Kiri Works](#how-kiri-works)
- [Documentation](#documentation)
- [Roadmap](#roadmap)
- [Community](#community)
- [Security](#security)
- [License](#license)

---

## Why Kiri?

On macOS and Windows, Kiri runs containers in one Linux environment: a VM on macOS
and a WSL 2 distribution on Windows. On Linux, containers run directly on the host
kernel. The name comes from the Igbo word *ntakịrị*, "small".

- **Startup time**: a container starts and exits in about 2.5 ms (median) through the Docker API on Apple silicon, compared with 213 ms for Docker Desktop. See [Benchmarks](#benchmarks).
- **Idle usage**: the macOS VM stops after 60 seconds with no running containers or API requests, and restarts in about 0.15 seconds. The daemon uses about 15 MB while the VM is stopped.
- **Compatibility**: Docker Engine API 1.48, `docker login` credentials, Compose and buildx.
- **Local domains**: `http://<name>.kiri.local`, with HTTPS from a local certificate authority.
- **Kubernetes and Linux machines**: a single-node k3s cluster and persistent Linux environments, managed with the `kiri` CLI.
- **Desktop application**: a window and menu bar or tray item on macOS, Windows and Linux, in 42 languages.

---

## Quick Start

```sh
docker --context kiri run --rm alpine echo hello
docker --context kiri compose up -d
kiri k8s start                      # single-node Kubernetes, kubectl context `kiri`
kiri machine create dev --distro ubuntu && kiri machine shell dev
kiri import                         # copy images, volumes and containers from OrbStack or Docker Desktop (macOS and Windows)
```

---

## Features

| Area | Support |
|------|---------|
| **Containers** | `run`, `exec`, `logs`, `attach`, `stop`, `kill`, `restart`, `pause`, `update`, `stats`, `top`, `diff`, `export`, `commit`, and `cp` in both directions. Records persist across daemon restarts. |
| **Limits and security** | `--memory`, `--cpus`, `--pids-limit`, `--shm-size`, Docker's default capabilities, a default seccomp filter, `--cap-add`, `--cap-drop`, `--privileged`, `--read-only`, `no-new-privileges`. |
| **macOS VM** | Two backends: Hypervisor.framework (`hvf`) and Apple Virtualization.framework (`vz`). On `main`, `hvf` is the default on Apple silicon with macOS 15 or later **(unreleased)**. See [How Kiri Works](#how-kiri-works). |
| **Networking** | A default bridge, user-defined networks with DNS by name and alias, `-p` and `-P` for TCP and UDP, `--network host\|none\|container:<name>`, IPAM (`--subnet`, `--gateway`, `--ip`), IPv6, `--internal` networks, `host.docker.internal`. |
| **Local domains** | `http://<name>.kiri.local` for containers and `<service>.<project>.kiri.local` for Compose services, with HTTPS. |
| **Storage** | Named and anonymous volumes, bind mounts, `--tmpfs`, `--mount`, NFS volumes. On macOS, bind mounts use an FSEvents-backed metadata cache and preserve `chown` and `chgrp` across VM restarts. |
| **Images** | `pull`, `push`, `tag`, `save`, `load`, `history`, `search`. Built-in credential helpers for the macOS Keychain and Windows Credential Manager (Windows: unreleased). |
| **amd64 images on Apple silicon** | Supported through Rosetta with the `vz` backend. Not supported with `hvf`. |
| **Builds** | `kiri build` uses Forge, Kiri's build engine, and BuildKit for builds that Forge does not support. `docker build` and `docker buildx build` use BuildKit. |
| **Compose** | `up`, `down`, `ps`, `logs`, `exec`, multiple networks, events. |
| **Kubernetes** | `kiri k8s start` runs a single-node k3s cluster, ready in about 20 seconds. LoadBalancer services are published on `localhost`. |
| **Linux machines** | `kiri machine create dev --distro ubuntu` creates an environment with your user, `sudo` and home folder, and optional systemd. |
| **Share** | `kiri share 3000` publishes a local port or container at a public URL. |
| **GPU passthrough (beta)** | `--gpus` and CDI. macOS on Apple silicon uses a Metal compute bridge and an inference proxy, Windows uses CUDA and DirectX through WSL 2, and Linux uses CDI specs. Includes a Kubernetes 1.37 DRA plugin. |
| **Nested virtualization** | Opt-in `/dev/kvm` on macOS. Requires an Apple M3 or later, macOS 15 or later, and the `vz` backend. |
| **USB devices (beta)** | Attaches host USB devices, such as serial adapters, Zigbee adapters and development boards, to containers. |
| **Memory** | The macOS VM stops when idle and releases its memory. With `hvf`, unused memory is also returned to macOS while the VM runs. |
| **State storage** | Container, network, volume and image metadata is stored in embedded `redb` databases, with automatic migration from the earlier JSON files **(unreleased)**. |
| **Desktop application** | Views for containers, images, volumes, networks and builds, with live logs, a terminal and a file browser for each container. |
| **Import** | `kiri import` copies images, volumes and containers from OrbStack (macOS) or Docker Desktop (macOS and Windows). |
| **Updates** | On macOS and Windows, Kiri downloads new releases and verifies them before installation. On Linux, it reports new versions and you install the package. |

See [docs/features.md](docs/features.md) for options, limits and known issues.

---

## Docker commands

Kiri implements the Docker Engine API, so the standard `docker` CLI works with it.
To make Kiri the default context:

```bash
docker context use kiri
```

| Area | Supported commands |
|------|--------------------|
| Containers | `run` `create` `start` `stop` `kill` `restart` `rm` `exec` `logs` `attach` `wait` `rename` `pause` `unpause` `update` `stats` `top` `diff` `export` `commit` `cp` `ps` `inspect` `container prune` |
| Images | `pull` `push` `tag` `images` `rmi` `save` `load` `history` `search` `login` `image prune` |
| Builds | `build` `buildx build` |
| Networks | `network create` `ls` `rm` `inspect` `connect` `disconnect` |
| Volumes | `volume create` `ls` `rm` `inspect` `prune` |
| Compose | `compose up` `down` `ps` `logs` `exec` |
| System | `system df` `events` `info` `version` |

The same commands are available through `kiri`, which always targets Kiri regardless of the active Docker context:

```bash
kiri run -d --name web -p 8080:80 nginx     # then open http://web.kiri.local
kiri ps
kiri logs -f web
kiri exec -it web sh
kiri compose up -d
kiri build -t myapp .
```

Kiri-specific commands:

| Command | Description |
|---------|-------------|
| `kiri start` | Start Kiri after it was stopped |
| `kiri engine start \| stop \| restart \| status [--json]` | Control or inspect the engine |
| `kiri vm [status \| set OPTIONS]` | Show or change the macOS VM settings: `--vmm auto\|hvf\|vz` (unreleased), `--shared-nat on\|off`, `--userspace-nat on\|off`, `--nested-virtualization on\|off`, `--fast-cores on\|off` (unreleased) |
| `kiri k8s start \| stop \| status [--json] \| delete \| set OPTIONS` | Manage the single-node Kubernetes cluster |
| `kiri machine create NAME [--distro D] \| list [--json] \| shell NAME \| stop \| delete NAME` | Manage Linux machines |
| `kiri debug CONTAINER \| IMAGE` | Open a shell with tools in a container or image, even a stopped one |
| `kiri share PORT\|CONTAINER [--name N]` | Publish a local port or container at a public URL |
| `kiri import [orbstack \| desktop-linux]` | Import images, volumes and containers (macOS and Windows; `orbstack` on macOS only) |
| `kiri domains [set --http N --https N \| reset] [--json]` | Show or change the local domain router ports |
| `kiri registry [insecure \| mirror] [list \| add X \| remove X]` | Manage insecure registries and Docker Hub mirrors |
| `kiri proxy [status \| set OPTIONS \| system \| off \| import PATH \| example]` | Manage proxy settings |
| `kiri gpu [status \| enable \| disable \| setup \| inference \| test \| dra-plugin \| dra-manifest]` | Manage GPU passthrough (beta), Linux CDI specs and the Kubernetes DRA plugin |
| `kiri usb [list [--json]] \| attach DEVICE \| detach DEVICE` | Manage USB devices for containers (beta) |
| `kiri scan [--json] [--history] IMAGE` | Scan an image for known vulnerabilities |
| `kiri storage [status \| reclaim]` | Show disk usage or return unused VM disk space to the host |
| `kiri build-with [docker \| kiri]` | Select the engine whose BuildKit runs `docker build` |
| `kiri builder use [forge \| buildkit]` | Select the builder for `kiri build`. The default is `forge`. Use `kiri build --builder forge\|buildkit` for one build |
| `kiri update [--check]` | Install the latest release (macOS), or check for one with `--check` (all platforms) |
| `kiri doctor [--json]` | Check the installation and print a fix for each failed check |
| `kiri diag logs \| report` | Show logs, or create a report file for a bug report |
| `kiri bench [--runs N] [--network none\|bridge]` | Measure container start time (macOS) |
| `kiri ui` | Open the window |

`--json` prints machine-readable output on one line. `kiri registry` and
`kiri share status` also accept it.

---

## Benchmarks

All figures are medians, measured with the same `docker` CLI and the same
images for every engine, in one session on one machine. The macOS figures were
recorded before `hvf` became the default VM backend on `main`.

### macOS

`alpine` running `true` and removed, 30 runs, Apple silicon Mac:

| Engine | Docker Engine API, p50 | p99 | `docker` CLI, p50 | p99 |
|--------|----------------------:|----:|------------------:|----:|
| **Kiri**       | **2.55 ms** | **4.72 ms** | **14.2 ms** | **17.4 ms** |
| Docker Desktop | 213 ms      | 774 ms      | 243 ms      | 351 ms      |
| OrbStack       | 380 ms      | 829 ms      | 442 ms      | 2383 ms     |

Most of the 14 ms measured through the `docker` CLI is the CLI's own startup time.

Engine overhead:

| Metric | Kiri |
|--------|-----:|
| VM cold boot to ready | 112 ms |
| Guest kernel boot to PID 1 | 8 ms |
| Clean VM shutdown | 2.2 ms |
| VM restart after idle stop | about 150 ms |
| Daemon memory while the VM is stopped | about 15 MB |
| Shim memory per container | 0 MB (Kiri has no shim process) |
| Daemon CPU when idle | 0.0 % |
| Host to guest round trip, p50 / p99 | 31 µs / 62 µs |
| Guest kernel image | 10 MB |
| Guest agent (PID 1 and the container runtime) | under 1 MB |

### Linux

Six engines on one 16-core x86-64 Ubuntu 24.04 machine:

| Engine | `run --rm alpine true` | 200 MB container → host | 1 GB bind-mount write | 1 GB bind-mount read | `build`, 3 layers, no cache | Published port |
|--------|----:|----:|----:|----:|----:|----:|
| **Kiri**       | **188 ms** | **209 MB/s** | **1467 MB/s** | **3851 MB/s** | **1113 ms** | 10.3 Gbit/s |
| Docker Engine  | 697 ms  | 56 MB/s  | 819 MB/s | 1307 MB/s | 1723 ms | **100.7 Gbit/s** |
| Podman         | 1105 ms | 70 MB/s  | 593 MB/s | 907 MB/s  | 1148 ms | 51.9 Gbit/s |
| nerdctl        | 631 ms  | 72 MB/s  | 845 MB/s | 1485 MB/s | 1211 ms | 52.4 Gbit/s |
| Colima         | 635 ms  | 20 MB/s  | 493 MB/s | 1496 MB/s | 2472 ms | 0.8 Gbit/s |
| Docker Desktop | 714 ms  | 114 MB/s | 826 MB/s | 1283 MB/s | 2008 ms | 87.8 Gbit/s |

In this test, Kiri's median container start took 188 ms, compared with 697 ms for
Docker Engine, and its bind mount read throughput was 2.9 times higher. Published
port throughput was lower (10.3 Gbit/s compared with 100.7 Gbit/s), because Kiri
relayed this traffic in user space. See
[`bench/ubuntu-2026-10-26.md`](bench/ubuntu-2026-10-26.md) for the full report.

### Windows

Windows 11 on a 16-core x86-64 PC, both engines on WSL 2:

| | Kiri | Docker Desktop |
|---|----:|----:|
| `docker run --rm alpine true` | **78 ms** | 491 ms |
| `docker exec … true` | **57 ms** | 89 ms |
| 200 MB container → host | **255 MB/s** | 40 MB/s |

See [`bench/windows-2026-10-25.md`](bench/windows-2026-10-25.md) for the full report.

### Run the benchmarks

```bash
kiri bench --network bridge --runs 30     # container start (macOS)
bench/suite.sh                            # the full Linux comparison
```

The method and remaining figures are in [`bench/results.json`](bench/results.json).

---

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
| Container start on macOS (Docker API, p50) | **2.55 ms** | 213 ms | 380 ms | not measured |

---

## How Kiri Works

```
docker CLI ─┐
compose ────┼─ Docker Engine API ─► kiri daemon ── vsock ──► guest agent (PID 1)
buildx ─────┤                         owns the VM           clone3 → container
kiri UI ────┘
```

The diagram shows macOS. The VM boots a custom 10 MB kernel, and its PID 1 is a
~900 KB Rust agent. The agent starts each container with a single `clone3` call into
new namespaces and a cgroup, without runc, a shim process or dockerd. On Linux and in
WSL 2, the same agent runs on the existing kernel.

macOS has two VM backends:

| | `hvf` | `vz` |
|---|---|---|
| Framework | Hypervisor.framework | Virtualization.framework |
| Default on `main` (unreleased) | Apple silicon with macOS 15 or later | Intel Macs, macOS earlier than 15, or nested virtualization enabled |
| amd64 images on Apple silicon | Not supported | Rosetta |
| VM network | Kiri's userspace NAT | macOS shared NAT, or Kiri's userspace NAT |

In 0.3.4, `vz` is the default on every Mac. To select a backend on `main`, run
`kiri vm set --vmm auto|hvf|vz`, then `kiri engine restart`.

See [docs/development.md](docs/development.md#architecture) for the architecture and
[docs/features.md](docs/features.md#macos-vm-backends) for all VM settings.

---

## Documentation

- [docs.runkiri.com](https://docs.runkiri.com): user guides
- [Features](docs/features.md): supported features, settings, release files and known issues
- [Development](docs/development.md): building and running from source, architecture and repository layout
- [Kubernetes node runtime](docs/kubernetes-node.md): Kiri as a CRI runtime on Linux nodes
- [Release notes](docs/releases)

---

## Roadmap

The latest release is [0.3.4](docs/releases/0.3.4.md). Work merged on `main` since
then includes the `hvf` default on macOS, `redb` state storage, a built-in Windows
credential helper, and security hardening. The next milestone is
[0.4.0](https://github.com/libracoder/kiri/milestone/8), which covers Coolify
support. See [ROADMAP.md](ROADMAP.md).

---

## Community

Issues and pull requests are welcome. See
**[CONTRIBUTING.md](CONTRIBUTING.md)** and the [Code of Conduct](CODE_OF_CONDUCT.md).
For a first contribution, see the
[`good first issue`](https://github.com/libracoder/kiri/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22) issues.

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

---

## Security

To report a vulnerability privately, see **[SECURITY.md](SECURITY.md)**. For release
signing and verification, see [RELEASES.md](RELEASES.md).

---

## License

[Apache-2.0](LICENSE). Third-party licenses are in [NOTICE](NOTICE). The guest
kernel is Linux (GPL-2.0); its config, patches and the source offer are in
[`guest/kernel`](guest/kernel).

The name "Kiri" and the Kiri logo are not covered by the license. Forks must use a
different name and logo.
