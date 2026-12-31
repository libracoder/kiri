#!/bin/sh
# Kiri Linux, the WSL2 distro Kiri runs in on Windows: Alpine's minirootfs
# (pinned, checked), the static kiri binaries and contrib/wsl/kiri-linux.
# Runs as an ordinary user in WSL; the archive's files are owned by root.
# x86_64 for x86-64 PCs, aarch64 for Windows on Arm (the binaries in <dir>
# must be the same architecture). SHA-256s are Alpine's own .sha256 files.
#   scripts/kiri-linux.sh <repo> <dir with kiri and kiri-init> <out.tar.gz> [x86_64|aarch64]
set -eu
repo=$1 bin=$2 out=$3 arch=${4:-x86_64}
case "$arch" in
  x86_64) ALPINE_SHA256=f8e1cafba9b1b283b5d30d06f9885c8d2bc161ffe9083ade8e2e157813a53407 ;;
  aarch64) ALPINE_SHA256=4d3f80afaebd447c5591a63a73bde380a149fe8b2d85488cafabb2ff97551f50 ;;
  *) echo "arch is x86_64 or aarch64, not $arch" >&2; exit 2 ;;
esac
ALPINE=alpine-minirootfs-3.24.3-$arch.tar.gz
ALPINE_URL=https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/$arch/$ALPINE
cache=${XDG_CACHE_HOME:-$HOME/.cache}/kiri-build
mkdir -p "$cache"
# The .part is this process's own: CI jobs on one machine share the cache.
[ -f "$cache/$ALPINE" ] || { curl -fsSL --retry 3 -o "$cache/$ALPINE.$$.part" "$ALPINE_URL" && mv -f "$cache/$ALPINE.$$.part" "$cache/$ALPINE"; } || rm -f "$cache/$ALPINE.$$.part"
echo "$ALPINE_SHA256  $cache/$ALPINE" | sha256sum -c - >/dev/null || { rm -f "$cache/$ALPINE"; echo "$ALPINE: SHA-256 mismatch" >&2; exit 1; }
write_utc_tzif() {
  # Canonical RFC 8536 TZif2 binary for UTC (UTC0): v1 header+data (54 B),
  # v2 header+data (54 B), POSIX TZ footer ("\nUTC0\n", 6 B).
  for _ in 1 2; do
    printf 'TZif2'
    printf '\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000\000'
    printf '\001\000\000\000\004\000\000\000\000\000\000UTC\000'
  done
  printf '\nUTC0\n'
}
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
tar --no-same-owner -xzf "$cache/$ALPINE" -C "$root"
# Bundle pinned Alpine e2fsprogs (mke2fs, e2fsck, resize2fs + runtime libs) so
# per-machine storage limits work out of the box inside Kiri Linux WSL2.
fetch_apk() {
  apk=$1 sha=$2
  url="https://dl-cdn.alpinelinux.org/alpine/v3.24/main/$arch/$apk"
  [ -f "$cache/$apk" ] || { curl -fsSL --retry 3 -o "$cache/$apk.$$.part" "$url" && mv -f "$cache/$apk.$$.part" "$cache/$apk"; } || { rm -f "$cache/$apk.$$.part"; exit 1; }
  echo "$sha  $cache/$apk" | sha256sum -c - >/dev/null || { rm -f "$cache/$apk"; echo "$apk: SHA-256 mismatch" >&2; exit 1; }
}
extract_apk() {
  apk=$1; shift
  tar --no-same-owner -xzf "$cache/$apk" -C "$root" "$@" 2>/dev/null || {
    gzip -dc "$cache/$apk" | tar --no-same-owner -xf - -C "$root" "$@"
  }
}
case "$arch" in
  x86_64)
    fetch_apk e2fsprogs-1.47.4-r0.apk c7a99a18206827b09f0cfa2373e6f1db0963845ad8468a378a3b99a7e716a0e8
    fetch_apk e2fsprogs-extra-1.47.4-r0.apk 602afe1eaa5838a25a82254a549df0490a4f94ee8bad07443eb36375b609aa5c
    fetch_apk e2fsprogs-libs-1.47.4-r0.apk 2e067395a6981b06cfd2cd3abf0e6c6574f7ef64d02e01f75fc5323d4a337fb9
    fetch_apk libcom_err-1.47.4-r0.apk 4723d0fb8e286dc6adb54dd3cdaedcd8db54260f75ee778a5acb4c16922c0f52
    fetch_apk libblkid-2.42.3-r1.apk 2512c2bff496ac2b8561a3c814d21d35ce10cda579b3d410f9f96da93a5aaac1
    fetch_apk libuuid-2.42.3-r1.apk 8306e5bb577696c9069fe1dfd9e1dcc39d2d481c6a1b0e707fd03c3e21aa6aa2
    fetch_apk libeconf-0.8.3-r0.apk 2a791c7957961f830cf31b04f35f814a63afcf633badc9052425ff1cf2f64380
    ;;
  aarch64)
    fetch_apk e2fsprogs-1.47.4-r0.apk 52fd401e79ce6b0ff7648733ba4de3135083cd0132543534e72106e7ea767a00
    fetch_apk e2fsprogs-extra-1.47.4-r0.apk 70b0a01bf62349263a8f400809c7512e991b7db13dbebbf9b3a1cb3b3d21efcc
    fetch_apk e2fsprogs-libs-1.47.4-r0.apk 52124971ae397d599aadd79263fcd68fc9e271922ccf8185b124f35fe24c60c8
    fetch_apk libcom_err-1.47.4-r0.apk a75b5955ff57046e33fc2842cfe466dc77d8e68305d5c86c6646b38a069490a2
    fetch_apk libblkid-2.42.3-r1.apk 9d0f24976c575c53c12526b6e078edf34c980c153bc8e5f1c1053cbece5b8cfa
    fetch_apk libuuid-2.42.3-r1.apk 9ce20c7ffe2ccaa7c321893c10564abbca13c3f2edb82f60a35f1f68e004f86c
    fetch_apk libeconf-0.8.3-r0.apk cf0899d49ded0a6891e3cdf1b37887f2ecd77293afe1d8f3cb8937763c83f183
    ;;
esac
extract_apk e2fsprogs-1.47.4-r0.apk sbin/e2fsck sbin/mke2fs etc/mke2fs.conf
extract_apk e2fsprogs-extra-1.47.4-r0.apk usr/sbin/resize2fs
extract_apk e2fsprogs-libs-1.47.4-r0.apk usr/lib/libext2fs.so.2.4 usr/lib/libe2p.so.2.3
extract_apk libcom_err-1.47.4-r0.apk usr/lib/libcom_err.so.2.1
extract_apk libblkid-2.42.3-r1.apk usr/lib/libblkid.so.1.1.0
extract_apk libuuid-2.42.3-r1.apk usr/lib/libuuid.so.1.3.0
extract_apk libeconf-0.8.3-r0.apk usr/lib/libeconf.so.0.8.3
ln -sf mke2fs "$root/sbin/mkfs.ext4"
ln -sf libext2fs.so.2.4 "$root/usr/lib/libext2fs.so.2"
ln -sf libe2p.so.2.3 "$root/usr/lib/libe2p.so.2"
ln -sf libcom_err.so.2.1 "$root/usr/lib/libcom_err.so.2"
ln -sf libblkid.so.1.1.0 "$root/usr/lib/libblkid.so.1"
ln -sf libuuid.so.1.3.0 "$root/usr/lib/libuuid.so.1"
ln -sf libeconf.so.0.8.3 "$root/usr/lib/libeconf.so.0"
install -m 755 "$bin/kiri" "$bin/kiri-init" "$repo/contrib/wsl/kiri-linux/kiri-start" "$root/usr/local/bin/"
if [ -s "$bin/kiri-forge" ]; then
  install -m 755 "$bin/kiri-forge" "$root/usr/local/bin/"
else
  ln -sf kiri "$root/usr/local/bin/kiri-forge"
fi
ln -sf kiri-forge "$root/usr/local/bin/kfg"
ln -sf kiri "$root/usr/local/bin/kbx"
install -m 644 "$repo/contrib/wsl/kiri-linux/wsl.conf" "$root/etc/wsl.conf"
# Bundle zoneinfo and /etc/localtime so WSL 2's Windows-to-Linux timezone sync
# finds /usr/share/zoneinfo and common `-v /etc/localtime:...` bind mounts
# never turn /etc/localtime into a directory (#938).
if [ -d /usr/share/zoneinfo ]; then
  mkdir -p "$root/usr/share/zoneinfo"
  cp -a /usr/share/zoneinfo/. "$root/usr/share/zoneinfo"
fi
if [ -L "$root/usr/share/zoneinfo/Etc/UTC" ] || [ ! -f "$root/usr/share/zoneinfo/Etc/UTC" ]; then
  mkdir -p "$root/usr/share/zoneinfo/Etc"
  rm -f "$root/usr/share/zoneinfo/Etc/UTC"
  write_utc_tzif > "$root/usr/share/zoneinfo/Etc/UTC"
  chmod 644 "$root/usr/share/zoneinfo/Etc/UTC"
fi
if [ -L "$root/usr/share/zoneinfo/UTC" ] || [ ! -f "$root/usr/share/zoneinfo/UTC" ]; then
  rm -f "$root/usr/share/zoneinfo/UTC"
  write_utc_tzif > "$root/usr/share/zoneinfo/UTC"
  chmod 644 "$root/usr/share/zoneinfo/UTC"
fi
ln -snf /usr/share/zoneinfo/Etc/UTC "$root/etc/localtime"
rm -f "$root/etc/timezone"
printf 'Etc/UTC\n' > "$root/etc/timezone"
chmod 644 "$root/etc/timezone"
tar -C "$root" --numeric-owner --owner=0 --group=0 -czf "$out" .
