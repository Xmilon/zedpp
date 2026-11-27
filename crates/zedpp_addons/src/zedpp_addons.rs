//! Zed++ add-ons: native features compiled into the editor. Each module has an `init` that hooks
//! into the workspace (panels, status-bar items, title-bar items, actions). To add one: create
//! `src/<name>.rs` with `pub fn init(cx: &mut App)`, then add `mod <name>;` and `<name>::init(cx);`.

use gpui::App;
use workspace::Workspace;

mod contributions;
mod database;
mod db_engine;
mod html;
mod markdown;
mod preview;
mod run_widget;
mod sql;

pub fn init(cx: &mut App) {
    preview::init(cx);
    database::init(cx);
    markdown::init(cx);
    run_widget::init(cx);
    contributions::init(cx);
}

/// Lowercase extension of the file an editor shows, e.g. `"sql"`.
pub(crate) fn editor_extension(editor: &editor::Editor, cx: &App) -> Option<String> {
    let buffer = editor.buffer().read(cx).as_singleton()?;
    let file = buffer.read(cx).file()?;
    std::path::Path::new(file.file_name(cx))
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
}

/// Extension of the active editor's file in this workspace.
pub(crate) fn active_extension(workspace: &Workspace, cx: &App) -> Option<String> {
    let editor = workspace.active_item_as::<editor::Editor>(cx)?;
    editor_extension(editor.read(cx), cx)
}
