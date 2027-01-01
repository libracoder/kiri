#!/bin/sh
# Builds Kiri's guest kernels: allnoconfig + kiri-box.config (sandbox) and
# kiri-box.config + kiri.config (full engine), no modules.
# KARCH=arm64 (default): arm64 Image / Image-box for Apple Silicon and ARM64 KVM.
# KARCH=x86_64: bzImage / bzImage-box for Intel Macs and x86_64 KVM, with Arm
# platform lines stripped and kiri-x86_64.config appended.
# KFLAVOR=all (default) builds both engine and box kernels; set KFLAVOR=engine
# or KFLAVOR=box to build only one.
# Runs inside a Debian container and writes to /out.
set -eu
KVER="${KVER:-6.18.58}"
KARCH="${KARCH:-arm64}"
KFLAVOR="${KFLAVOR:-all}"
case "$KARCH-$(uname -m)" in
  arm64-aarch64) cross="" pkgs="" ;;
  x86_64-x86_64) cross="" pkgs=lz4 ;;
  x86_64-*) cross=x86_64-linux-gnu- pkgs="gcc-x86-64-linux-gnu lz4" ;;
  arm64-*) cross=aarch64-linux-gnu- pkgs=gcc-aarch64-linux-gnu ;;
  *) echo "KARCH must be arm64 or x86_64" >&2; exit 1 ;;
esac
case "$KFLAVOR" in
  all|engine|box) ;;
  *) echo "KFLAVOR must be all, engine, or box" >&2; exit 1 ;;
esac
apt-get update -qq && apt-get install -y -qq build-essential flex bison bc libssl-dev libelf-dev dwarves curl xz-utils python3 $pkgs >/dev/null
cd /build
[ -f "linux-$KVER/Makefile" ] && [ -f "linux-$KVER/scripts/Kbuild.include" ] || { rm -rf "linux-$KVER"; curl -fsSL "https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-$KVER.tar.xz" | tar xJ; }
cd "linux-$KVER"
# Kiri's kernel patches. Reverse-apply in reverse order first so stacked
# patches on a cached tree stay clean.
printf '%s\n' /src/patches/*.patch | sort -r | while IFS= read -r p; do
  patch -p1 -R -s -f --dry-run < "$p" >/dev/null 2>&1 && patch -p1 -R -s < "$p" || true
done
for p in /src/patches/*.patch; do
  patch -p1 --fuzz=0 -N -s < "$p"
done
# Out-of-tree builds (O=...) require a clean source tree (legacy cached volumes
# may still hold in-tree build artifacts for $KARCH from earlier builds).
srcarch="$KARCH"
[ "$srcarch" = x86_64 ] && srcarch=x86
if [ -f .config ] || [ -d include/config ] || [ -d "arch/$srcarch/include/generated" ]; then
  make -s ARCH="$KARCH" CROSS_COMPILE="$cross" mrproper
fi

build_flavor() {
  flavor="$1"
  obj="/build/obj-$flavor-$KARCH"
  mkdir -p "$obj"
  raw="/tmp/kiri-$flavor-raw.config"
  config="/tmp/kiri-$flavor-$KARCH.config"
  if [ "$flavor" = box ]; then
    cat /src/kiri-box.config > "$raw"
  else
    cat /src/kiri-box.config /src/kiri.config > "$raw"
  fi
  if [ "$KARCH" = x86_64 ]; then
    grep -vE '^CONFIG_(ARM|ARM64)_|^CONFIG_(RTC_DRV_PL031|PCI_HOST_GENERIC|VIRTUALIZATION|KVM)=' "$raw" > "$config"
    cat /src/kiri-x86_64.config >> "$config"
  else
    cp "$raw" "$config"
  fi
  make -s O="$obj" ARCH="$KARCH" CROSS_COMPILE="$cross" allnoconfig KCONFIG_ALLCONFIG="$config"
  missing=0
  for line in $(grep -E '^CONFIG_[A-Z0-9_]+=y' "$config"); do
    grep -qx "$line" "$obj/.config" || { echo "MISSING ($flavor): $line"; missing=1; }
  done
  [ "$missing" = 0 ] || { echo "some options were not applied for $flavor (dependency not met)" >&2; exit 1; }
  suffix=""
  [ "$flavor" = box ] && suffix="-box"
  if [ "$KARCH" = x86_64 ]; then
    make -s -j"$(nproc)" O="$obj" ARCH=x86_64 CROSS_COMPILE="$cross" bzImage
    cp --sparse=never "$obj/arch/x86/boot/bzImage" "/out/bzImage$suffix"
    cp --sparse=never "$obj/.config" "/out/.config$suffix"
    ls -la "/out/bzImage$suffix"
  else
    make -s -j"$(nproc)" O="$obj" ARCH=arm64 CROSS_COMPILE="$cross" Image
    cp --sparse=never "$obj/arch/arm64/boot/Image" "/out/Image$suffix"
    cp --sparse=never "$obj/.config" "/out/.config$suffix"
    ls -la "/out/Image$suffix"
  fi
}

case "$KFLAVOR" in
  all)
    build_flavor engine
    build_flavor box
    ;;
  engine)
    build_flavor engine
    ;;
  box)
    build_flavor box
    ;;
esac
