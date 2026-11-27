//! HTML preview rendered by a real browser engine: headless Chromium screenshots the page
//! (CSS, fonts, images and JS that runs on load) and the panel shows the picture, refreshed as
//! you type. It is a picture, so it is not clickable; "Open in browser" gives the live page.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use editor::{Editor, EditorEvent};
use gpui::{Entity, Subscription, Task, WeakEntity, canvas, img, px};
use ui::prelude::*;

/// Logical height of the rendered page; taller pages are cut off here.
// shortcut: fixed height, not the page's real height; raise it if long pages get cut
const PAGE_HEIGHT: f32 = 2400.;
const RENDER_TIMEOUT: Duration = Duration::from_secs(15);
static RENDER_ID: AtomicUsize = AtomicUsize::new(0);

pub struct HtmlPreview {
    editor: Option<WeakEntity<Editor>>,
    image: Option<(PathBuf, f32)>,
    status: Option<String>,
    /// Width the panel had at the last paint, and the screen scale; set while painting.
    width: Rc<Cell<f32>>,
    scale: Rc<Cell<f32>>,
    _render: Task<()>,
    _editor_subscription: Option<Subscription>,
}

impl HtmlPreview {
    pub fn new() -> Self {
        Self {
            editor: None,
            image: None,
            status: None,
            width: Rc::new(Cell::new(0.)),
            scale: Rc::new(Cell::new(1.)),
            _render: Task::ready(()),
            _editor_subscription: None,
        }
    }

    pub fn editor_id(&self) -> Option<gpui::EntityId> {
        self.editor.as_ref().map(|editor| editor.entity_id())
    }

    pub fn set_editor(&mut self, editor: Entity<Editor>, cx: &mut Context<Self>) {
        self._editor_subscription = Some(cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited | EditorEvent::Saved) {
                this.schedule_render(Duration::from_millis(400), cx);
            }
        }));
        self.editor = Some(editor.downgrade());
        self.schedule_render(Duration::ZERO, cx);
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.schedule_render(Duration::ZERO, cx);
    }

    fn schedule_render(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.as_ref().and_then(|editor| editor.upgrade()) else { return };
        let buffer = editor.read(cx).buffer().read(cx);
        let html = buffer.snapshot(cx).text();
        let base_dir = buffer
            .as_singleton()
            .and_then(|buffer| buffer.read(cx).file()?.as_local().map(|file| file.abs_path(cx)))
            .and_then(|path| path.parent().map(Path::to_path_buf));
        let width = self.width.get().max(320.);
        let scale = self.scale.get();
        self._render = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let result = cx
                .background_spawn(async move { render_html(&html, base_dir.as_deref(), width, scale) })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(path) => {
                        if let Some((old, _)) = this.image.replace((path, width)) {
                            std::fs::remove_file(old).ok();
                        }
                        this.status = None;
                    }
                    Err(error) => this.status = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .ok();
        });
    }
}

impl Render for HtmlPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (width, scale) = (self.width.clone(), self.scale.clone());
        let this = cx.weak_entity();
        // Measure the panel; re-render the page when its width changes noticeably.
        let measure = canvas(
            move |bounds, window, cx| {
                scale.set(window.scale_factor());
                let new_width = f32::from(bounds.size.width);
                if (new_width - width.get()).abs() > 40. {
                    width.set(new_width);
                    cx.defer(move |cx| {
                        this.update(cx, |this, cx| this.schedule_render(Duration::from_millis(150), cx))
                            .ok();
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        let content = match (&self.image, &self.status) {
            (_, Some(status)) => div()
                .p_4()
                .child(Label::new(status.clone()).color(Color::Error))
                .into_any_element(),
            (Some((path, rendered_width)), None) => img(path.clone())
                .w(px(*rendered_width))
                .h(px(PAGE_HEIGHT))
                .into_any_element(),
            (None, None) => div()
                .p_4()
                .child(Label::new("Rendering…").color(Color::Muted))
                .into_any_element(),
        };
        div()
            .id("zedpp-html-preview")
            .relative()
            .size_full()
            .overflow_y_scroll()
            .child(measure)
            .child(content)
    }
}

fn find_browser() -> Option<PathBuf> {
    // Brave's headless mode hangs on some setups, so it is the last resort.
    let path = std::env::var_os("PATH")?;
    ["chromium", "google-chrome-stable", "google-chrome", "brave"]
        .iter()
        .find_map(|name| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|candidate| candidate.is_file())
        })
}

fn file_url(path: &Path) -> String {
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

/// Adds `<base href>` so relative links (CSS, images, scripts) resolve next to the real file,
/// even though the page is rendered from a temporary copy of the unsaved buffer.
fn with_base(html: &str, base_dir: Option<&Path>) -> String {
    let Some(dir) = base_dir else { return html.to_string() };
    let base = format!("<base href=\"{}/\">", file_url(dir));
    let lower = html.to_ascii_lowercase();
    match lower.find("<head").and_then(|start| lower[start..].find('>').map(|end| start + end + 1)) {
        Some(insert_at) => format!("{}{base}{}", &html[..insert_at], &html[insert_at..]),
        None => format!("{base}{html}"),
    }
}

fn render_html(html: &str, base_dir: Option<&Path>, width: f32, scale: f32) -> anyhow::Result<PathBuf> {
    let browser = find_browser()
        .context("HTML preview needs Chromium. Install it with: sudo pacman -S chromium")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = runtime.join("zedpp-html-preview");
    std::fs::create_dir_all(&dir)?;
    let id = format!("{}-{}", std::process::id(), RENDER_ID.fetch_add(1, Ordering::Relaxed));
    let page = dir.join(format!("page-{id}.html"));
    let shot = dir.join(format!("shot-{id}.png"));
    std::fs::write(&page, with_base(html, base_dir))?;
    let mut child = Command::new(&browser)
        .args([
            "--headless",
            "--disable-gpu",
            "--hide-scrollbars",
            "--no-first-run",
            "--no-default-browser-check",
        ])
        // One profile per Zed++ process, so it never touches your real browser profile.
        .arg(format!("--user-data-dir={}", dir.join(format!("profile-{}", std::process::id())).display()))
        .arg(format!("--window-size={},{}", width.round() as u32, PAGE_HEIGHT as u32))
        .arg(format!("--force-device-scale-factor={scale}"))
        .arg(format!("--screenshot={}", shot.display()))
        .arg(file_url(&page))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("could not start {}", browser.display()))?;
    let deadline = Instant::now() + RENDER_TIMEOUT;
    while child.try_wait()?.is_none() {
        if Instant::now() > deadline {
            child.kill().ok();
            child.wait().ok();
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    std::fs::remove_file(&page).ok();
    anyhow::ensure!(shot.is_file(), "{} did not produce a picture of the page", browser.display());
    Ok(shot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_tag_goes_inside_head() {
        let dir = Path::new("/home/me/my site");
        assert_eq!(
            with_base("<html><HEAD lang=x><title>t</title></head></html>", Some(dir)),
            "<html><HEAD lang=x><base href=\"file:///home/me/my%20site/\"><title>t</title></head></html>"
        );
        assert_eq!(with_base("<h1>x</h1>", Some(dir)), "<base href=\"file:///home/me/my%20site/\"><h1>x</h1>");
        assert_eq!(with_base("<h1>x</h1>", None), "<h1>x</h1>");
    }

    #[test]
    fn renders_a_page_with_its_relative_css() {
        if find_browser().is_none() {
            eprintln!("no Chromium-family browser installed; skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("zedpp-html-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A full-page red background from a relative stylesheet proves the <base> trick works.
        std::fs::write(dir.join("style.css"), "html, body { background: rgb(255, 0, 0); }").unwrap();
        let shot = render_html(
            "<html><head><link rel=stylesheet href=style.css></head><body></body></html>",
            Some(&dir),
            400.,
            1.,
        )
        .unwrap();
        let png = std::fs::read(&shot).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        let image = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(image.width(), 400);
        assert_eq!(image.get_pixel(200, 200).0, [255, 0, 0]);
        std::fs::remove_file(shot).ok();
        std::fs::remove_dir_all(&dir).ok();
    }
}
