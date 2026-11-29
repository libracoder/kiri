# Kiri Lite on macOS

Headless, engine-only build: no `Kiri.app`, no window, no bundled docker CLI.
Built with `cargo xtask lite-macos` into `target/lite-macos/`.

## Install

```sh
target/lite-macos/kiri install
docker context create kiri --docker host=unix://$HOME/.kiri/run/docker.sock
```

`kiri install` writes `~/Library/LaunchAgents/dev.kiri.daemon.plist` pointing
at the absolute path of this binary and bootstraps it. It replaces a stale
job from `Kiri.app` under the same label. `kiri uninstall` boots it out and
removes the plist.

The docker CLI, Compose and buildx are **not** bundled. Point the ones you
already have at `~/.kiri/run/docker.sock` with the context above.

## Verification (2026-11-29, macOS arm64)

- `otool -L target/lite-macos/kiri | grep -E 'AppKit|WebKit|Cocoa'` → no matches.
- `kiri ui` → `kiri: this is a headless build (no window)`, exit 0.
- `kiri install` → plist written; `launchctl print gui/$UID/dev.kiri.daemon`
  shows `state = running`, `program = .../target/lite-macos/kiri`, `runatload = 1`.
- `docker --context kiri run --rm alpine echo hello` → `hello` (isolated
  `DOCKER_CONFIG` because this Mac has no `docker-credential-osxkeychain`).
- `cargo test -p kiri --no-default-features --features headless` → 880 passed,
  0 failed, 6 ignored; default `cargo check -p kiri` unchanged.
- `cargo xtask lite-macos` stages only `kiri`, `guest/{Image,initramfs.cpio,data.img.tgz}`,
  `LICENSE`, `NOTICE`, `INSTALL.md` — no app, no CLI tools.

Note: this verification seeded `guest/out/Image` and `data.img.tgz` from the
installed `Kiri.app` because `cargo xtask kernel` / `disk` need a Docker engine,
which was unavailable. `cargo xtask lite-macos` builds `initramfs.cpio` from
source and stages the rest.
