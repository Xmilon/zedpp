//! The preview panel's mini browser: a live, clickable page from headless Chromium (see
//! `browser.rs`). It follows the file you edit (HTML updates as you type), takes any URL in its
//! address bar (e.g. a dev server on localhost), and shuts Chromium down when the file's tab
//! closes or the panel is hidden.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use editor::{Editor, EditorEvent};
use futures::StreamExt as _;
use gpui::{
    Bounds, Entity, FocusHandle, Focusable, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, RenderImage, ScrollEvent, Subscription, Task, WeakEntity,
    canvas, img, px,
};
use serde_json::json;
use smallvec::SmallVec;
use ui::{Tooltip, prelude::*};

use crate::browser::{BrowserEvent, BrowserHandle, key_fields};

/// Files the browser can show by themselves; other files leave the current page alone.
pub fn is_web_file(extension: &str) -> bool {
    matches!(
        extension,
        "html" | "htm" | "xhtml" | "svg" | "xml" | "json" | "txt" | "png" | "jpg" | "jpeg" | "gif" | "webp"
    )
}

pub fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for ch in path.to_string_lossy().chars() {
        match ch {
            ' ' => url.push_str("%20"),
            '"' => url.push_str("%22"),
            '#' => url.push_str("%23"),
            '%' => url.push_str("%25"),
            '?' => url.push_str("%3F"),
            ch => url.push(ch),
        }
    }
    url
}

/// What the address bar turns into a URL: `localhost:3000` → http, an existing path → file,
/// anything else without a scheme → https.
fn normalize_url(text: &str) -> String {
    let text = text.trim();
    if text.contains("://") || text.starts_with("about:") || text.starts_with("data:") {
        text.to_string()
    } else if text.starts_with("localhost") || text.starts_with("127.0.0.1") || text.starts_with("0.0.0.0") {
        format!("http://{text}")
    } else if text.starts_with('/') || text.starts_with('~') {
        let expanded = match text.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME").map_or(PathBuf::from(text), |home| PathBuf::from(home).join(rest)),
            None => PathBuf::from(text),
        };
        file_url(&expanded)
    } else {
        format!("https://{text}")
    }
}

struct Followed {
    editor: WeakEntity<Editor>,
    path: PathBuf,
    _subscriptions: [Subscription; 2],
}

pub struct BrowserView {
    handle: Option<BrowserHandle>,
    frame: Option<Arc<RenderImage>>,
    /// Page to show; kept while hidden so the page comes back when the panel opens again.
    url: Option<String>,
    followed: Option<Followed>,
    visible: bool,
    status: Option<String>,
    address: Entity<Editor>,
    focus_handle: FocusHandle,
    /// Page area in window coordinates and the screen scale; set while painting.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    scale: Rc<Cell<f32>>,
    size_sent: (u32, u32),
    pending_address: Option<String>,
    _events: Task<()>,
    _edit: Task<()>,
}

impl BrowserView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("URL, localhost:3000, or a file path", window, cx);
            editor
        });
        Self {
            handle: None,
            frame: None,
            url: None,
            followed: None,
            visible: false,
            status: None,
            address,
            focus_handle: cx.focus_handle(),
            bounds: Rc::new(Cell::new(Bounds::default())),
            scale: Rc::new(Cell::new(1.)),
            size_sent: (0, 0),
            pending_address: None,
            _events: Task::ready(()),
            _edit: Task::ready(()),
        }
    }

    pub fn followed_editor(&self) -> Option<gpui::EntityId> {
        self.followed.as_ref().map(|followed| followed.editor.entity_id())
    }

    /// Shows `path` (edited in `editor`). The browser closes when that editor goes away.
    pub fn follow(&mut self, editor: Entity<Editor>, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let edits = cx.subscribe_in(&editor, window, |this, editor, event: &EditorEvent, _, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.live_update(editor.clone(), cx);
            }
        });
        let closed = cx.observe_release(&editor, |this, _, cx| {
            this.followed = None;
            this.url = None;
            this.stop(cx);
        });
        let url = file_url(&path);
        self.followed = Some(Followed { editor: editor.downgrade(), path, _subscriptions: [edits, closed] });
        self.navigate(url, cx);
    }

    /// Opens or hides the browser with the panel; hidden means no Chromium running.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.visible = visible;
        if !visible {
            self.stop(cx);
        } else if let Some(url) = self.url.clone() {
            self.navigate(url, cx);
        }
    }

    fn navigate(&mut self, url: String, cx: &mut Context<Self>) {
        self.url = Some(url.clone());
        if !self.visible {
            return;
        }
        self.ensure_started(cx);
        if let Some(handle) = &self.handle {
            handle.navigate(&url);
        }
        cx.notify();
    }

    fn ensure_started(&mut self, cx: &mut Context<Self>) {
        if self.handle.is_some() {
            return;
        }
        let size = self.bounds.get().size;
        let (width, height) = if size.width > px(50.) {
            (f32::from(size.width) as u32, f32::from(size.height) as u32)
        } else {
            (800, 600)
        };
        let (handle, mut events) = BrowserHandle::start(width, height, self.scale.get());
        self.size_sent = (width, height);
        self.handle = Some(handle);
        self.status = None;
        self._events = cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let keep_going = this
                    .update(cx, |this, cx| {
                        match event {
                            BrowserEvent::Frame { frame, ack } => {
                                let image = Arc::new(RenderImage::new(SmallVec::from_elem(frame, 1)));
                                if let Some(old) = this.frame.replace(image) {
                                    cx.drop_image(old, None);
                                }
                                if let Some(handle) = &this.handle {
                                    handle.ack_frame(ack);
                                }
                            }
                            BrowserEvent::Url(url) => {
                                if !url.starts_with("data:") && !url.starts_with("about:") {
                                    this.url = Some(url.clone());
                                }
                                this.address_text(url, cx);
                            }
                            BrowserEvent::Closed(error) => {
                                this.status = error;
                                this.handle = None;
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        });
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.handle = None;
        self._events = Task::ready(());
        if let Some(old) = self.frame.take() {
            cx.drop_image(old, None);
        }
        cx.notify();
    }

    fn address_text(&mut self, url: String, cx: &mut Context<Self>) {
        // Setting editor text needs the window, which `render` has.
        self.pending_address = Some(url);
        cx.notify();
    }

    /// HTML follows the buffer as you type: the page keeps its file URL (so relative links work)
    /// and its document is rewritten after a short pause.
    fn live_update(&mut self, editor: Entity<Editor>, cx: &mut Context<Self>) {
        let Some(followed) = &self.followed else { return };
        let is_html = matches!(
            followed.path.extension().and_then(|extension| extension.to_str()),
            Some("html" | "htm" | "xhtml")
        );
        if !is_html || self.url.as_deref() != Some(file_url(&followed.path).as_str()) {
            return;
        }
        self._edit = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            this.update(cx, |this, cx| {
                let text = editor.read(cx).buffer().read(cx).snapshot(cx).text();
                if let Some(handle) = &this.handle {
                    handle.write_document(&text);
                }
            })
            .ok();
        });
    }

    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.address.read(cx).text(cx);
        if text.trim().is_empty() {
            return;
        }
        // A typed address stops following the file.
        self.followed = None;
        self.navigate(normalize_url(&text), cx);
        window.focus(&self.focus_handle, cx);
    }

    fn command(&self, method: &str, params: serde_json::Value) {
        if let Some(handle) = &self.handle {
            handle.command(method, params);
        }
    }

    fn local(&self, position: gpui::Point<Pixels>) -> (f32, f32) {
        let origin = self.bounds.get().origin;
        (f32::from(position.x - origin.x), f32::from(position.y - origin.y))
    }

    fn mouse(&self, kind: &str, position: gpui::Point<Pixels>, pressed: bool, clicks: usize, modifiers: Modifiers) {
        let (x, y) = self.local(position);
        self.command(
            "Input.dispatchMouseEvent",
            json!({
                "type": kind, "x": x, "y": y,
                "button": if pressed || kind != "mouseMoved" { "left" } else { "none" },
                "buttons": u8::from(pressed),
                "clickCount": clicks,
                "modifiers": modifier_bits(modifiers),
            }),
        );
    }

    fn key(&self, event: &KeyDownEvent) {
        let keystroke = &event.keystroke;
        let Some((key, code, text)) = key_fields(&keystroke.key, keystroke.key_char.as_deref()) else { return };
        let shortcut = keystroke.modifiers.control || keystroke.modifiers.platform;
        let text = if shortcut { None } else { text };
        let mut down = json!({
            "type": if text.is_some() { "keyDown" } else { "rawKeyDown" },
            "key": key, "windowsVirtualKeyCode": code, "modifiers": modifier_bits(keystroke.modifiers),
        });
        if let Some(text) = text {
            down["text"] = text.into();
        }
        self.command("Input.dispatchKeyEvent", down);
        self.command(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": key, "windowsVirtualKeyCode": code }),
        );
    }
}

fn modifier_bits(modifiers: Modifiers) -> u8 {
    u8::from(modifiers.alt) | u8::from(modifiers.control) << 1 | u8::from(modifiers.platform) << 2 | u8::from(modifiers.shift) << 3
}

impl Focusable for BrowserView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BrowserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(url) = self.pending_address.take() {
            self.address.update(cx, |editor, cx| editor.set_text(url, window, cx));
        }
        let (bounds, scale) = (self.bounds.clone(), self.scale.clone());
        let this = cx.weak_entity();
        let sent = self.size_sent;
        // Measures the page area; tells the browser when the panel is resized.
        let measure = canvas(
            move |new_bounds, window, cx| {
                bounds.set(new_bounds);
                scale.set(window.scale_factor());
                let size = (f32::from(new_bounds.size.width) as u32, f32::from(new_bounds.size.height) as u32);
                if size.0.abs_diff(sent.0) > 2 || size.1.abs_diff(sent.1) > 2 {
                    let factor = window.scale_factor();
                    cx.defer(move |cx| {
                        this.update(cx, |this, _| {
                            this.size_sent = size;
                            if let Some(handle) = &this.handle {
                                handle.resize(size.0, size.1, factor);
                            }
                        })
                        .ok();
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let size = self.bounds.get().size;
        let page = match (&self.frame, &self.status, &self.url) {
            (_, Some(error), _) => Label::new(format!("Browser stopped: {error}")).color(Color::Error).into_any_element(),
            (Some(frame), None, _) => img(frame.clone()).w(size.width).h(size.height).into_any_element(),
            (None, None, Some(_)) => Label::new("Starting the browser…").color(Color::Muted).into_any_element(),
            (None, None, None) => Label::new("Open an HTML file, or type a URL above (for example localhost:3000).")
                .color(Color::Muted)
                .into_any_element(),
        };
        let border = cx.theme().colors().border;
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_1()
                    .py_0p5()
                    .gap_0p5()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        IconButton::new("zedpp-browser-back", IconName::ArrowLeft)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Back"))
                            .on_click(cx.listener(|this, _, _, _| this.command("Runtime.evaluate", json!({ "expression": "history.back()" })))),
                    )
                    .child(
                        IconButton::new("zedpp-browser-forward", IconName::ArrowRight)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Forward"))
                            .on_click(cx.listener(|this, _, _, _| this.command("Runtime.evaluate", json!({ "expression": "history.forward()" })))),
                    )
                    .child(
                        IconButton::new("zedpp-browser-reload", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Reload"))
                            .on_click(cx.listener(|this, _, _, cx| match this.url.clone() {
                                Some(url) if this.handle.is_none() => this.navigate(url, cx),
                                _ => this.command("Page.reload", json!({})),
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .px_1()
                            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.go(window, cx)))
                            .child(self.address.clone()),
                    )
                    .child(
                        IconButton::new("zedpp-browser-external", IconName::ArrowUpRight)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Open in your browser"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(url) = this.url.clone() {
                                    cx.open_url(&url);
                                }
                            })),
                    ),
            )
            .child(
                div()
                    .id("zedpp-browser-page")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .track_focus(&self.focus_handle)
                    .key_context("ZedppBrowser")
                    .child(measure)
                    .child(page)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        this.mouse("mousePressed", event.position, true, event.click_count, event.modifiers);
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|this, event: &MouseUpEvent, _, _| {
                        this.mouse("mouseReleased", event.position, false, event.click_count, event.modifiers);
                    }))
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, _| {
                        let pressed = event.pressed_button == Some(MouseButton::Left);
                        this.mouse("mouseMoved", event.position, pressed, 0, event.modifiers);
                    }))
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, _| {
                        let delta = event.delta.pixel_delta(px(40.));
                        let (x, y) = this.local(event.position);
                        this.command(
                            "Input.dispatchMouseEvent",
                            json!({ "type": "mouseWheel", "x": x, "y": y,
                                    "deltaX": -f32::from(delta.x), "deltaY": -f32::from(delta.y) }),
                        );
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        // Shortcuts stay Zed's (palette, save, panels); plain typing goes to the page.
                        let modifiers = event.keystroke.modifiers;
                        if modifiers.control || modifiers.alt || modifiers.platform {
                            return;
                        }
                        this.key(event);
                        cx.stop_propagation();
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_addresses_into_urls() {
        assert_eq!(normalize_url("localhost:3000"), "http://localhost:3000");
        assert_eq!(normalize_url("https://zed.dev"), "https://zed.dev");
        assert_eq!(normalize_url("zed.dev"), "https://zed.dev");
        assert_eq!(normalize_url("/tmp/my page.html"), "file:///tmp/my%20page.html");
        assert!(is_web_file("svg") && !is_web_file("rs"));
    }
}
