# Zed++ hooks

Every place you can plug into Zed++, from "edit a JSON file" to "write Rust".

## 1. No code: `addon.json`

Each add-on is a folder `~/.config/zed/addons/<name>/` with an `addon.json`. Create one with
`zedpp new <name>`. Turn it off with `zedpp disable <name>`.

| Key | Where it shows up | Needs `zedpp apply`? |
|---|---|---|
| `tasks` | Zed's task list (`alt-shift-t`) and the run button's "Other tasks" group | yes |
| `keymap` | key bindings (Zed `keymap.json` blocks) | yes |
| `run` | the green Run button's "Add-ons" group | no, read live |
| `contextMenu` | at the top of the editor's right-click menu | no |
| `statusBar` | a button in the status bar | no (it updates when you switch files) |
| `onSave` | runs after you save a matching file | no |

Every `run`, `contextMenu`, `statusBar` and `onSave` entry is a Zed task (`command`, `args`,
`cwd`, `env`, `reveal`, `hide`, `use_new_terminal`, ...). The task variables work in them:
`$ZED_FILE`, `$ZED_SELECTED_TEXT`, `$ZED_ROW`, `$ZED_WORKTREE_ROOT`, `$ZED_DIRNAME`,
`$ZED_STEM`, `$ZED_SYMBOL`. Add `when` to show an entry only where it makes sense:

- `"extensions": ["java", "kt"]`: the active file has one of these extensions.
- `"files": ["build.gradle"]`: this file exists in the active file's folder or a parent folder,
  up to the project root.

```jsonc
{
  "description": "My hooks",
  "run": [
    { "label": "Deploy", "command": "./deploy.sh", "when": { "files": ["deploy.sh"] } }
  ],
  "contextMenu": [
    { "label": "Explain with Claude", "command": "claude -p \"Explain: $ZED_SELECTED_TEXT\"" }
  ],
  "statusBar": [
    { "label": "Clippy", "command": "cargo clippy", "when": { "files": ["Cargo.toml"] } }
  ],
  "onSave": [
    { "label": "Format Java", "command": "google-java-format -i \"$ZED_FILE\"",
      "reveal": "never", "hide": "on_success", "when": { "extensions": ["java"] } }
  ]
}
```

Bind any of these to a key in `keymap`:

```jsonc
"keymap": [
  { "context": "Workspace",
    "bindings": { "ctrl-alt-d": ["zedpp::RunAddonCommand", { "label": "Deploy" }] } }
]
```

### Built-in run options

The Run button also detects projects without any add-on:

- Sunrise mods (`sunrise-mod.toml`): run the game with the mod, build, check, build as WASM,
  search API hooks, update the SDK.
- Minecraft Java mods (Gradle with NeoForge, Fabric or Forge): run client, run server, data
  generation, build the mod jar, clean, and for Fabric "generate sources".
- Other Gradle projects: build, test, run.
- `.sql` files: run the statement under the cursor, run the file.

To add more detectors, see `project_options` in `crates/zedpp_addons/src/contributions.rs`.

## 2. Rust: the hooks patched into Zed

These live in `patches/zed.patch`. Call them from `crates/zedpp_addons`.

| Hook | What it does |
|---|---|
| `TitleBar::add_extra_item(view)` | puts any view in the title bar, left of the call controls. The run button uses it. |
| `editor::ContextMenuExtensions` (global) | push `Fn(&Editor, &App) -> Vec<(label, action)>` to add right-click entries. |
| `zedpp_addons::init` in `crates/zed/src/main.rs` | the entry point for all Zed++ code. |

Hooks that stock Zed already has, and that the add-ons use:

| Zed API | Used for |
|---|---|
| `cx.observe_new::<Workspace>(…)` | per-window setup: panels, actions, status items |
| `workspace.add_panel(…)` + the `Panel` trait | dock panels (Database, Markdown/HTML preview) |
| `workspace.status_bar().add_left_item / add_right_item` + `StatusItemView` | status bar items |
| `workspace.register_action(…)` + `actions!` / `#[derive(Action)]` | commands in the palette, bindable keys |
| `cx.observe_new::<Editor>(…)` + `EditorEvent` (`Saved`, `BufferEdited`, ...) | file events (`onSave`, live HTML preview) |
| `task::TaskTemplate` + `workspace.schedule_resolved_task` | run commands in Zed's terminal |
| `assets/keymaps/default-linux.json` | default key bindings, with contexts such as `Editor && extension == sql` |

Rebuild after a Rust change (about a minute):

```bash
cd ~/Projects/zedpp && nice -n 15 cargo build --profile zedpp -p zed -j 4 && script/zedpp-install
```

## 3. How far this is from VS Code

Honest summary:

- Same idea as VS Code's `contributes`: menus, status bar, commands, keys, run configurations,
  file-event hooks. All of them are declarative JSON, and they show up without a restart.
- Missing: an extension *runtime*. VS Code extensions run JavaScript that can draw their own UI
  and talk to the editor API at any time. Here, JSON hooks run shell commands, and anything
  richer is Rust compiled into Zed++. Zed's own WebAssembly extensions (languages, themes,
  slash commands, MCP servers) still work as usual from the Extensions page.
- VS Code extensions themselves do not run in Zed or Zed++.

## 4. IntelliJ-style features

OpenIDEA is a separate, small Rust IDE that copies IntelliJ workflows. It is not related to
JetBrains code, so there is nothing to import from it. Zed++ takes the same ideas directly:

| IntelliJ | Zed++ |
|---|---|
| Run configurations dropdown, green Run, red Stop | title bar Run button |
| Database tool window | Database panel (SQLite, MySQL/MariaDB, Postgres; edit, sort, filter, page) |
| Run SQL with Ctrl+Enter, right-click "Execute" | same, in `.sql` files |
| IntelliJ keymap | `"base_keymap": "JetBrains"` in settings |
| Go to class/file/symbol, find usages, rename | Zed's LSP features, on the JetBrains keys |
| Minecraft Development plugin | Run options for NeoForge/Fabric/Forge (run client, data generation, build jar) |

### How the editor "knows" the Minecraft API

IntelliJ does not have special Minecraft knowledge: it reads the decompiled Minecraft sources
that the Gradle plugin produces, and indexes them. Zed++ gets the same through the language
servers:

- Java mods: `jdtls` imports the Gradle project. NeoForge (ModDevGradle/NeoGradle) attaches
  Minecraft sources by itself. For Fabric, run "Minecraft (Fabric): generate sources" once, then
  restart the language server. After that, go-to-definition, completion and docs work on
  Minecraft classes.
- Sunrise mods: `rust-analyzer` reads the Sunrise crates like any Rust dependency, so
  completion and go-to-definition work on the whole Sunrise API. "Sunrise: search API hooks…"
  searches the hook list from the terminal.
