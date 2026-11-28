//! Sunrise API browser: a dock panel over `<mod>/.sunrise/sdk/surface.json` (hooks, traits, handles, ...)
//! with filter, docs, Insert/Copy; auto-runs `cargo sunrise-mod check` for mods that lack `.sunrise/`.
//! The `InsertHook` action (and a right-click entry in `.rs` files of a Sunrise mod) opens the panel
//! with the filter focused.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use editor::{ContextMenuExtensions, Editor, EditorEvent};
use gpui::{
    Action, App, ClickEvent, ClipboardItem, Entity, EventEmitter, FocusHandle, Focusable,
    SharedString, Subscription, Task, WeakEntity, actions, px, uniform_list,
};
use serde::Deserialize;
use task::{HideStrategy, RevealStrategy, TaskTemplate};
use ui::{Tooltip, prelude::*};
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

use crate::contributions::{FileContext, spawn};

actions!(
    zedpp_sunrise,
    [
        /// Opens or focuses the Sunrise API panel.
        ToggleFocus,
        /// Opens the Sunrise API panel on Hooks with the filter box focused.
        InsertHook
    ]
);

/// Mod folders where the automatic `cargo sunrise-mod check` was already tried this session.
static TRIED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

pub fn init(cx: &mut App) {
    cx.default_global::<ContextMenuExtensions>().0.push(Box::new(|editor, cx| {
        if crate::editor_extension(editor, cx).as_deref() != Some("rs") {
            return Vec::new();
        }
        let path = editor
            .buffer()
            .read(cx)
            .as_singleton()
            .and_then(|buffer| buffer.read(cx).file()?.as_local().map(|file| file.abs_path(cx)));
        match path {
            Some(path) if path.ancestors().skip(1).any(|dir| dir.join("sunrise-mod.toml").exists()) => {
                vec![("Insert Sunrise API item…".into(), Box::new(InsertHook) as Box<dyn Action>)]
            }
            _ => Vec::new(),
        }
    }));
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else { return };
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<SunrisePanel>(window, cx);
        });
        workspace.register_action(|workspace, _: &InsertHook, window, cx| {
            if let Some(panel) = workspace.focus_panel::<SunrisePanel>(window, cx) {
                panel.update(cx, |panel, cx| panel.select_category(Category::Hooks, cx));
            }
        });
        let workspace_entity = cx.entity();
        let panel = cx.new(|cx| SunrisePanel::new(workspace_entity, window, cx));
        workspace.add_panel(panel, window, cx);
    })
    .detach();
}

// ---- data: parsing and filtering (plain functions, unit tested) ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Category {
    Hooks,
    Traits,
    Handles,
    Functions,
    Macros,
    Types,
    Parts,
    Capabilities,
}

impl Category {
    const ALL: [Category; 8] = [
        Category::Hooks,
        Category::Traits,
        Category::Handles,
        Category::Functions,
        Category::Macros,
        Category::Types,
        Category::Parts,
        Category::Capabilities,
    ];

    fn key(self) -> &'static str {
        match self {
            Category::Hooks => "hooks",
            Category::Traits => "traits",
            Category::Handles => "handles",
            Category::Functions => "functions",
            Category::Macros => "macros",
            Category::Types => "types",
            Category::Parts => "parts",
            Category::Capabilities => "capabilities",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Category::Hooks => "Hooks",
            Category::Traits => "Traits",
            Category::Handles => "Handles",
            Category::Functions => "Functions",
            Category::Macros => "Macros",
            Category::Types => "Types",
            Category::Parts => "Parts",
            Category::Capabilities => "Capabilities",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Entry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub doc: String,
    #[serde(default)]
    pub signature: Option<String>,
}

impl Entry {
    /// The id without its kind prefix (`hook:add_attribute_tooltips` -> `add_attribute_tooltips`).
    pub fn name(&self) -> &str {
        self.id.split_once(':').map_or(&self.id, |(_, name)| name)
    }
}

#[derive(Debug, Default)]
pub struct Surface {
    categories: Vec<(Category, Vec<Entry>)>,
}

impl Surface {
    pub fn entries(&self, category: Category) -> &[Entry] {
        self.categories
            .iter()
            .find(|(candidate, _)| *candidate == category)
            .map_or(&[], |(_, entries)| entries)
    }
}

/// Lenient: a missing or malformed category is empty, a malformed entry is skipped, unknown keys
/// and fields are ignored, so newer schema versions still load.
pub fn parse_surface(text: &str) -> anyhow::Result<Surface> {
    let root: serde_json::Value = serde_json::from_str(text)?;
    anyhow::ensure!(root.is_object(), "surface.json is not a JSON object");
    let categories = Category::ALL
        .iter()
        .map(|&category| {
            let entries = root
                .get(category.key())
                .and_then(|value| value.as_array())
                .map(|items| {
                    items.iter().filter_map(|item| serde_json::from_value::<Entry>(item.clone()).ok()).collect()
                })
                .unwrap_or_default();
            (category, entries)
        })
        .collect();
    Ok(Surface { categories })
}

/// Indices of entries whose id or doc contains `query` (case-insensitive); all when it is blank.
pub fn filter_entries(entries: &[Entry], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            query.is_empty()
                || entry.id.to_lowercase().contains(&query)
                || entry.doc.to_lowercase().contains(&query)
        })
        .map(|(ix, _)| ix)
        .collect()
}

fn surface_path(mod_dir: &Path) -> PathBuf {
    mod_dir.join(".sunrise/sdk/surface.json")
}

fn check_template(dir: &Path, quiet: bool) -> TaskTemplate {
    let mut template = TaskTemplate {
        label: "cargo sunrise-mod check".into(),
        command: "cargo".into(),
        args: vec!["sunrise-mod".into(), "check".into()],
        cwd: Some(dir.to_string_lossy().into_owned()),
        ..TaskTemplate::default()
    };
    if quiet {
        template.reveal = RevealStrategy::Never;
        template.hide = HideStrategy::OnSuccess;
    }
    template
}

// ---- panel ----

enum State {
    NoMod,
    Loading,
    /// No surface.json; the bool says whether a `sunrise-mod.toml` exists (so `check` can make it).
    Missing(bool),
    Error(String),
    Loaded(Surface),
}

pub struct SunrisePanel {
    workspace: WeakEntity<Workspace>,
    mod_dir: Option<PathBuf>,
    state: State,
    category: Category,
    selected: Option<usize>,
    visible: Vec<usize>,
    filter: Entity<Editor>,
    position: DockPosition,
    zoomed: bool,
    _load_task: Task<()>,
    _poll_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl SunrisePanel {
    fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Filter Sunrise API (id or docs)", window, cx);
            editor
        });
        let filter_subscription = cx.subscribe(&filter, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.refilter(cx);
            }
        });
        Self {
            workspace: workspace.downgrade(),
            mod_dir: None,
            state: State::NoMod,
            category: Category::Hooks,
            selected: None,
            visible: Vec::new(),
            filter,
            position: DockPosition::Right,
            zoomed: false,
            _load_task: Task::ready(()),
            _poll_task: Task::ready(()),
            _subscriptions: vec![
                filter_subscription,
                cx.observe_in(&workspace, window, Self::follow_active_file),
            ],
        }
    }

    /// Runs after the workspace changed (never inside its own update), so reading it is safe.
    fn follow_active_file(&mut self, workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) {
        let file = FileContext::from_workspace(workspace.read(cx), cx);
        let dir = file.find_up("sunrise-mod.toml").or(file.root);
        if let Some(dir) = &dir
            && dir.join("sunrise-mod.toml").exists()
            && !dir.join(".sunrise").exists()
            && TRIED.lock().unwrap().insert(dir.clone())
        {
            let template = check_template(dir, true);
            workspace.update(cx, |workspace, cx| spawn(workspace, template, window, cx));
        }
        if dir != self.mod_dir {
            self.mod_dir = dir;
            self.load(cx);
        }
    }

    fn select_category(&mut self, category: Category, cx: &mut Context<Self>) {
        self.category = category;
        self.refilter(cx);
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).text(cx);
        self.visible = match &self.state {
            State::Loaded(surface) => filter_entries(surface.entries(self.category), &query),
            _ => Vec::new(),
        };
        self.selected = None;
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self._poll_task = Task::ready(());
        let Some(dir) = self.mod_dir.clone() else {
            self.state = State::NoMod;
            self.refilter(cx);
            return;
        };
        self.state = State::Loading;
        self.refilter(cx);
        let path = surface_path(&dir);
        self._load_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    match std::fs::read_to_string(&path) {
                        Ok(text) => Some(parse_surface(&text).map_err(|error| error.to_string())),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                        Err(error) => Some(Err(error.to_string())),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Some(Ok(surface)) => this.state = State::Loaded(surface),
                    Some(Err(error)) => this.state = State::Error(error),
                    None => {
                        let has_toml = this.mod_dir.as_ref().is_some_and(|dir| dir.join("sunrise-mod.toml").exists());
                        this.state = State::Missing(has_toml);
                        if has_toml {
                            this.poll_for_surface(cx);
                        }
                    }
                }
                this.refilter(cx);
            })
            .ok();
        });
    }

    /// Reloads once surface.json shows up (a `check` is running); gives up after 2 minutes.
    fn poll_for_surface(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.mod_dir.as_deref().map(surface_path) else { return };
        self._poll_task = cx.spawn(async move |this, cx| {
            for _ in 0..120 {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if path.exists() {
                    this.update(cx, |this, cx| this.load(cx)).ok();
                    return;
                }
            }
        });
    }

    fn run_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(dir), Some(workspace)) = (self.mod_dir.clone(), self.workspace.upgrade()) else { return };
        let template = check_template(&dir, false);
        workspace.update(cx, |workspace, cx| spawn(workspace, template, window, cx));
        self.poll_for_surface(cx);
    }

    fn entry(&self, ix: usize) -> Option<&Entry> {
        match &self.state {
            State::Loaded(surface) => surface.entries(self.category).get(ix),
            _ => None,
        }
    }

    fn insert(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.entry(ix).map(|entry| entry.name().to_string()) else { return };
        // A click handler, not a workspace callback, so reading the workspace here is safe.
        let editor = self.workspace.upgrade().and_then(|workspace| workspace.read(cx).active_item_as::<Editor>(cx));
        if let Some(editor) = editor {
            editor.update(cx, |editor, cx| editor.insert(&text, window, cx));
        }
    }

    fn copy(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.entry(ix) {
            cx.write_to_clipboard(ClipboardItem::new_string(entry.name().to_string()));
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .p_1()
            .gap_1()
            .child(div().flex_1().child(self.filter.clone()))
            .child(
                IconButton::new("zedpp-sr-refresh", IconName::RotateCw)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Reload surface.json"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load(cx))),
            )
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let State::Loaded(surface) = &self.state else { return div().into_any_element() };
        h_flex()
            .flex_wrap()
            .px_1()
            .gap_0p5()
            .children(Category::ALL.into_iter().enumerate().map(|(ix, category)| {
                Button::new(("zedpp-sr-cat", ix), format!("{} {}", category.label(), surface.entries(category).len()))
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::Small)
                    .toggle_state(category == self.category)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select_category(category, cx)))
            }))
            .into_any_element()
    }

    fn render_row(&self, position: usize, cx: &mut Context<Self>) -> AnyElement {
        let ix = self.visible[position];
        let selected = self.selected == Some(ix);
        let colors = cx.theme().colors();
        let name = self.entry(ix).map(|entry| entry.id.clone()).unwrap_or_default();
        h_flex()
            .id(("zedpp-sr-row", ix))
            .px_1()
            .gap_1()
            .justify_between()
            .rounded_sm()
            .cursor_pointer()
            .when(selected, |row| row.bg(colors.element_selected))
            .hover(|row| row.bg(colors.element_hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.selected = Some(ix);
                cx.notify();
            }))
            .child(Label::new(name).size(LabelSize::Small).truncate())
            .child(
                h_flex()
                    .flex_none()
                    .child(
                        IconButton::new(("zedpp-sr-insert", ix), IconName::Plus)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Insert at cursor"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.insert(ix, window, cx))),
                    )
                    .child(
                        IconButton::new(("zedpp-sr-copy", ix), IconName::Copy)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Copy"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.copy(ix, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(ix) = self.selected else { return div().into_any_element() };
        let Some(entry) = self.entry(ix) else { return div().into_any_element() };
        // shortcut: docs shown as plain wrapped text (the `markdown` crate is not in this crate's deps), add `markdown` to Cargo.toml and render with it.
        let doc: SharedString = entry.doc.clone().into();
        let signature = entry.signature.clone();
        v_flex()
            .id("zedpp-sr-detail")
            .h(px(220.))
            .flex_none()
            .p_2()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .overflow_y_scroll()
            .child(
                h_flex()
                    .gap_1()
                    .child(Label::new(entry.id.clone()))
                    .child(
                        Button::new("zedpp-sr-detail-insert", "Insert")
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.insert(ix, window, cx))),
                    )
                    .child(
                        Button::new("zedpp-sr-detail-copy", "Copy")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.copy(ix, cx))),
                    ),
            )
            .children(signature.map(|signature| Label::new(signature).size(LabelSize::Small).color(Color::Accent)))
            .child(div().text_sm().child(doc))
            .into_any_element()
    }

    fn message(text: &str) -> AnyElement {
        div().p_4().child(Label::new(text.to_string()).color(Color::Muted)).into_any_element()
    }
}

impl Render for SunrisePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.state {
            State::NoMod => Self::message("Open a Sunrise mod folder."),
            State::Loading => Self::message("Loading…"),
            State::Error(error) => Self::message(&format!("Could not read surface.json: {error}")),
            State::Missing(false) => Self::message("No sunrise-mod.toml and no API data here."),
            State::Missing(true) => v_flex()
                .p_4()
                .gap_2()
                .child(Label::new("API data not generated yet").color(Color::Muted))
                .child(
                    Button::new("zedpp-sr-run-check", "Run cargo sunrise-mod check")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.run_check(window, cx))),
                )
                .into_any_element(),
            State::Loaded(_) if self.visible.is_empty() => Self::message("No matches."),
            State::Loaded(_) => div()
                .flex_1()
                .min_h_0()
                .child(
                    uniform_list(
                        "zedpp-sr-list",
                        self.visible.len(),
                        cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                            range.map(|position| this.render_row(position, cx)).collect::<Vec<_>>()
                        }),
                    )
                    .size_full(),
                )
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .child(self.render_header(cx))
            .child(self.render_tabs(cx))
            .child(body)
            .child(self.render_detail(cx))
    }
}

impl Focusable for SunrisePanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl EventEmitter<PanelEvent> for SunrisePanel {}

impl Panel for SunrisePanel {
    fn persistent_name() -> &'static str {
        "ZedppSunrisePanel"
    }

    fn panel_key() -> &'static str {
        "ZedppSunrisePanel"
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
        px(420.)
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Book)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Sunrise API")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        53
    }

    fn is_zoomed(&self, _: &Window, _: &App) -> bool {
        self.zoomed
    }

    fn set_zoomed(&mut self, zoomed: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.zoomed = zoomed;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "schema": 3, "hash": "x", "future_key": [1],
        "hooks": [
            {"id": "hook:add_attribute_tooltips", "hash": "a", "doc": "Lines after the attribute lines", "extra": 1},
            {"id": "hook:on_tick", "doc": "Runs every TICK"},
            "garbage"
        ],
        "handles": [{"id": "handle:ActiveEffect::new", "doc": "", "signature": "fn new() -> Self"}],
        "types": "not an array"
    }"#;

    #[test]
    fn parses_leniently() {
        let surface = parse_surface(SAMPLE).unwrap();
        assert_eq!(surface.entries(Category::Hooks).len(), 2);
        assert_eq!(surface.entries(Category::Hooks)[0].name(), "add_attribute_tooltips");
        assert_eq!(surface.entries(Category::Handles)[0].name(), "ActiveEffect::new");
        assert_eq!(surface.entries(Category::Handles)[0].signature.as_deref(), Some("fn new() -> Self"));
        assert!(surface.entries(Category::Types).is_empty());
        assert!(surface.entries(Category::Traits).is_empty());
        assert!(parse_surface("[]").is_err());
        assert!(parse_surface("nope").is_err());
    }

    #[test]
    fn filters_id_and_doc_case_insensitively() {
        let surface = parse_surface(SAMPLE).unwrap();
        let hooks = surface.entries(Category::Hooks);
        assert_eq!(filter_entries(hooks, ""), vec![0, 1]);
        assert_eq!(filter_entries(hooks, "  ON_TICK "), vec![1]);
        assert_eq!(filter_entries(hooks, "tick"), vec![1]);
        assert_eq!(filter_entries(hooks, "attribute lines"), vec![0]);
        assert!(filter_entries(hooks, "zzz").is_empty());
    }

    #[test]
    fn loads_real_surface_if_present() {
        let Ok(home) = std::env::var("HOME") else { return };
        for rel in ["Projects/sunrise-ports/trinkets", "Projects/sunrise-libs/curios"] {
            let path = surface_path(&Path::new(&home).join(rel));
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let surface = parse_surface(&text).unwrap();
            assert!(!surface.entries(Category::Hooks).is_empty(), "{path:?}");
            assert!(surface.entries(Category::Hooks).iter().all(|entry| !entry.id.is_empty()));
        }
    }
}
