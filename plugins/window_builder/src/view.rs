//! The Window Builder tab: element tree, live canvas, inspector, palette.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use editor::Editor;
use gpui::{
    Anchor, App, Bounds, DragMoveEvent, Entity, EventEmitter, FocusHandle, Focusable, Hsla, PromptLevel, Subscription, WeakEntity,
    canvas, div, px,
};
use language::{Buffer, BufferEvent};
use theme::ActiveTheme as _;
use ui::{ContextMenu, Disclosure, IconButtonShape, PopoverMenu, Tooltip, prelude::*};
use workspace::{Workspace, item::Item};

use crate::codegen::{display, generate};
use crate::model::{Element, Item as TreeItem, Node, Path, ids, rename_ids, truncate};
use crate::parse::{Found, find, parse_expression};
use crate::preview::{BUTTON_STYLES, COLORS, PreviewContext, render_node};
use crate::style::{CHOICES, COLOR_PROPS, SECTIONS, THEME_COLORS, call_args, set_call, string_literal, theme_color_expr, theme_color_name, to_literal};
use crate::{
    Apply, DeleteNode, Duplicate, MoveDown, MoveUp, Redo, SelectNext, SelectPrevious, Undo,
};

const HISTORY: usize = 200;
/// Common theme colors first in the color menus.
const COMMON_COLORS: &[&str] = &[
    "background", "surface_background", "elevated_surface_background", "panel_background", "editor_background",
    "element_background", "element_hover", "element_selected", "ghost_element_hover", "border", "border_variant",
    "border_focused", "text", "text_muted", "text_accent", "icon", "icon_muted",
];

/// Palette entries: label and the code inserted.
const PALETTE: &[(&str, &str)] = &[
    ("Container", "div()"),
    ("Row", "h_flex().gap_1()"),
    ("Column", "v_flex().gap_1()"),
    ("Label", "Label::new(\"Text\")"),
    ("Headline", "Headline::new(\"Title\")"),
    ("Button", "Button::new(\"button\", \"Button\")"),
    ("Icon button", "IconButton::new(\"icon-button\", IconName::Star)"),
    ("Icon", "Icon::new(IconName::Star)"),
    ("Divider", "Divider::horizontal()"),
    ("Spacer", "div().flex_1()"),
    ("Plain text", "\"Text\""),
];

const FRAMES: &[(&str, f32, f32)] = &[
    ("Panel 360×640", 360., 640.),
    ("Dialog 560×400", 560., 400.),
    ("Window 1024×700", 1024., 700.),
    ("Wide 1280×800", 1280., 800.),
];

#[derive(Clone)]
struct DraggedNode {
    path: Path,
    title: String,
}

impl Render for DraggedNode {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_0p5()
            .rounded_sm()
            .bg(cx.theme().colors().elevated_surface_background)
            .border_1()
            .border_color(cx.theme().colors().border)
            .child(Label::new(self.title.clone()).size(LabelSize::Small))
    }
}

struct DraggedFrame;

impl Render for DraggedFrame {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// What the "custom value" box applies to.
#[derive(Clone, PartialEq)]
enum CustomTarget {
    Family(usize, usize),
    Color(&'static str),
    Call,
}

pub struct BuilderView {
    _workspace: WeakEntity<Workspace>,
    buffer: Entity<Buffer>,
    path: PathBuf,
    functions: Vec<Found>,
    current: usize,
    root: Node,
    /// The tree as it is in the file; differs from `root` when there are unapplied edits.
    saved: Node,
    history: Vec<(Node, Path)>,
    future: Vec<(Node, Path)>,
    selected: Path,
    frame: (f32, f32),
    frame_bounds: Rc<Cell<Bounds<Pixels>>>,
    live: bool,
    applying: bool,
    file_changed: bool,
    status: Option<(String, bool)>,
    open_sections: Vec<&'static str>,
    text_input: Entity<Editor>,
    custom_input: Entity<Editor>,
    custom_target: Option<CustomTarget>,
    focus_handle: FocusHandle,
    _buffer_subscription: Subscription,
}

impl BuilderView {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        buffer: Entity<Buffer>,
        path: PathBuf,
        cursor: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Self> {
        let text = buffer.read(cx).text();
        let functions = find(&text);
        if functions.is_empty() {
            return None;
        }
        let current = functions
            .iter()
            .position(|found| found.range.start <= cursor && cursor <= found.range.end)
            .or_else(|| functions.iter().rposition(|found| found.range.start <= cursor))
            .unwrap_or(0);
        let root = functions[current].root.clone();
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text(placeholder, window, cx);
                editor
            })
        };
        let subscription = cx.subscribe(&buffer, |this, _, event: &BufferEvent, cx| {
            if matches!(event, BufferEvent::Edited { .. }) && !this.applying {
                this.file_edited(cx);
            }
        });
        Some(Self {
            _workspace: workspace,
            buffer,
            path,
            functions,
            current,
            saved: root.clone(),
            root,
            history: Vec::new(),
            future: Vec::new(),
            selected: Vec::new(),
            frame: (FRAMES[0].1, FRAMES[0].2),
            frame_bounds: Rc::new(Cell::new(Bounds::default())),
            live: false,
            applying: false,
            file_changed: false,
            status: None,
            open_sections: vec!["Element", "Layout", "Spacing", "Size", "Colors"],
            text_input: input("Text", window, cx),
            custom_input: input("Custom value: 12, px(12.), rems(0.5), or any expression", window, cx),
            custom_target: None,
            focus_handle: cx.focus_handle(),
            _buffer_subscription: subscription,
        })
    }

    fn file_name(&self) -> String {
        self.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn dirty(&self) -> bool {
        self.root != self.saved
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some((text.into(), error));
    }

    // ----- selection -----

    pub fn select(&mut self, path: Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.get(&path).is_none() {
            return;
        }
        self.selected = path;
        let text = self.selected_text().unwrap_or_default();
        self.text_input.update(cx, |input, cx| input.set_text(text, window, cx));
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Editable text of the selection: a label's text, a button's caption, a string child.
    fn selected_text(&self) -> Option<String> {
        match self.root.get(&self.selected)? {
            Node::Code(code) => string_literal(code),
            Node::Element(element) => string_literal(element.args.get(text_arg_index(&element.ctor)?)?),
        }
    }

    fn select_step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.root.paths();
        let at = paths.iter().position(|path| *path == self.selected).unwrap_or(0) as isize;
        let next = (at + delta).clamp(0, paths.len() as isize - 1) as usize;
        self.select(paths[next].clone(), window, cx);
    }

    // ----- editing -----

    fn change(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Node, &mut Path) -> bool) {
        let before = (self.root.clone(), self.selected.clone());
        let mut selected = self.selected.clone();
        if !edit(&mut self.root, &mut selected) || self.root == before.0 && selected == before.1 {
            return;
        }
        self.history.push(before);
        if self.history.len() > HISTORY {
            self.history.remove(0);
        }
        self.future.clear();
        self.selected = if self.root.get(&selected).is_some() { selected } else { Vec::new() };
        self.status = None;
        if self.live {
            self.apply(None, cx);
        }
        cx.notify();
    }

    fn edit_selected(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Element)) {
        self.change(cx, |root, selected| match root.element_mut(selected) {
            Some(element) => {
                edit(element);
                true
            }
            None => false,
        });
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((root, selected)) = self.history.pop() {
            self.future.push((std::mem::replace(&mut self.root, root), self.selected.clone()));
            self.select(selected, window, cx);
            if self.live {
                self.apply(None, cx);
            }
        }
    }

    fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((root, selected)) = self.future.pop() {
            self.history.push((std::mem::replace(&mut self.root, root), self.selected.clone()));
            self.select(selected, window, cx);
            if self.live {
                self.apply(None, cx);
            }
        }
    }

    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            self.set_status("The root element cannot be deleted; replace its type instead.", true);
            cx.notify();
            return;
        }
        self.change(cx, |root, selected| {
            let removed = root.remove(selected).is_some();
            selected.pop();
            removed
        });
    }

    fn duplicate_selected(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_empty() {
            return;
        }
        self.change(cx, |root, selected| {
            let Some(mut copy) = root.get(selected).cloned() else { return false };
            let mut taken = Vec::new();
            ids(root, &mut taken);
            rename_ids(&mut copy, &mut taken);
            let (Some(position), Some((_, parent))) = (root.position_in_parent(selected), selected.split_last()) else {
                return false;
            };
            match root.insert_child(parent, position + 1, copy) {
                Some(path) => {
                    *selected = path;
                    true
                }
                None => false,
            }
        });
    }

    fn move_selected(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.change(cx, |root, selected| {
            let (Some(position), Some((_, parent))) = (root.position_in_parent(selected), selected.split_last()) else {
                return false;
            };
            let parent = parent.to_vec();
            let target = position as isize + delta;
            if target < 0 || target as usize >= root.child_count(&parent) {
                return false;
            }
            // `move_node` inserts before the given position, after removing the node.
            let insert_at = if delta > 0 { target as usize + 1 } else { target as usize };
            match root.move_node(selected, &parent, insert_at) {
                Some(path) => {
                    *selected = path;
                    true
                }
                None => false,
            }
        });
    }

    /// Drop `dragged` on `target`: into it when it is a container, else just before it.
    fn drop_node(&mut self, dragged: Path, target: Path, cx: &mut Context<Self>) {
        self.change(cx, |root, selected| {
            let into = root.element(&target).is_some_and(Element::is_container);
            let result = if into {
                let count = root.child_count(&target);
                root.move_node(&dragged, &target, count)
            } else {
                let (Some(position), Some((_, parent))) = (root.position_in_parent(&target), target.split_last()) else {
                    return false;
                };
                root.move_node(&dragged, parent, position)
            };
            match result {
                Some(path) => {
                    *selected = path;
                    true
                }
                None => false,
            }
        });
    }

    fn insert(&mut self, code: &str, cx: &mut Context<Self>) {
        let mut node = parse_expression(code);
        self.change(cx, |root, selected| {
            let mut taken = Vec::new();
            ids(root, &mut taken);
            if taken.iter().any(|id| matches!(&node, Node::Element(element) if element.args.first().and_then(|arg| string_literal(arg)).as_deref() == Some(id.as_str()))) {
                rename_ids(&mut node, &mut taken);
            }
            let into = root.element(selected).is_some_and(Element::is_container) || selected.is_empty();
            let path = if into {
                let count = root.child_count(selected);
                root.insert_child(selected, count, node.clone())
            } else {
                let (Some(position), Some((_, parent))) = (root.position_in_parent(selected), selected.split_last()) else {
                    return false;
                };
                let parent = parent.to_vec();
                root.insert_child(&parent, position + 1, node.clone())
            };
            match path {
                Some(path) => {
                    *selected = path;
                    true
                }
                None => false,
            }
        });
    }

    fn wrap_selected(&mut self, ctor: &str, cx: &mut Context<Self>) {
        let ctor = ctor.to_string();
        self.change(cx, |root, selected| {
            let Some(node) = root.get_mut(selected) else { return false };
            let inner = std::mem::replace(node, Node::Code(String::new()));
            *node = Node::Element(Element::new(&ctor, &[]).with(TreeItem::Child(inner)));
            selected.push(0);
            true
        });
    }

    fn set_text(&mut self, cx: &mut Context<Self>) {
        let text = self.text_input.read(cx).text(cx);
        let literal = to_literal(&text);
        self.change(cx, |root, selected| match root.get_mut(selected) {
            Some(Node::Code(code)) if string_literal(code).is_some() => {
                *code = literal;
                true
            }
            Some(Node::Element(element)) => match text_arg_index(&element.ctor).and_then(|ix| element.args.get_mut(ix)) {
                Some(arg) => {
                    *arg = literal;
                    true
                }
                None => false,
            },
            _ => false,
        });
    }

    fn apply_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.custom_target.clone() else { return };
        let text = self.custom_input.read(cx).text(cx).trim().to_string();
        if text.is_empty() {
            return;
        }
        // A bare number means pixels.
        let value = if text.parse::<f32>().is_ok() { format!("px({}.)", text.trim_end_matches('.')) } else { text.clone() };
        match target {
            CustomTarget::Family(section, family) => {
                let family = &SECTIONS[section].1[family];
                let method = family.arg_method().to_string();
                self.edit_selected(cx, |element| {
                    family.set(element, None);
                    set_call(element, &method, Some(vec![value]));
                });
            }
            CustomTarget::Color(method) => self.edit_selected(cx, |element| set_call(element, method, Some(vec![text]))),
            CustomTarget::Call => {
                // `.name(args)` or `name(args)`: parsed as a call on div() to split name and args.
                let call_text = text.trim_start_matches('.');
                match parse_expression(&format!("div().{call_text}")) {
                    Node::Element(parsed) if !parsed.items.is_empty() => {
                        let items = parsed.items;
                        self.edit_selected(cx, |element| {
                            for item in items {
                                match item {
                                    TreeItem::Call(call) => crate::style::insert_call(element, call),
                                    child => element.items.push(child),
                                }
                            }
                        });
                    }
                    _ => {
                        self.set_status(format!("`{text}` is not a method call"), true);
                        cx.notify();
                        return;
                    }
                }
            }
        }
        self.custom_input.update(cx, |input, cx| input.set_text("", window, cx));
    }

    // ----- file sync -----

    fn file_edited(&mut self, cx: &mut Context<Self>) {
        if self.dirty() {
            self.file_changed = true;
            cx.notify();
            return;
        }
        self.reload(cx);
    }

    /// Reads the file again; keeps the selection when it still exists.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let label = self.functions.get(self.current).map(Found::label);
        let occurrence = self.occurrence();
        self.functions = find(&self.buffer.read(cx).text());
        let current = label.and_then(|label| {
            self.functions.iter().enumerate().filter(|(_, found)| found.label() == label).map(|(ix, _)| ix).nth(occurrence)
        });
        match current {
            Some(current) => {
                self.current = current;
                self.root = self.functions[current].root.clone();
                self.saved = self.root.clone();
                if self.root.get(&self.selected).is_none() {
                    self.selected.clear();
                }
                self.file_changed = false;
            }
            None => self.set_status("This function is no longer in the file; pick another one above.", true),
        }
        cx.notify();
    }

    /// Which of the functions with the same label this is (two `render`s for `Foo` are rare).
    fn occurrence(&self) -> usize {
        let Some(found) = self.functions.get(self.current) else { return 0 };
        let label = found.label();
        self.functions[..self.current].iter().filter(|other| other.label() == label).count()
    }

    fn switch_function(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.dirty() {
            self.set_status("Apply or undo your changes before switching functions.", true);
            cx.notify();
            return;
        }
        if let Some(found) = self.functions.get(ix) {
            self.current = ix;
            self.root = found.root.clone();
            self.saved = self.root.clone();
            self.history.clear();
            self.future.clear();
            self.select(Vec::new(), window, cx);
        }
    }

    /// Writes the tree into the file (through the buffer, so Zed's undo works there too).
    /// With a window, asks before overwriting edits made to the code since it was read.
    fn apply(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if !self.dirty() {
            self.set_status("No changes to apply.", false);
            cx.notify();
            return;
        }
        let text = self.buffer.read(cx).text();
        let label = self.functions[self.current].label();
        let occurrence = self.occurrence();
        let Some(found) = find(&text).into_iter().filter(|found| found.label() == label).nth(occurrence) else {
            self.set_status("This function is no longer in the file. Reload to pick it again.", true);
            cx.notify();
            return;
        };
        if found.original != self.functions[self.current].original {
            match window {
                Some(window) => {
                    let answer = window.prompt(
                        PromptLevel::Warning,
                        "The code changed since the builder read it",
                        Some("Overwrite it with the builder's version, or reload the builder from the file?"),
                        &["Overwrite", "Reload builder", "Cancel"],
                        cx,
                    );
                    cx.spawn(async move |this, cx| {
                        let choice = answer.await.ok();
                        this.update(cx, |this, cx| match choice {
                            Some(0) => {
                                this.functions[this.current].original = found.original.clone();
                                this.apply(None, cx);
                            }
                            Some(1) => this.reload(cx),
                            _ => {}
                        })
                        .ok();
                    })
                    .detach();
                }
                None => {
                    self.live = false;
                    self.set_status("The code changed in the editor; live mode is off. Apply to choose what to keep.", true);
                    cx.notify();
                }
            }
            return;
        }
        let mut code = generate(&self.root, &found.indent);
        // Comments between chain links have no place in the tree: keep them above the code.
        let lost: Vec<&String> = found.comments.iter().filter(|comment| !code.contains(comment.as_str())).collect();
        if !lost.is_empty() {
            let mut kept = String::new();
            for comment in &lost {
                kept.push_str(comment);
                kept.push('\n');
                kept.push_str(&found.indent);
            }
            code = kept + &code;
        }
        self.applying = true;
        let range = found.range.clone();
        self.buffer.update(cx, |buffer, cx| {
            buffer.edit([(range, code)], None, cx);
        });
        self.applying = false;
        self.functions = find(&self.buffer.read(cx).text());
        if let Some(current) = self.functions.iter().enumerate().filter(|(_, found)| found.label() == label).map(|(ix, _)| ix).nth(occurrence) {
            self.current = current;
        }
        self.saved = self.root.clone();
        self.file_changed = false;
        let moved = if lost.is_empty() { String::new() } else { format!(" ({} comment(s) moved above the code)", lost.len()) };
        self.set_status(format!("Applied to {}{moved}. Save the file to keep it (Ctrl+S in its tab).", self.file_name()), false);
        cx.notify();
    }

    // ----- rendering -----

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let labels: Vec<String> = self.functions.iter().map(Found::label).collect();
        let current = labels.get(self.current).cloned().unwrap_or_default();
        let frames_this = this.clone();
        h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                PopoverMenu::new("zedpp-builder-functions")
                    .trigger(
                        Button::new("zedpp-builder-function", format!("{}  ·  {current}", self.file_name()))
                            .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall))
                            .label_size(LabelSize::Small),
                    )
                    .menu(move |window, cx| {
                        let this = this.clone();
                        let labels = labels.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            menu = menu.header("Views in this file");
                            for (ix, label) in labels.iter().enumerate() {
                                let this = this.clone();
                                menu = menu.entry(label.clone(), None, move |window, cx| {
                                    this.update(cx, |this, cx| this.switch_function(ix, window, cx)).ok();
                                });
                            }
                            menu
                        }))
                    })
                    .anchor(Anchor::TopLeft),
            )
            .child(div().flex_1())
            .child(
                IconButton::new("zedpp-builder-undo", IconName::Undo)
                    .icon_size(IconSize::Small)
                    .disabled(self.history.is_empty())
                    .tooltip(Tooltip::text("Undo (Ctrl+Z)"))
                    .on_click(cx.listener(|this, _, window, cx| this.undo(window, cx))),
            )
            .child(
                IconButton::new("zedpp-builder-redo", IconName::RotateCw)
                    .icon_size(IconSize::Small)
                    .disabled(self.future.is_empty())
                    .tooltip(Tooltip::text("Redo (Ctrl+Shift+Z)"))
                    .on_click(cx.listener(|this, _, window, cx| this.redo(window, cx))),
            )
            .child(
                IconButton::new("zedpp-builder-reload", IconName::RotateCcw)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Reload from the file (drops unapplied changes)"))
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(
                PopoverMenu::new("zedpp-builder-frames")
                    .trigger(
                        Button::new("zedpp-builder-frame", format!("{}×{}", self.frame.0 as u32, self.frame.1 as u32))
                            .label_size(LabelSize::Small)
                            .start_icon(Icon::new(IconName::Screen).size(IconSize::XSmall)),
                    )
                    .menu(move |window, cx| {
                        let this = frames_this.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            for (label, width, height) in FRAMES {
                                let this = this.clone();
                                menu = menu.entry(*label, None, move |_, cx| {
                                    this.update(cx, |this, cx| {
                                        this.frame = (*width, *height);
                                        cx.notify();
                                    })
                                    .ok();
                                });
                            }
                            menu
                        }))
                    }),
            )
            .child(
                Button::new("zedpp-builder-live", "Live")
                    .label_size(LabelSize::Small)
                    .toggle_state(self.live)
                    .tooltip(Tooltip::text("Write every change into the file right away"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.live = !this.live;
                        if this.live {
                            this.apply(None, cx);
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("zedpp-builder-apply", if self.dirty() { "Apply to code" } else { "Applied" })
                    .style(ButtonStyle::Filled)
                    .label_size(LabelSize::Small)
                    .disabled(!self.dirty())
                    .tooltip(Tooltip::text("Write the changes into the file (Ctrl+Enter)"))
                    .on_click(cx.listener(|this, _, window, cx| this.apply(Some(window), cx))),
            )
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let (selected_bg, hover_bg, drop_bg) = (colors.element_selected, colors.element_hover, colors.drop_target_background);
        let mut list = v_flex().id("zedpp-builder-tree").size_full().overflow_y_scroll().py_1();
        for path in self.root.paths() {
            let node = self.root.get(&path).expect("paths() returns valid paths");
            let (title, icon) = match node {
                Node::Element(element) => (element.title(), if element.is_container() { IconName::Folder } else { IconName::Hash }),
                Node::Code(code) => (truncate(&display(code), 32), IconName::Code),
            };
            let select = path.clone();
            let drop_target = path.clone();
            let dragged = DraggedNode { path: path.clone(), title: title.clone() };
            list = list.child(
                h_flex()
                    .id(gpui::ElementId::Name(format!("zedpp-builder-row-{path:?}").into()))
                    .gap_1()
                    .pl(px(6. + 14. * path.len() as f32))
                    .pr_1()
                    .rounded_sm()
                    .when(path == self.selected, |row| row.bg(selected_bg))
                    .hover(|row| row.bg(hover_bg))
                    .child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
                    .child(Label::new(title).size(LabelSize::Small).truncate())
                    .on_click(cx.listener(move |this, _, window, cx| this.select(select.clone(), window, cx)))
                    .when(!path.is_empty(), |row| {
                        row.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    })
                    .drag_over::<DraggedNode>(move |row, _, _, _| row.bg(drop_bg))
                    .on_drop(cx.listener(move |this, dragged: &DraggedNode, _, cx| {
                        this.drop_node(dragged.path.clone(), drop_target.clone(), cx);
                    })),
            );
        }
        list
    }

    fn render_palette(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut grid = h_flex().flex_wrap().gap_1().p_1();
        for (label, code) in PALETTE {
            grid = grid.child(
                Button::new(gpui::ElementId::Name(format!("zedpp-builder-add-{label}").into()), *label)
                    .label_size(LabelSize::Small)
                    .style(ButtonStyle::Outlined)
                    .tooltip(Tooltip::text(format!("Insert {code}")))
                    .on_click(cx.listener(move |this, _, _, cx| this.insert(code, cx))),
            );
        }
        v_flex()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(div().px_2().pt_1().child(Label::new("Insert").size(LabelSize::XSmall).color(Color::Muted)))
            .child(grid)
    }

    fn render_canvas(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let context = PreviewContext { selected: &self.selected, accent: cx.theme().colors().text_accent };
        let content = render_node(&self.root, &mut Vec::new(), &context, cx);
        let colors = cx.theme().colors();
        let bounds = self.frame_bounds.clone();
        div()
            .id("zedpp-builder-canvas")
            .size_full()
            .overflow_scroll()
            .p_6()
            .bg(colors.editor_background)
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<DraggedFrame>, _, cx| {
                let origin = this.frame_bounds.get().origin;
                let size = event.event.position - origin;
                this.frame = (f32::from(size.x).max(120.), f32::from(size.y).max(80.));
                cx.notify();
            }))
            .child(
                div()
                    .relative()
                    .w(px(self.frame.0))
                    .h(px(self.frame.1))
                    .flex_none()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .shadow_md()
                    .text_color(colors.text)
                    .child(canvas(move |frame, _, _| bounds.set(frame), |_, _, _, _| {}).absolute().size_full())
                    .child(div().size_full().overflow_hidden().child(content))
                    .child(
                        div()
                            .id("zedpp-builder-frame-handle")
                            .absolute()
                            .bottom_0()
                            .right_0()
                            .size_3()
                            .cursor_nwse_resize()
                            .bg(colors.border_variant)
                            .on_drag(DraggedFrame, |_, _, _, cx| cx.new(|_| DraggedFrame)),
                    ),
            )
    }

    fn section(&self, title: &'static str, cx: &mut Context<Self>, body: impl FnOnce(&Self, &mut Context<Self>) -> Div) -> AnyElement {
        let open = self.open_sections.contains(&title);
        v_flex()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .id(gpui::ElementId::Name(format!("zedpp-builder-section-{title}").into()))
                    .gap_1()
                    .px_2()
                    .py_1()
                    .child(Disclosure::new(gpui::ElementId::Name(format!("zedpp-builder-disclosure-{title}").into()), open))
                    .child(Label::new(title).size(LabelSize::Small).weight(gpui::FontWeight::SEMIBOLD))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(ix) = this.open_sections.iter().position(|section| *section == title) {
                            this.open_sections.remove(ix);
                        } else {
                            this.open_sections.push(title);
                        }
                        cx.notify();
                    })),
            )
            .when(open, |section| section.child(body(self, cx).px_2().pb_2().gap_1()))
            .into_any_element()
    }

    /// One inspector row: label and a dropdown of `options` (`None` entry removes the call).
    fn dropdown_row(
        &self,
        id: String,
        label: &'static str,
        current: Option<String>,
        options: Vec<String>,
        cx: &mut Context<Self>,
        set: impl Fn(&mut Element, Option<&str>) + Clone + 'static,
        custom: Option<CustomTarget>,
    ) -> impl IntoElement {
        let this = cx.weak_entity();
        h_flex()
            .justify_between()
            .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
            .child(
                PopoverMenu::new(gpui::ElementId::Name(id.clone().into()))
                    .trigger(
                        Button::new(gpui::ElementId::Name(format!("{id}-trigger").into()), current.clone().unwrap_or_else(|| "—".into()))
                            .label_size(LabelSize::Small)
                            .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
                    )
                    .menu(move |window, cx| {
                        let this = this.clone();
                        let options = options.clone();
                        let set = set.clone();
                        let custom = custom.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            let clear_this = this.clone();
                            let clear_set = set.clone();
                            menu = menu.entry("— none", None, move |_, cx| {
                                let set = clear_set.clone();
                                clear_this.update(cx, |this, cx| this.edit_selected(cx, |element| set(element, None))).ok();
                            });
                            if let Some(custom) = custom.clone() {
                                let custom_this = this.clone();
                                menu = menu.entry("Custom…", None, move |window, cx| {
                                    let custom = custom.clone();
                                    custom_this
                                        .update(cx, |this, cx| {
                                            this.custom_target = Some(custom);
                                            window.focus(&this.custom_input.focus_handle(cx), cx);
                                            cx.notify();
                                        })
                                        .ok();
                                });
                            }
                            menu = menu.separator();
                            for option in options.iter() {
                                let this = this.clone();
                                let set = set.clone();
                                let value = option.clone();
                                menu = menu.entry(option.clone(), None, move |_, cx| {
                                    let set = set.clone();
                                    let value = value.clone();
                                    this.update(cx, |this, cx| this.edit_selected(cx, |element| set(element, Some(&value)))).ok();
                                });
                            }
                            menu
                        }))
                    }),
            )
    }

    fn render_inspector(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut panel = v_flex().id("zedpp-builder-inspector").size_full().overflow_y_scroll();
        let Some(node) = self.root.get(&self.selected) else {
            return panel.child(div().p_2().child(Label::new("Select an element").color(Color::Muted))).into_any_element();
        };
        let element = match node {
            Node::Code(code) => {
                let is_text = string_literal(code).is_some();
                return panel
                    .child(
                        v_flex()
                            .p_2()
                            .gap_1()
                            .child(Label::new(if is_text { "Text" } else { "Code (edited in the file)" }).size(LabelSize::Small).weight(gpui::FontWeight::SEMIBOLD))
                            .when(is_text, |section| section.child(self.text_row(cx)))
                            .when(!is_text, |section| {
                                section.child(
                                    div()
                                        .p_1()
                                        .rounded_sm()
                                        .bg(cx.theme().colors().editor_background)
                                        .font_family("monospace")
                                        .text_xs()
                                        .child(display(code)),
                                )
                            }),
                    )
                    .child(self.render_node_actions(cx))
                    .into_any_element();
            }
            Node::Element(element) => element.clone(),
        };
        panel = panel.child(self.section("Element", cx, |this, cx| {
            let mut body = v_flex().child(
                Label::new(format!("{}({})", element.ctor, element.args.iter().map(|arg| display(arg)).collect::<Vec<_>>().join(", ")))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
            if matches!(element.ctor.as_str(), "div" | "h_flex" | "v_flex") {
                let mut kinds = h_flex().gap_1();
                for kind in ["div", "h_flex", "v_flex"] {
                    kinds = kinds.child(
                        Button::new(gpui::ElementId::Name(format!("zedpp-builder-kind-{kind}").into()), kind)
                            .label_size(LabelSize::Small)
                            .toggle_state(element.ctor == kind)
                            .on_click(cx.listener(move |this, _, _, cx| this.edit_selected(cx, |element| element.ctor = kind.into()))),
                    );
                }
                body = body.child(kinds);
            }
            if text_arg_index(&element.ctor).is_some() {
                body = body.child(this.text_row(cx));
            }
            if matches!(element.ctor.as_str(), "Label::new" | "Headline::new") {
                body = body
                    .child(this.dropdown_row(
                        "zedpp-builder-label-size".into(),
                        "Size",
                        call_args(&element, "size").and_then(|args| args.first()).map(|arg| display(arg)),
                        ["Default", "Large", "Small", "XSmall"].iter().map(|size| format!("LabelSize::{size}")).collect(),
                        cx,
                        |element, value| set_call(element, "size", value.map(|value| vec![value.to_string()])),
                        None,
                    ))
                    .child(this.dropdown_row(
                        "zedpp-builder-label-color".into(),
                        "Color",
                        call_args(&element, "color").and_then(|args| args.first()).map(|arg| display(arg)),
                        COLORS.iter().map(|color| format!("Color::{color}")).collect(),
                        cx,
                        |element, value| set_call(element, "color", value.map(|value| vec![value.to_string()])),
                        None,
                    ));
            }
            if element.ctor == "Button::new" {
                body = body.child(this.dropdown_row(
                    "zedpp-builder-button-style".into(),
                    "Style",
                    call_args(&element, "style").and_then(|args| args.first()).map(|arg| display(arg)),
                    BUTTON_STYLES.iter().map(|style| format!("ButtonStyle::{style}")).collect(),
                    cx,
                    |element, value| set_call(element, "style", value.map(|value| vec![value.to_string()])),
                    None,
                ));
            }
            body
        }));
        for (section_ix, (title, families)) in SECTIONS.iter().enumerate() {
            let element = element.clone();
            panel = panel.child(self.section(title, cx, move |this, cx| {
                let mut body = v_flex();
                for (family_ix, family) in families.iter().enumerate() {
                    let values: Vec<String> = family.values().into_iter().map(String::from).collect();
                    body = body.child(this.dropdown_row(
                        format!("zedpp-builder-family-{}", family.prefix),
                        family.label,
                        family.current(&element),
                        values,
                        cx,
                        move |element, value| SECTIONS[section_ix].1[family_ix].set(element, value),
                        Some(CustomTarget::Family(section_ix, family_ix)),
                    ));
                }
                body
            }));
        }
        for (section_ix, (title, choices)) in CHOICES.iter().enumerate() {
            let element = element.clone();
            panel = panel.child(self.section(title, cx, move |this, cx| {
                let mut body = v_flex();
                for (choice_ix, choice) in choices.iter().enumerate() {
                    body = body.child(this.dropdown_row(
                        format!("zedpp-builder-choice-{title}-{}", choice.label),
                        choice.label,
                        choice.current(&element),
                        choice.available().into_iter().map(String::from).collect(),
                        cx,
                        move |element, value| CHOICES[section_ix].1[choice_ix].set(element, value),
                        None,
                    ));
                }
                body
            }));
        }
        let colors_element = element.clone();
        panel = panel.child(self.section("Colors", cx, move |this, cx| {
            let mut body = v_flex();
            let mut options: Vec<String> = COMMON_COLORS.iter().map(|field| theme_color_expr(field)).collect();
            options.extend(THEME_COLORS.iter().filter(|field| !COMMON_COLORS.contains(field)).map(|field| theme_color_expr(field)));
            for (label, method) in COLOR_PROPS {
                let current = call_args(&colors_element, method).and_then(|args| args.first()).map(|arg| {
                    let arg = display(arg);
                    theme_color_name(&arg).unwrap_or(arg)
                });
                body = body.child(this.dropdown_row(
                    format!("zedpp-builder-color-{method}"),
                    label,
                    current,
                    options.clone(),
                    cx,
                    move |element, value| set_call(element, method, value.map(|value| vec![value.to_string()])),
                    Some(CustomTarget::Color(method)),
                ));
            }
            body
        }));
        let code_element = element.clone();
        panel = panel.child(self.section("All calls", cx, move |_, cx| {
            let mut body = v_flex();
            for (ix, item) in code_element.items.iter().enumerate() {
                let TreeItem::Call(call) = item else { continue };
                let text = format!(".{}{}({})", call.name, call.turbofish.as_deref().map(|ty| format!("::{ty}")).unwrap_or_default(), call.args.iter().map(|arg| display(arg)).collect::<Vec<_>>().join(", "));
                body = body.child(
                    h_flex()
                        .gap_1()
                        .child(div().flex_1().min_w_0().font_family("monospace").text_xs().overflow_hidden().child(truncate(&text, 60)))
                        .child(
                            IconButton::new(gpui::ElementId::Name(format!("zedpp-builder-remove-call-{ix}").into()), IconName::Close)
                                .icon_size(IconSize::XSmall)
                                .shape(IconButtonShape::Square)
                                .tooltip(Tooltip::text("Remove this call"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.edit_selected(cx, |element| {
                                        if ix < element.items.len() && matches!(element.items[ix], TreeItem::Call(_)) {
                                            element.items.remove(ix);
                                        }
                                    })
                                })),
                        ),
                );
            }
            body.child(
                Button::new("zedpp-builder-add-call", "Add call…")
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text("Any method: .on_click(cx.listener(..)), .id(\"x\"), .tooltip(..)"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.custom_target = Some(CustomTarget::Call);
                        window.focus(&this.custom_input.focus_handle(cx), cx);
                        cx.notify();
                    })),
            )
        }));
        panel.child(self.render_node_actions(cx)).into_any_element()
    }

    fn text_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_1()
            .child(Label::new("Text").size(LabelSize::Small).color(Color::Muted))
            .child(
                div()
                    .flex_1()
                    .px_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.set_text(cx)))
                    .child(self.text_input.clone()),
            )
    }

    fn render_node_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.selected.is_empty();
        h_flex()
            .flex_wrap()
            .gap_1()
            .p_2()
            .child(
                Button::new("zedpp-builder-wrap-row", "Wrap in row")
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| this.wrap_selected("h_flex", cx))),
            )
            .child(
                Button::new("zedpp-builder-wrap-column", "Wrap in column")
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| this.wrap_selected("v_flex", cx))),
            )
            .child(
                Button::new("zedpp-builder-duplicate", "Duplicate")
                    .label_size(LabelSize::Small)
                    .disabled(root)
                    .on_click(cx.listener(|this, _, _, cx| this.duplicate_selected(cx))),
            )
            .child(
                Button::new("zedpp-builder-delete", "Delete")
                    .label_size(LabelSize::Small)
                    .disabled(root)
                    .style(ButtonStyle::Tinted(ui::TintColor::Error))
                    .on_click(cx.listener(|this, _, _, cx| this.delete_selected(cx))),
            )
    }

    fn render_custom_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let target = self.custom_target.as_ref()?;
        let what = match target {
            CustomTarget::Family(section, family) => SECTIONS[*section].1[*family].label.to_string(),
            CustomTarget::Color(method) => format!(".{method}(…)"),
            CustomTarget::Call => "New call".to_string(),
        };
        Some(
            h_flex()
                .gap_1()
                .px_2()
                .py_1()
                .border_t_1()
                .border_color(cx.theme().colors().border)
                .child(Label::new(what).size(LabelSize::Small))
                .child(
                    div()
                        .flex_1()
                        .px_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(cx.theme().colors().border_focused)
                        .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.apply_custom(window, cx)))
                        .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| {
                            this.custom_target = None;
                            cx.notify();
                        }))
                        .child(self.custom_input.clone()),
                )
                .child(
                    IconButton::new("zedpp-builder-custom-close", IconName::Close)
                        .icon_size(IconSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.custom_target = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}

/// Which constructor argument is the visible text.
fn text_arg_index(ctor: &str) -> Option<usize> {
    match ctor {
        "Label::new" | "Headline::new" | "Label" => Some(0),
        "Button::new" | "ToggleButton::new" => Some(1),
        _ => None,
    }
}

impl Render for BuilderView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let border: Hsla = colors.border;
        let status = match (&self.status, self.file_changed) {
            (_, true) => Some(("The file changed in the editor while you have unapplied changes: Apply overwrites, reload drops yours.".to_string(), true)),
            (Some(status), false) => Some(status.clone()),
            (None, false) => None,
        };
        v_flex()
            .size_full()
            .bg(colors.panel_background)
            .child(self.render_toolbar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .w(px(240.))
                            .flex_none()
                            .h_full()
                            .border_r_1()
                            .border_color(border)
                            .key_context("WindowBuilderCanvas")
                            .track_focus(&self.focus_handle)
                            .child(div().flex_1().min_h_0().child(self.render_tree(cx)))
                            .child(self.render_palette(cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .key_context("WindowBuilderCanvas")
                            .child(self.render_canvas(cx)),
                    )
                    .child(
                        div()
                            .w(px(300.))
                            .flex_none()
                            .h_full()
                            .border_l_1()
                            .border_color(border)
                            .child(self.render_inspector(cx)),
                    ),
            )
            .children(self.render_custom_bar(cx))
            .when_some(status, |view, (text, error)| {
                view.child(
                    div()
                        .px_2()
                        .py_0p5()
                        .border_t_1()
                        .border_color(border)
                        .child(Label::new(text).size(LabelSize::Small).color(if error { Color::Error } else { Color::Muted })),
                )
            })
            .on_action(cx.listener(|this, _: &Undo, window, cx| this.undo(window, cx)))
            .on_action(cx.listener(|this, _: &Redo, window, cx| this.redo(window, cx)))
            .on_action(cx.listener(|this, _: &DeleteNode, _, cx| this.delete_selected(cx)))
            .on_action(cx.listener(|this, _: &Duplicate, _, cx| this.duplicate_selected(cx)))
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| this.select_step(1, window, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| this.select_step(-1, window, cx)))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_selected(-1, cx)))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_selected(1, cx)))
            .on_action(cx.listener(|this, _: &Apply, window, cx| this.apply(Some(window), cx)))
    }
}

impl Focusable for BuilderView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<()> for BuilderView {}

impl Item for BuilderView {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        let marker = if self.dirty() { " •" } else { "" };
        format!("Builder: {}{marker}", self.file_name()).into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Blocks))
    }

    fn tab_tooltip_text(&self, _: &App) -> Option<SharedString> {
        Some(format!("Window Builder · {}", self.path.display()).into())
    }
}

