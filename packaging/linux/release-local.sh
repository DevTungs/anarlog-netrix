#!/usr/bin/env bash
# Builds on this machine (Vulkan, warm cargo cache) and publishes a GitHub pre-release build-N.
# usage: packaging/linux/release-local.sh      (commit your changes first)
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
slug=DevTungs/anarlog-netrix
src=$HOME/.cache/anarlog/src
target=$HOME/.cache/anarlog/target
cd "$repo"
PATH="$PATH:$(ls -d $HOME/.local/share/gem/ruby/*/bin 2>/dev/null | tr "\n" ":")" # where `gem install --user-install fpm` puts fpm

git diff --quiet && git diff --cached --quiet || { echo "commit your changes first" >&2; exit 1; }
git push -q origin main

# same number the in-app update check compares against
last=$(gh release list -R "$slug" -L 100 --json tagName --jq '[.[].tagName|select(startswith("build-"))|ltrimstr("build-")|tonumber]|max // 0')
n=$((last + 1))
version="2.0.22.$n"

rsync -a --delete --exclude target --exclude .git --exclude .github --exclude dist "$repo/" "$src/"
(cd "$src/apps/desktop" &&
  VULKAN_SDK=$HOME/.cache/anarlog/vk-wrap CARGO_TARGET_DIR=$target ANARLOG_BUILD_NUMBER=$n \
  cargo build --release --offline)

BINARY=$target/release/desktop-gpui packaging/linux/build-packages.sh "$version"

# Arch package from the staged tree
rm -rf dist/arch && mkdir -p dist/arch && cp -a dist/root dist/arch/root && cp packaging/linux/PKGBUILD dist/arch/
(cd dist/arch && PKGVER="$version" makepkg -f --nodeps)

# the .rpm only exists when fpm is installed (it is not in a stock Arch)
files=(dist/arch/*.pkg.tar.zst)
compgen -G "dist/*.rpm" >/dev/null && files+=(dist/*.rpm)
gh release create "build-$n" -R "$slug" --target "$(git rev-parse HEAD)" --prerelease \
  --title "build-$n" --notes "Local build of $(git rev-parse --short HEAD)" "${files[@]}"
echo "released build-$n"
