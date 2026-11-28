//! Window Builder: a visual editor for GPUI views, shipped as a Zed++ plugin.

pub mod codegen;
pub mod model;
pub mod parse;
mod preview;
pub mod style;
mod view;

#[cfg(test)]
mod tests;

use editor::{Editor, MultiBufferOffset};
use gpui::{KeyBinding, actions};
use ui::prelude::*;
use workspace::{Toast, Workspace, notifications::NotificationId};
use zedpp_plugin_api::{API_VERSION, Manifest, Plugin, PluginApp};

use view::BuilderView;

actions!(
    window_builder,
    [
        /// Opens the GPUI view under the cursor in the Window Builder.
        Open,
        Apply,
        Undo,
        Redo,
        DeleteNode,
        Duplicate,
        SelectNext,
        SelectPrevious,
        MoveUp,
        MoveDown,
    ]
);

struct WindowBuilder;

pub static PLUGIN: &dyn Plugin = &WindowBuilder;

impl Plugin for WindowBuilder {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: "window_builder",
            name: "Window Builder",
            version: env!("CARGO_PKG_VERSION"),
            description: "Visual editor for GPUI views: edit the element tree, write it back to the code.",
            api_version: API_VERSION,
        }
    }

    fn build(&self, app: &mut PluginApp) {
        let context = Some("WindowBuilderCanvas");
        app.cx().bind_keys([
            KeyBinding::new("ctrl-enter", Apply, None),
            KeyBinding::new("ctrl-z", Undo, context),
            KeyBinding::new("ctrl-shift-z", Redo, context),
            KeyBinding::new("ctrl-y", Redo, context),
            KeyBinding::new("delete", DeleteNode, context),
            KeyBinding::new("ctrl-d", Duplicate, context),
            KeyBinding::new("down", SelectNext, context),
            KeyBinding::new("up", SelectPrevious, context),
            KeyBinding::new("alt-up", MoveUp, context),
            KeyBinding::new("alt-down", MoveDown, context),
        ]);
        app.on_workspace(|workspace, _, _| {
            workspace.register_action(|workspace, _: &Open, window, cx| open(workspace, window, cx));
        });
        app.context_menu(|editor, cx| {
            let is_rust = editor
                .buffer()
                .read(cx)
                .as_singleton()
                .and_then(|buffer| buffer.read(cx).file().map(|file| file.path().extension() == Some("rs")))
                .unwrap_or(false);
            if is_rust { vec![("Open in Window Builder".into(), Box::new(Open) as Box<dyn gpui::Action>)] } else { Vec::new() }
        });
    }
}

fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if let Err(message) = try_open(workspace, window, cx) {
        struct NoView;
        workspace.show_toast(Toast::new(NotificationId::unique::<NoView>(), message), cx);
    }
}

fn try_open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) -> Result<(), String> {
    let editor = workspace.active_item_as::<Editor>(cx).ok_or("Open a Rust file with a GPUI view first.")?;
    let (buffer, cursor) = editor.update(cx, |editor, cx| {
        let cursor = editor.selections.newest::<MultiBufferOffset>(&editor.display_snapshot(cx)).head().0;
        (editor.buffer().read(cx).as_singleton(), cursor)
    });
    let buffer = buffer.ok_or("The Window Builder works on a single file, not a multi-file view.")?;
    if parse::find(&buffer.read(cx).text()).is_empty() {
        return Err("No GPUI view here: the builder edits functions named render* or returning an element.".into());
    }
    let path = buffer.read(cx).file().map(|file| file.full_path(cx)).unwrap_or_else(|| "untitled.rs".into());
    let weak = cx.weak_entity();
    let view = cx.new(|cx| BuilderView::new(weak, buffer, path, cursor, window, cx).expect("checked above"));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    Ok(())
}
