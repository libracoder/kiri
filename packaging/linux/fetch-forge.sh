#!/bin/bash
# The standalone kiri-forge both Linux packages bundle as /usr/bin/kiri-forge.
# By default, fetches the latest published release (verified against SHA256SUMS
# and its OpenPGP signature SHA256SUMS.asc using Kiri's release key, rejecting
# downgrades below the pin), falling back to the version and SHA-256 pinned in
# crates/kiri/src/cli_pins.rs when offline or if downloading a newer archive
# fails. Set KIRI_FORGE_PINNED=1 (or KIRI_FORGE_LATEST=0) to use the pin only,
# or KIRI_FORGE_LATEST=1 to require the latest feed without fallback:
#   packaging/linux/fetch-forge.sh <bindir> [cache-dir] [x86_64|aarch64]
# Leaves <bindir>/kiri-forge, verified, for packaging/linux/build.sh.
set -euo pipefail
dir=$1 cache=${2:-${XDG_CACHE_HOME:-$HOME/.cache}/kiri-linux-cli} arch=${3:-x86_64}
case $arch in
  x86_64) p=FORGE_LINUX_X86_64 ;;
  aarch64) p=FORGE_LINUX_AARCH64 ;;
  *) echo "arch must be x86_64 or aarch64" >&2; exit 1 ;;
esac
root=$(cd "$(dirname "$0")/../.." && pwd)
pins=$root/crates/kiri/src/cli_pins.rs
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

pin_v=$(sed -n 's/^pub const FORGE_VERSION: &str = "\([^"]*\)";.*/\1/p' "$pins" | tr -d '\r')
pin_sum=$(sed -n "s/^pub const $p: (&str, &str) = (FORGE_VERSION, \"\([0-9a-f]*\)\");.*/\1/p" "$pins" | tr -d '\r')
key_fp=$(sed -n 's/^pub const KIRI_ARCHIVE_KEY_FP_HEX: &str = "\([0-9A-F]*\)";.*/\1/p' "$pins" | tr -d '\r')
[ -n "$pin_v" ] && [ -n "$pin_sum" ] && [ -n "$key_fp" ] || { echo "no FORGE_VERSION, $p, or KIRI_ARCHIVE_KEY_FP_HEX pin in $pins" >&2; exit 1; }

is_truthy() {
  case "${1:-}" in
    1|true|yes) return 0 ;;
    *) return 1 ;;
  esac
}
is_falsy() {
  case "${1:-}" in
    0|false|no) return 0 ;;
    *) return 1 ;;
  esac
}

# Returns 0 if dotted numeric version $1 >= $2, else 1.
ver_ge() {
  local IFS=. a b i max x y
  read -r -a a <<< "$1"
  read -r -a b <<< "$2"
  max=${#a[@]}
  [ ${#b[@]} -gt "$max" ] && max=${#b[@]}
  for ((i = 0; i < max; i++)); do
    x=$((10#${a[i]:-0}))
    y=$((10#${b[i]:-0}))
    if [ "$x" -gt "$y" ]; then return 0; fi
    if [ "$x" -lt "$y" ]; then return 1; fi
  done
  return 0
}

resolve_latest() {
  local feed_url feed lv lsum lname key_file
  feed_url="https://download.runkiri.com/latest-forge-linux-$arch.json?v=$(date +%s)"
  feed=$(curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 --max-time 15 "$feed_url") || return 1
  lv=$(printf '%s\n' "$feed" | sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([0-9][0-9.]*\)".*/\1/p' | head -1)
  lsum=$(printf '%s\n' "$feed" | sed -n 's/.*"sha256"[[:space:]]*:[[:space:]]*"\([0-9a-fA-F]\{64\}\)".*/\1/p' | head -1 | tr '[:upper:]' '[:lower:]')
  [ -n "$lv" ] && [ -n "$lsum" ] || return 1
  if ! ver_ge "$lv" "$pin_v"; then
    echo "forge feed version $lv is older than pinned $pin_v" >&2
    return 1
  fi
  if [ "$lv" = "$pin_v" ]; then
    [ "$lsum" = "$pin_sum" ] || { echo "forge $lv feed sha256 disagrees with pin" >&2; return 1; }
    v=$lv sum=$lsum
    return 0
  fi
  lname=kiri-forge-$lv-linux-$arch.tar.gz
  curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 --max-time 15 \
    -o "$work/SHA256SUMS" "https://download.runkiri.com/forge/$lv/SHA256SUMS" || return 1
  curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 --max-time 15 \
    -o "$work/SHA256SUMS.asc" "https://download.runkiri.com/forge/$lv/SHA256SUMS.asc" || return 1
  command -v gpg >/dev/null 2>&1 || { echo "gpg unavailable to verify forge $lv SHA256SUMS.asc" >&2; return 1; }
  if [ -n "${KIRI_FORGE_GPG_KEY:-}" ] && [ -f "$KIRI_FORGE_GPG_KEY" ]; then
    key_file=$KIRI_FORGE_GPG_KEY
  else
    key_file=$work/kiri-archive-key.asc
    tr -d '\r' < "$pins" | sed -n '/^-----BEGIN PGP PUBLIC KEY BLOCK-----$/,/^-----END PGP PUBLIC KEY BLOCK-----$/p' > "$key_file"
    [ -s "$key_file" ] || { echo "could not extract Kiri release PGP key from $pins" >&2; return 1; }
  fi
  mkdir -p "$work/gpg" && chmod 700 "$work/gpg"
  GNUPGHOME="$work/gpg" gpg --batch --quiet --import "$key_file" || return 1
  GNUPGHOME="$work/gpg" gpg --batch --status-fd 1 --verify "$work/SHA256SUMS.asc" "$work/SHA256SUMS" > "$work/gpg.status" || return 1
  if ! grep -Fq "[GNUPG:] VALIDSIG $key_fp " "$work/gpg.status"; then
    echo "PGP signature fingerprint mismatch for kiri-forge $lv SHA256SUMS" >&2
    return 1
  fi
  tr -d '\r' < "$work/SHA256SUMS" | grep -Fqx "$lsum  $lname" || return 1
  v=$lv sum=$lsum
}

fetch_and_install() {
  local fv=$1 fsum=$2 fname f
  fname=kiri-forge-$fv-linux-$arch.tar.gz
  f=$cache/$fname
  if [ ! -f "$f" ]; then
    # HTTPS only, redirects included; a failed download leaves no .part behind.
    # The .part is this process's own, as CI jobs on one machine share the cache.
    if ! curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 -o "$f.$$.part" "https://download.runkiri.com/forge/$fv/$fname"; then
      rm -f "$f.$$.part"
      echo "could not download https://download.runkiri.com/forge/$fv/$fname" >&2
      return 1
    fi
    mv "$f.$$.part" "$f"
  fi
  echo "$fsum  $f" | sha256sum -c --quiet - || { echo "$fname does not match the expected SHA-256; delete $f and retry" >&2; return 1; }
  rm -rf "$work/unpack" && mkdir -p "$work/unpack" || return 1
  tar xzf "$f" -C "$work/unpack" kiri-forge || { echo "$fname has no kiri-forge" >&2; return 1; }
  install -m 755 "$work/unpack/kiri-forge" "$dir/kiri-forge" || return 1
  echo "$dir: kiri-forge $fv ($arch)"
}

pinned_only=0
if is_truthy "${KIRI_FORGE_PINNED:-}" || is_falsy "${KIRI_FORGE_LATEST:-}"; then
  pinned_only=1
fi
require_latest=0
if is_truthy "${KIRI_FORGE_LATEST:-}"; then
  require_latest=1
fi

v=$pin_v sum=$pin_sum
if [ "$pinned_only" -eq 0 ]; then
  if ! resolve_latest; then
    if [ "$require_latest" -eq 1 ]; then
      echo "failed to fetch and verify latest kiri-forge for linux-$arch" >&2
      exit 1
    fi
    echo "note: could not resolve latest kiri-forge for linux-$arch; using pinned $pin_v" >&2
    v=$pin_v sum=$pin_sum
  fi
fi

mkdir -p "$dir" "$cache"
dir=$(cd "$dir" && pwd)
if ! fetch_and_install "$v" "$sum"; then
  if [ "$require_latest" -eq 0 ] && [ "$v" != "$pin_v" ]; then
    echo "note: could not download/verify kiri-forge $v for linux-$arch; falling back to pinned $pin_v" >&2
    fetch_and_install "$pin_v" "$pin_sum" || exit 1
  else
    exit 1
  fi
fi
