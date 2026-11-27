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
| Run button | `src/run_widget.rs` | Green **Run** in the title bar runs the best option for the file; the arrow lists every option (project, add-ons, this file, all tasks). Red stop button while a task runs. |
| Minecraft / Sunrise | `src/contributions.rs` | NeoForge/Fabric/Forge mods: run client/server, data generation, build jar, Fabric sources. Sunrise mods: run, build, check, WASM, search hooks. All from the Run button. |
| Database panel | `src/database.rs`, `src/db_engine.rs`, `src/sql.rs` | SQLite files in the project plus MySQL/MariaDB and Postgres from `~/.config/zed/zedpp/connections.json` (passwords come from an environment variable, never the file). Click a table to browse 500 rows a page; double-click a cell to edit; + / trash / NULL buttons; click a header to sort; filter box (a `WHERE` condition for tables, a text search for query results); Cancel stops a long query. |
| SQL query files | same | Panel's file button makes `query.sql`; `-- db: dev.db` (or a connection name) picks the database; **Ctrl+Enter** or right-click runs the statement under the cursor or the selection; "Run SQL File" runs it all. |
| Markdown and HTML preview panel | `src/markdown.rs`, `src/html.rs` | Dock icon; follows the Markdown or HTML file you edit. HTML is rendered by headless Chromium and refreshes as you type. |
| Live HTML preview window | `src/preview.rs` + `bin/zedpp-preview` | Eye button in the status bar opens a browser window that reloads on save; click again to close. |
| Hooks | `src/contributions.rs` | `run`, `contextMenu`, `statusBar` and `onSave` entries in any add-on's `addon.json`. See [HOOKS.md](HOOKS.md). |
| Task/keymap add-ons | `bin/zedpp` + `addons/` | `zedpp list`, `zedpp new NAME`, `zedpp enable/disable NAME`. |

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

```bash
zedpp-update --check   # is there a newer stable Zed?
zedpp-update           # move Zed++ onto it
```

`zedpp-update` saves your changes into the kit, builds the new version in a separate checkout
(`~/Projects/zedpp.next`), runs the add-on tests, and swaps it in only if all of that passed.
If the patch conflicts, it stops, lists the files, and leaves your current Zed++ alone.
