# Zed++

My fork of [Zed](https://zed.dev) with built-in add-ons, kept as a small kit: one patch to Zed's
own files, one Rust crate with the features, and a few scripts. The installer fetches Zed at the
pinned version (`ZED_VERSION`), applies the kit, builds it and installs it as the **Zed++** app
and default editor. Your Zed settings, themes and extensions are shared with Zed++ (`~/.config/zed`).

## Install (one line)

```bash
gh repo clone Xmilon/zedpp ~/Projects/zedpp-kit && ~/Projects/zedpp-kit/install.sh
```

The first build takes about 20 minutes. Rebuilds after a change take 20-60 seconds. Needs `git rustup clang mold sqlite python`
(the installer tells you what is missing). Builds run with 4 jobs so the desktop stays usable;
set `ZEDPP_JOBS=8` if you have the RAM.

## What is in it

| Feature | Where | How to use |
|---|---|---|
| Database panel (SQLite) | `crates/zedpp_addons/src/database.rs` | Dock icon or `zedpp database: toggle focus`. Browse `.db` files, click a table, run SQL, resize columns/sidebar by dragging. |
| SQL query files | same | Panel's file button makes `query.sql`; `-- db: dev.db` picks the database; **Ctrl+Enter** runs the statement under the cursor (or the selection). |
| Markdown preview panel | `src/markdown.rs` | Dock icon or `zedpp markdown: toggle focus`; follows the Markdown file you edit. |
| Live HTML preview | `src/preview.rs` + `bin/zedpp-preview` | Eye button in the status bar opens a browser window that reloads on save; click again to close. |
| Task/keymap add-ons | `bin/zedpp` + `addons/` | `zedpp list`, `zedpp new NAME`, `zedpp enable/disable NAME` (run configs, SQLite tasks, Claude console, ...). |

## Adding your own native feature

1. Create `crates/zedpp_addons/src/<name>.rs` with `pub fn init(cx: &mut gpui::App)`.
2. Add `mod <name>;` and `<name>::init(cx);` to `crates/zedpp_addons/src/zedpp_addons.rs`.
3. Build in the fork checkout (`~/Projects/zedpp`):
   `nice -n 15 cargo build --profile zedpp -p zed -j 4 && script/zedpp-install`
4. Save it here: `~/Projects/zedpp-kit/export.sh`, then commit and push.

`database.rs` (a dock panel) and `preview.rs` (a status-bar button) are working examples to copy.
Tip: never read the `Workspace` inside a callback the workspace itself triggers (status-bar
`set_active_pane_item`, `Panel::set_active`); Zed panics with "already being updated".
Hold the `Project` instead, or defer with `cx.spawn`.

## Updating to a newer Zed

Change `ZED_VERSION`, delete or move `~/Projects/zedpp`, run `install.sh`. If the patch no longer
applies, the conflicts are small (about 40 lines across 6 files, in `patches/zed.patch`).
