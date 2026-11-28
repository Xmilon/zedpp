# Zed++ plugins

Plugins are Rust crates compiled into Zed++ (Rust has no stable plugin ABI, so they are built in, not loaded at runtime). Each one is a folder `plugins/<id>/` in the Zed++ source, usually its own git repo.

## Manage

```bash
zedpp-plugin install https://github.com/you/my_plugin   # or file://..., git@..., a local path
zedpp-plugin install <url> --ref v1.2 --run-install-script
zedpp-plugin list
zedpp-plugin disable <id>      # stays compiled, does not start; restart Zed++
zedpp-plugin enable <id>
zedpp-plugin update <id>       # git pull --ff-only, then rebuild
zedpp-plugin remove <id>
zedpp-plugin new <id>          # scaffold a plugin
zedpp-plugin build             # nice -n 15, -j 4 (ZEDPP_JOBS)
```

`install`, `update` and `remove` rebuild unless you pass `--no-build`. Then install the build with `script/zedpp-install`.

An `install.sh` in the plugin never runs on its own. With `--run-install-script` it is printed first, and it runs only when you answer `y`. It runs as you, so only run scripts you trust. The same goes for the plugin's own code: a plugin is full Rust inside your editor.

## Write one

`zedpp-plugin.toml`:

```toml
id = "my_plugin"        # lowercase/digits/_ ; folder name
name = "My Plugin"
version = "0.1.0"
description = "..."
api = 1                 # zedpp_plugin_api::API_VERSION
crate = "my_plugin"     # the crate's package name
members = []            # optional helper crates inside the folder
```

The crate's lib exports `pub static PLUGIN: &dyn zedpp_plugin_api::Plugin`. `build(&self, app)` declares everything, ECS style:

- **systems**: `app.on_workspace(..)` runs for every workspace window (register actions, panels, items). `app.on_title_bar(..)` runs for every title bar.
- **components**: actions, key bindings (`app.cx().bind_keys`), and editor right-click entries (`app.context_menu(..)`).
- **resources**: `app.insert_resource(T: Global)` for shared state other plugins can read.

Use workspace dependencies (`gpui.workspace = true`, ...) so a plugin builds against the Zed++ it is installed into. `sync` regenerates `crates/zedpp_plugins` and the managed members block in the root `Cargo.toml`. Do not edit those by hand.

## Window Builder (bundled)

Run **window builder: open**, or right-click a `.rs` file and choose **Open in Window Builder**. It edits the GPUI view under the cursor:

- an element tree you can drag and drop
- a live canvas with resizable frames
- an inspector for styles, theme colors, text and calls
- a palette of elements
- undo and redo

**Apply** (ctrl-enter) writes the result back through the buffer, so Zed's own undo also works. If the code changed in the editor since the builder read it, Apply asks before overwriting. Comments the tree can't hold are moved above the expression. Code it can't model (loops, closures, helper calls) shows as locked boxes and is written back byte for byte. Its round-trip test passes over all 1,301 view functions in Zed.
