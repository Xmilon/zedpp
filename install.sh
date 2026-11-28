#!/usr/bin/env bash
# Zed++ installer: fetches Zed at the pinned tag, applies the Zed++ patch and add-on crate,
# builds it (first build ~20 min, later rebuilds ~20-60 s), then installs the app and scripts.
# Safe to re-run: it never overwrites your fork checkout's add-on code or your add-on configs.
set -euo pipefail
kit=$(cd "$(dirname "$0")" && pwd)
src=${ZEDPP_SRC:-$HOME/Projects/zedpp}
tag=$(cat "$kit/ZED_VERSION")

missing=()
for pair in git:git cargo:rustup clang:clang mold:mold sqlite3:sqlite python3:python; do
  command -v "${pair%%:*}" >/dev/null || missing+=("${pair#*:}")
done
if ((${#missing[@]})); then
  echo "Missing tools. Install them, then re-run:  sudo pacman -S --needed ${missing[*]}" >&2
  exit 1
fi

if [[ ! -d $src/.git ]]; then
  git clone --depth 1 --branch "$tag" https://github.com/zed-industries/zed "$src"
fi
if ! grep -q zedpp_addons "$src/Cargo.toml"; then
  git -C "$src" apply "$kit/patches/zed.patch"
fi
for dir in crates/zedpp_addons crates/zedpp_plugin_api crates/zedpp_plugins plugins; do
if [[ ! -d $src/$dir ]]; then
  mkdir -p "$src/$(dirname "$dir")"
  cp -r "$kit/$dir" "$src/$dir"
elif ! diff -rq --exclude target "$kit/$dir" "$src/$dir" >/dev/null; then
  echo "Note: $src/$dir differs from the kit; keeping yours (run ./export.sh to save it here)."
fi
done
install -Dm755 "$kit/script/zedpp-install" "$src/script/zedpp-install"

# 4 jobs keeps a 16 GB machine responsive; raise ZEDPP_JOBS if you have more RAM.
(cd "$src" && nice -n 15 cargo build --profile zedpp -p zed -j "${ZEDPP_JOBS:-4}")

install -Dm755 "$kit/bin/zedpp" "$kit/bin/zedpp-preview" "$kit/bin/zedpp-update" "$kit/bin/zedpp-plugin" -t "$HOME/.local/bin"
mkdir -p "$HOME/.config/zed/addons"
for addon in "$kit"/addons/*/; do
  name=$(basename "$addon")
  [[ -e $HOME/.config/zed/addons/$name ]] || cp -r "$addon" "$HOME/.config/zed/addons/"
done
"$HOME/.local/bin/zedpp" apply
"$src/script/zedpp-install"
