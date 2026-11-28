//! Markdown preview as a dock panel: follows whichever Markdown file you are editing.
//! Reuses Zed's own preview view, so rendering (tables, mermaid, images) matches the built-in one.
//! Any other file shows a small live browser (see `html.rs`): HTML/SVG/images follow the file,
//! other files leave the page as it is, and the address bar takes any URL (e.g. a dev server).

use editor::Editor;
use gpui::{Action, App, Entity, EventEmitter, FocusHandle, Focusable, Subscription, actions, px};
use markdown_preview::markdown_preview_view::{MarkdownPreviewMode, MarkdownPreviewView};
use ui::prelude::*;

use crate::html::{BrowserView, is_web_file};
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

actions!(
    zedpp_markdown,
    [
        /// Opens or focuses the Markdown preview panel.
        ToggleFocus
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else { return };
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<MarkdownPanel>(window, cx);
        });
        let workspace_entity = cx.entity();
        let panel = cx.new(|cx| MarkdownPanel::new(workspace_entity, window, cx));
        workspace.add_panel(panel, window, cx);
    })
    .detach();
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Markdown,
    Latex,
    Browser,
}

pub struct MarkdownPanel {
    preview: Option<Entity<MarkdownPreviewView>>,
    focus_handle: FocusHandle,
    position: DockPosition,
    zoomed: bool,
    mode: Mode,
    browser: Entity<BrowserView>,
    _workspace_subscription: Subscription,
}

impl MarkdownPanel {
    fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            preview: None,
            focus_handle: cx.focus_handle(),
            position: DockPosition::Right,
            zoomed: false,
            mode: Mode::Markdown,
            browser: cx.new(|cx| BrowserView::new(window, cx)),
            _workspace_subscription: cx.observe_in(&workspace, window, Self::adopt_markdown_editor),
        }
    }

    /// The preview view needs an editor to start from; create it the first time a Markdown file
    /// is active. After that it follows the active Markdown editor by itself.
    fn adopt_markdown_editor(
        &mut self,
        workspace: Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = workspace.read(cx).active_item_as::<Editor>(cx) else { return };
        let path = editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .and_then(|buffer| buffer.read(cx).file()?.as_local().map(|file| file.abs_path(cx)));
        let extension = crate::editor_extension(editor.read(cx), cx).unwrap_or_default();
        let mode = match extension.as_str() {
            "md" | "markdown" | "mdx" => Mode::Markdown,
            "tex" | "latex" => Mode::Latex,
            _ if path.is_none() => self.mode,
            _ => Mode::Browser,
        };
        if mode != self.mode {
            self.mode = mode;
            cx.notify();
        }
        if mode == Mode::Browser
            && is_web_file(&extension)
            && let Some(path) = path
            && self.browser.read(cx).followed_editor() != Some(editor.entity_id())
        {
            self.browser.update(cx, |browser, cx| browser.follow(editor.clone(), path, window, cx));
        }
        if self.preview.is_some() {
            return;
        }
        let workspace_ref = workspace.read(cx);
        let Some(editor) = workspace_ref.active_item_as::<Editor>(cx) else { return };
        if !MarkdownPreviewView::is_markdown_file(&editor, cx) {
            return;
        }
        let languages = workspace_ref.project().read(cx).languages().clone();
        self.preview = Some(MarkdownPreviewView::new(
            MarkdownPreviewMode::Follow,
            editor,
            workspace.downgrade(),
            languages,
            window,
            cx,
        ));
        cx.notify();
    }
}

impl Render for MarkdownPanel {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        match self.mode {
            Mode::Browser => return self.browser.clone().into_any_element(),
            Mode::Latex => {
                return div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .child(Label::new("LaTeX preview is not built in yet.").color(Color::Muted))
                    .into_any_element();
            }
            Mode::Markdown => {}
        }
        match &self.preview {
            Some(preview) => div().size_full().child(preview.clone()).into_any_element(),
            None => div().size_full().flex().items_center().justify_center().p_4().child(
                Label::new("Open a Markdown file and its preview shows up here.")
                    .color(Color::Muted),
            ).into_any_element(),
        }
    }
}

impl Focusable for MarkdownPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.mode == Mode::Browser {
            return self.browser.focus_handle(cx);
        }
        match &self.preview {
            Some(preview) => preview.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl EventEmitter<PanelEvent> for MarkdownPanel {}

impl Panel for MarkdownPanel {
    fn persistent_name() -> &'static str {
        "ZedppMarkdownPanel"
    }

    fn panel_key() -> &'static str {
        "ZedppMarkdownPanel"
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        self.position = position;
        cx.notify();
    }

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(480.)
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::FileMarkdown)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Preview (Markdown, browser)")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        51
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        // Chromium only runs while the panel is open.
        self.browser.update(cx, |browser, cx| browser.set_visible(active, cx));
    }

    fn is_zoomed(&self, _: &Window, _: &App) -> bool {
        self.zoomed
    }

    fn set_zoomed(&mut self, zoomed: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.zoomed = zoomed;
        cx.notify();
    }
}
