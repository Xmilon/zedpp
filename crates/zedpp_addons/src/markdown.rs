//! Markdown preview as a dock panel: follows whichever Markdown file you are editing.
//! Reuses Zed's own preview view, so rendering (tables, mermaid, images) matches the built-in one.
//! HTML pages need a real browser engine, so they use the status-bar live preview instead.

use editor::Editor;
use gpui::{Action, App, Entity, EventEmitter, FocusHandle, Focusable, Subscription, actions, px};
use markdown_preview::markdown_preview_view::{MarkdownPreviewMode, MarkdownPreviewView};
use ui::prelude::*;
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

pub struct MarkdownPanel {
    preview: Option<Entity<MarkdownPreviewView>>,
    focus_handle: FocusHandle,
    position: DockPosition,
    zoomed: bool,
    active_is_html: bool,
    _workspace_subscription: Subscription,
}

impl MarkdownPanel {
    fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            preview: None,
            focus_handle: cx.focus_handle(),
            position: DockPosition::Right,
            zoomed: false,
            active_is_html: false,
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
        let is_html = matches!(
            crate::active_extension(workspace.read(cx), cx).as_deref(),
            Some("html" | "htm")
        );
        if is_html != self.active_is_html {
            self.active_is_html = is_html;
            cx.notify();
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
        if self.active_is_html {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .p_4()
                .child(
                    Label::new("HTML needs a real browser engine, so it previews in its own window.")
                        .color(Color::Muted),
                )
                .child(
                    Button::new("zedpp-markdown-open-live-preview", "Open live preview")
                        .start_icon(Icon::new(IconName::Eye).size(IconSize::Small))
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(crate::preview::Toggle), cx)
                        }),
                )
                .into_any_element();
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
        Some("Markdown Preview")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        51
    }

    fn is_zoomed(&self, _: &Window, _: &App) -> bool {
        self.zoomed
    }

    fn set_zoomed(&mut self, zoomed: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.zoomed = zoomed;
        cx.notify();
    }
}
