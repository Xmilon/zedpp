//! Zed++ add-ons: native features compiled into the editor. Each module has an `init` that hooks
//! into the workspace (panels, status-bar items, title-bar items, actions). To add one: create
//! `src/<name>.rs` with `pub fn init(cx: &mut App)`, then add `mod <name>;` and `<name>::init(cx);`.

use gpui::App;

mod browser;
mod contributions;
mod database;
mod db_engine;
mod html;
mod markdown;
mod mc_registry;
mod mc_tools;
mod modules;
mod preview;
mod run_widget;
mod scratch;
mod sql;
mod sunrise_hooks;

pub(crate) struct BuiltinFeature {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    init: fn(&mut App),
}

/// Init order matters: it is the order observers and context-menu hooks are registered in.
pub(crate) const BUILTIN_FEATURES: &[BuiltinFeature] = &[
    BuiltinFeature { id: "preview", name: "Live HTML preview", description: "Status-bar button that opens a live preview window for HTML files.", init: preview::init },
    BuiltinFeature { id: "database", name: "Database panel", description: "Database panel and Run SQL actions for .sql files. The Run button's SQL entry needs it.", init: database::init },
    BuiltinFeature { id: "markdown", name: "Preview panel", description: "Dock panel that previews Markdown files.", init: markdown::init },
    BuiltinFeature { id: "run_widget", name: "Run/Build button", description: "Title-bar Run/Build button and the run/build active file shortcuts (ctrl-f10, ctrl-f9).", init: run_widget::init },
    BuiltinFeature { id: "scratch", name: "Scratch files", description: "Untitled buffers become scratch files once a language is chosen.", init: scratch::init },
    BuiltinFeature { id: "contributions", name: "Add-on hooks", description: "Add-on run, contextMenu, statusBar and onSave entries. Add-on entries in the Run button still work without it.", init: contributions::init },
    BuiltinFeature { id: "mc_registry", name: "Minecraft registry panel", description: "Panel for browsing Minecraft registries.", init: mc_registry::init },
    BuiltinFeature { id: "mc_tools", name: "Minecraft tools", description: "New mod wizard, Go to Mixin Target and access file checks.", init: mc_tools::init },
    BuiltinFeature { id: "sunrise_hooks", name: "Sunrise API panel", description: "Panel and context-menu entry for inserting Sunrise API items in mods.", init: sunrise_hooks::init },
];

const BUILTIN_PREFIX: &str = "builtin:";

pub(crate) fn builtin_disabled_id(id: &str) -> String {
    format!("{BUILTIN_PREFIX}{id}")
}

fn enabled_features<'a>(disabled: &[String]) -> Vec<&'a BuiltinFeature> {
    BUILTIN_FEATURES
        .iter()
        .filter(|feature| !disabled.contains(&builtin_disabled_id(feature.id)))
        .collect()
}

pub fn init(cx: &mut App) {
    let disabled = modules::read_disabled_plugins(&zedpp_plugin_api::settings_file());
    for feature in enabled_features(&disabled) {
        (feature.init)(cx);
    }
    modules::init(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_list_selects_features() {
        let disabled = ["builtin:database".to_string(), "database".to_string(), "other".to_string()];
        let ids: Vec<_> = enabled_features(&disabled).iter().map(|feature| feature.id).collect();
        assert_eq!(ids.len(), BUILTIN_FEATURES.len() - 1);
        assert!(!ids.contains(&"database"));
        assert!(ids.contains(&"preview"));
    }
}

/// Lowercase extension of the file an editor shows, e.g. `"sql"`.
pub(crate) fn editor_extension(editor: &editor::Editor, cx: &App) -> Option<String> {
    let buffer = editor.buffer().read(cx).as_singleton()?;
    let file = buffer.read(cx).file()?;
    std::path::Path::new(file.file_name(cx))
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
}

