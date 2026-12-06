#!/usr/bin/env bash
# Copies your Zed++ changes from the fork checkout into this kit, ready to commit and push.
#   ./export.sh && git add -A && git commit -m "..." && git push
set -euo pipefail
kit=$(cd "$(dirname "$0")" && pwd)
src=${ZEDPP_SRC:-$HOME/Projects/zedpp}

# Changes to Zed's own files (everything except our crate and installer, which are copied whole).
whole=(crates/zedpp_addons crates/zedpp_plugin_api crates/zedpp_plugins plugins)
# Diff against the pinned Zed tag, not HEAD: local commits on a feature branch must be included.
git -C "$src" diff "$(cat "$kit/ZED_VERSION")" -- . "${whole[@]/#/:(exclude)}" ':(exclude)script/zedpp-install' >"$kit/patches/zed.patch"
for dir in "${whole[@]}"; do
  rm -rf "${kit:?}/$dir"
  mkdir -p "$kit/$(dirname "$dir")"
  rsync -a --exclude target --exclude .git "$src/$dir/" "$kit/$dir/"
done
install -m755 "$src/script/zedpp-install" "$kit/script/zedpp-install"
install -m755 "$HOME/.local/bin/zedpp" "$HOME/.local/bin/zedpp-preview" "$kit/bin/"
[[ -f $HOME/.local/bin/zedpp-plugin ]] && install -m755 "$HOME/.local/bin/zedpp-plugin" "$kit/bin/"
rm -rf "$kit/addons" && mkdir -p "$kit/addons"
for addon in "$HOME"/.config/zed/addons/*/; do
  cp -r "$addon" "$kit/addons/"
done
echo "Exported $(wc -l <"$kit/patches/zed.patch") patch lines, crate, scripts and $(ls "$kit/addons" | wc -l) add-ons."
