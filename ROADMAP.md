# Roadmap

This page summarizes the current state of `main` and the next milestone. Plans are
tied to versions, not dates, and can change. Fixes for reported problems usually take
priority over new features.

- [Milestones](https://github.com/libracoder/kiri/milestones): issues and pull
  requests in each release.
- [Release notes](docs/releases): changes in each published release.
- [RELEASES.md](RELEASES.md): how releases are built and verified.

To request a feature, [open an issue](https://github.com/libracoder/kiri/issues/new/choose).
To support an existing request, add a 👍 reaction to its issue.

## Latest release: 0.4.0

[Release notes](docs/releases/0.4.0.md)

- **Kiri Machines.** Persistent Linux dev machines across macOS, Windows, and Linux
  with desktop UI, automatic localhost port forwarding, SSH integration, `--mount`,
  `--docker`, `--ssh-agent`, multi-editor `kiri machine code`, `clone`, snapshots,
  `export`/`import`, declarative YAML / `#cloud-config` provisioning, post-create
  `update`, and opt-in host browser and clipboard bridge (`--host-bridge`).
- **macOS VM backend & performance.** Hypervisor.framework (`hvf`) is the default on
  Apple silicon with macOS 15 or later (`kiri vm set --vmm auto|hvf|vz`), with
  ARM64 HVC VirtioFS fast paths, 1 MiB I/O, Virtio-Net offloads, coalesced
  VirtioBlk, zero-copy vsock, DNS caching, and `QOS_CLASS_USER_INITIATED` VM threads
  (`--fast-cores`).
- **On-demand multi-arch QEMU 10.2.3 on macOS.** Automatic SHA-256-verified static
  QEMU download and guest `binfmt_misc` registration for `amd64`, `386`, and `arm`
  containers under `hvf` and `arm64`/`arm`/`386` on Intel Macs.
- **Agent sandboxes (`kbx` / `kiri box`) & KVM microVMs.** Isolated sandboxes with
  a stripped sandbox kernel, minimal initramfs, read-only EROFS base images over
  `virtio-blk`, L7 proxy, warm pool, Python SDK, and native Linux KVM microVM
  backend, plus `kiri hive` and `kiri fleet` CLI commands.
- **Desktop UI & storage.** Interactive xterm.js PTY terminals, Grey theme, Liquid
  Glass (macOS 26+), Table/Split views, carded Settings with a General tab,
  transactional `redb` databases (`state.db` and `images.db`), built-in
  `docker-credential-wincred`, Cilium/k0s Linux CRI support, and security hardening.

See [docs/features.md](docs/features.md) for details.

## Next milestone: 0.5.0

- **Deeper cloud-init module parity for Kiri Machines:** `write_files`, `users`,
  `groups`, `bootcmd`, and `apt`/`dnf` repo blocks with live provisioning progress.
- **Per-machine local HTTPS domains and declarative port presets.**
- **Reusable machine templates and automatic pre-update snapshots.**
- **Coolify deployment integration** building on the engine fixes already landed
  ([#253](https://github.com/libracoder/kiri/issues/253),
  [#471](https://github.com/libracoder/kiri/issues/471),
  [#492](https://github.com/libracoder/kiri/issues/492)).
