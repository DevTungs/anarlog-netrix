#!/usr/bin/env bash
# Stages the release binary into dist/root and builds .deb/.rpm (fpm) from it.
# usage: packaging/linux/build-packages.sh <version>   (run from the repository root)
set -euo pipefail
version="${1:?version, e.g. 2.0.22}"
binary=${BINARY:-apps/desktop/target/release/desktop-gpui}
[ -x "$binary" ] || { echo "missing $binary: run cargo build --release in apps/desktop" >&2; exit 1; }

root="$PWD/dist/root"
rm -rf "$root" && mkdir -p "$root"
install -Dm755 "$binary" "$root/usr/bin/anarlog"
install -Dm644 packaging/linux/anarlog.desktop "$root/usr/share/applications/anarlog.desktop"
install -Dm644 LICENSE "$root/usr/share/licenses/anarlog-netrix/LICENSE"
for size in 32 48 64 128 256 512; do
  dir="$root/usr/share/icons/hicolor/${size}x${size}/apps"
  mkdir -p "$dir"
  rsvg-convert -w "$size" -h "$size" packaging/linux/anarlog.svg -o "$dir/anarlog.png"
done

# .deb and .rpm via fpm (the Arch package is built from dist/root by packaging/linux/PKGBUILD)
if command -v fpm >/dev/null; then
  for format in rpm; do
    fpm -s dir -t "$format" -n anarlog-netrix -v "$version" --iteration 1 -a native \
      --license MIT --maintainer "Netrix <noreply@example.invalid>" \
      --url "https://github.com/fastrepl/anarlog" \
      --description "Anarlog fork: local-first AI meeting notepad (Vulkan Whisper, Netrix theme)" \
      --provides anarlog --conflicts anarlog-bin --replaces anarlog-bin \
      -C "$root" -p dist/ usr
  done
fi
ls -la dist
