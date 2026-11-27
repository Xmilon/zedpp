#!/usr/bin/env bash
# Copies your Zed++ changes from the fork checkout into this kit, ready to commit and push.
#   ./export.sh && git add -A && git commit -m "..." && git push
set -euo pipefail
kit=$(cd "$(dirname "$0")" && pwd)
src=${ZEDPP_SRC:-$HOME/Projects/zedpp}

# Changes to Zed's own files (everything except our crate and installer, which are copied whole).
git -C "$src" diff HEAD -- . ':(exclude)crates/zedpp_addons' ':(exclude)script/zedpp-install' >"$kit/patches/zed.patch"
rm -rf "$kit/crates/zedpp_addons"
cp -r "$src/crates/zedpp_addons" "$kit/crates/"
install -m755 "$src/script/zedpp-install" "$kit/script/zedpp-install"
install -m755 "$HOME/.local/bin/zedpp" "$HOME/.local/bin/zedpp-preview" "$kit/bin/"
rm -rf "$kit/addons" && mkdir -p "$kit/addons"
for addon in "$HOME"/.config/zed/addons/*/; do
  cp -r "$addon" "$kit/addons/"
done
echo "Exported $(wc -l <"$kit/patches/zed.patch") patch lines, crate, scripts and $(ls "$kit/addons" | wc -l) add-ons."
