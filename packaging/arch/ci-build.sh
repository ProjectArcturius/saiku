#!/usr/bin/env bash
# Build the Arch package in an Arch container. Run from the repo root on the host:
#
#   python3 packaging/source.py --out dist
#   docker run --rm -v "$PWD:/src" -w /src archlinux:latest \
#     bash packaging/arch/ci-build.sh /src/dist
#
# 为什么在 /tmp 的副本里跑：makepkg 拒绝以 root 运行，而 GitHub runner 的
# checkout 挂在 workspace 里；在副本上 chown 给非特权用户，不碰 host checkout。
# 复制出来的包与 smoke test 都留在容器内，最后把 .pkg.tar.zst 放进 /src/dist。
set -euo pipefail
out="${1:-/src/dist}"

pacman -Syu --noconfirm --needed base-devel rust nodejs npm git fakeroot
id builder >/dev/null 2>&1 || useradd -m builder

work=/tmp/saiku-arch
rm -rf "$work"
mkdir -p "$work"
cp -a /src/. "$work/"
chown -R builder:builder "$work"

aur_dir="$work/dist/saiku-aur"
source_archive=$(find "$work/dist" -maxdepth 1 -name 'saiku-*-source.tar.gz' -type f | head -n 1)
if [ -z "$source_archive" ]; then
  echo 'no source archive under dist; run packaging/source.py first' >&2
  exit 1
fi
cp "$source_archive" "$aur_dir/"
chown builder:builder "$aur_dir/$(basename "$source_archive")"

# The recipe and its matching source archive must sit in the same directory.
runuser -u builder -- bash -c 'cd "$1" && makepkg --noconfirm' _ "$aur_dir"
version=$(sed -n 's/^pkgver=//p' "$aur_dir/PKGBUILD")
pkg=$(find "$aur_dir" -maxdepth 1 -name "saiku-${version}-1-*.pkg.tar.zst" -type f | head -n 1)
if [ -z "$pkg" ]; then
  echo "makepkg produced no package for $version" >&2
  exit 1
fi

# Install the built package and verify the installed binary, not just the archive.
pacman -U --noconfirm "$pkg"
reported=$(saiku --version)
if [ "$reported" != "saiku $version" ]; then
  echo "installed binary reports $reported, expected saiku $version" >&2
  exit 1
fi

mkdir -p "$out"
cp "$pkg" "$out/"
ls -l "$out/$(basename "$pkg")"
