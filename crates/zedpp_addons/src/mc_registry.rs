//! Minecraft registry browser: a dock panel listing what a Java/Kotlin mod registers (items,
//! blocks, ...), found by plain text matching on `src/main/{java,kotlin}`, plus warnings for
//! missing item models / lang entries. Click a row to jump to the registration.
//! Scanning is pure functions (`scan_sources`, `check_assets`); the panel only runs them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use editor::Editor;
use gpui::{
    Action, App, Entity, EventEmitter, FocusHandle, Focusable, Subscription, Task, WeakEntity,
    actions, px,
};
use project::Project;
use ui::{Tooltip, prelude::*};
use workspace::{
    OpenOptions, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

actions!(
    zedpp_mc_registry,
    [
        /// Opens or focuses the Minecraft registry panel.
        ToggleFocus
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else { return };
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<McRegistryPanel>(window, cx);
        });
        let project = workspace.project().clone();
        let workspace_handle = cx.entity().downgrade();
        let panel = cx.new(|cx| McRegistryPanel::new(workspace_handle, project, window, cx));
        workspace.add_panel(panel, window, cx);
    })
    .detach();
}

// ---------------------------------------------------------------------------------------------
// Scanning (pure)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum Kind {
    Items,
    Blocks,
    BlockEntities,
    Entities,
    Sounds,
    CreativeTabs,
    Other,
}

const ALL_KINDS: [Kind; 7] = [
    Kind::Items,
    Kind::Blocks,
    Kind::BlockEntities,
    Kind::Entities,
    Kind::Sounds,
    Kind::CreativeTabs,
    Kind::Other,
];

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Items => "Items",
            Kind::Blocks => "Blocks",
            Kind::BlockEntities => "Block entities",
            Kind::Entities => "Entities",
            Kind::Sounds => "Sounds",
            Kind::CreativeTabs => "Creative tabs",
            Kind::Other => "Other",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub kind: Kind,
    pub name: String,
    pub file: PathBuf,
    /// 1-based.
    pub line: usize,
    pub missing_model: bool,
    pub missing_lang: bool,
}

/// `Registries.ITEM`, `ForgeRegistries.BLOCK_ENTITY_TYPES`, `BuiltInRegistries.SOUND_EVENT`, ...
fn kind_from_registry(arg: &str) -> Kind {
    let token = arg.trim().rsplit('.').next().unwrap_or("").trim().to_uppercase();
    match token.as_str() {
        "ITEM" | "ITEMS" => Kind::Items,
        "BLOCK" | "BLOCKS" => Kind::Blocks,
        "BLOCK_ENTITY_TYPE" | "BLOCK_ENTITY_TYPES" | "BLOCK_ENTITIES" => Kind::BlockEntities,
        "ENTITY_TYPE" | "ENTITY_TYPES" | "ENTITIES" => Kind::Entities,
        "SOUND_EVENT" | "SOUND_EVENTS" => Kind::Sounds,
        "CREATIVE_MODE_TAB" | "CREATIVE_MODE_TABS" | "ITEM_GROUP" => Kind::CreativeTabs,
        _ => Kind::Other,
    }
}

/// Blanks `//` and `/* */` comments (keeps length and newlines, so offsets and lines still match).
fn strip_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let (mut i, mut in_str) = (0, false);
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            if c == b'\\' {
                i += 1;
            } else if c == b'"' {
                in_str = false;
            }
        } else if c == b'"' {
            in_str = true;
        } else if c == b'\'' {
            // char literal such as '"' or '\"'
            if bytes.get(i + 2) == Some(&b'\'') {
                i += 2;
            } else if bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 3) == Some(&b'\'') {
                i += 3;
            }
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
            continue;
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            for _ in 0..2 {
                if i < bytes.len() {
                    out[i] = b' ';
                    i += 1;
                }
            }
            continue;
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Top-level arguments of a call; `open` is the index just after the `(`. Stops after `max`
/// arguments or at the closing paren.
fn first_args(text: &str, open: usize, max: usize) -> Vec<String> {
    let bytes = text.as_bytes();
    let (mut args, mut start, mut depth, mut in_str, mut i) = (Vec::new(), open, 0i32, false, open);
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            if c == b'\\' {
                i += 1;
            } else if c == b'"' {
                in_str = false;
            }
        } else {
            match c {
                b'"' => in_str = true,
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' if depth == 0 => {
                    args.push(text[start..i].trim().to_string());
                    return args;
                }
                b')' | b']' | b'}' => depth -= 1,
                b',' if depth == 0 => {
                    args.push(text[start..i].trim().to_string());
                    start = i + 1;
                    if args.len() == max {
                        return args;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    args
}

fn last_string_literal(expr: &str) -> Option<String> {
    let (mut last, mut cur, mut in_str, mut chars) = (None, String::new(), false, expr.chars());
    while let Some(c) = chars.next() {
        match (in_str, c) {
            (false, '"') => {
                in_str = true;
                cur.clear();
            }
            (true, '\\') => {
                cur.extend(chars.next());
            }
            (true, '"') => {
                in_str = false;
                last = Some(cur.clone());
            }
            (true, c) => cur.push(c),
            _ => {}
        }
    }
    last.filter(|name| !name.is_empty())
}

fn line_of(text: &str, pos: usize) -> usize {
    text.as_bytes()[..pos].iter().filter(|b| **b == b'\n').count() + 1
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The variable assigned right before `prefix` ends (`... ITEMS = `, `val ITEMS: Type = `).
fn variable_before(prefix: &str) -> Option<String> {
    let before_eq = prefix.trim_end().strip_suffix('=')?;
    if before_eq.ends_with(['=', '!', '<', '>']) {
        return None;
    }
    let statement = before_eq.rsplit(['\n', ';', '{', '}']).next()?;
    let statement = statement.split(':').next()?.trim_end();
    let name: String = statement.chars().rev().take_while(|c| is_ident(*c)).collect::<Vec<_>>().into_iter().rev().collect();
    (!name.is_empty()).then_some(name)
}

/// `DeferredRegister.create(Registries.ITEM, MOD_ID)` style declarations: variable -> kind.
/// `text` must already be comment-stripped.
fn declared_registers(text: &str) -> Vec<(String, Kind)> {
    const WORD: &str = "DeferredRegister";
    let (mut out, mut from) = (Vec::new(), 0);
    while let Some(rel) = text[from..].find(WORD) {
        let start = from + rel;
        from = start + WORD.len();
        let mut rest = &text[from..];
        for prefix in [".Items", ".Blocks"] {
            if let Some(stripped) = rest.strip_prefix(prefix) {
                rest = stripped;
                break;
            }
        }
        let Some(rest) = rest.strip_prefix('.') else { continue };
        let end = rest.find(|c: char| !is_ident(c)).unwrap_or(rest.len());
        let method = &rest[..end];
        if !matches!(method, "create" | "createItems" | "createBlocks") {
            continue;
        }
        let mut rest = rest[end..].trim_start();
        if rest.starts_with('<') {
            // shortcut: generics with nested `<>` are cut at the first `>`, fix if a real mod trips it
            let Some(close) = rest.find('>') else { continue };
            rest = rest[close + 1..].trim_start();
        }
        let Some(after_paren) = rest.strip_prefix('(') else { continue };
        let kind = match method {
            "createItems" => Kind::Items,
            "createBlocks" => Kind::Blocks,
            _ => first_args(text, text.len() - after_paren.len(), 1)
                .first()
                .map_or(Kind::Other, |arg| kind_from_registry(arg)),
        };
        if let Some(var) = variable_before(&text[..start]) {
            out.push((var, kind));
        }
    }
    out
}

const REGISTER_METHODS: [&str; 6] = [
    "register",
    "registerItem",
    "registerBlock",
    "registerSimpleItem",
    "registerSimpleBlockItem",
    "registerSimpleBlock",
];

fn string_arg(arg: &str) -> Option<String> {
    let inner = arg.strip_prefix('"')?.strip_suffix('"')?;
    (!inner.is_empty() && !inner.contains('"')).then(|| inner.to_string())
}

/// `ITEMS.register("ruby_sword", ...)` for variables known from `declared_registers`.
fn deferred_entries(path: &Path, text: &str, vars: &HashMap<String, Kind>) -> Vec<Entry> {
    let mut out = Vec::new();
    for (var, kind) in vars {
        let mut from = 0;
        while let Some(rel) = text[from..].find(var.as_str()) {
            let start = from + rel;
            from = start + var.len();
            if text[..start].chars().next_back().is_some_and(is_ident) {
                continue;
            }
            let Some(rest) = text[from..].trim_start().strip_prefix('.') else { continue };
            let rest = rest.trim_start();
            let end = rest.find(|c: char| !is_ident(c)).unwrap_or(rest.len());
            if !REGISTER_METHODS.contains(&&rest[..end]) {
                continue;
            }
            let Some(after_paren) = rest[end..].trim_start().strip_prefix('(') else { continue };
            let Some(name) = first_args(text, text.len() - after_paren.len(), 1)
                .first()
                .and_then(|arg| string_arg(arg))
            else {
                continue;
            };
            out.push(Entry {
                kind: *kind,
                name,
                file: path.to_path_buf(),
                line: line_of(text, start),
                missing_model: false,
                missing_lang: false,
            });
        }
    }
    out
}

/// `Registry.register(Registries.ITEM, Identifier.of(MOD_ID, "ruby"), ...)`.
fn fabric_entries(path: &Path, text: &str) -> Vec<Entry> {
    const CALL: &str = "Registry.register(";
    let (mut out, mut from) = (Vec::new(), 0);
    while let Some(rel) = text[from..].find(CALL) {
        let start = from + rel;
        from = start + CALL.len();
        if text[..start].chars().next_back().is_some_and(is_ident) {
            continue;
        }
        let args = first_args(text, from, 2);
        let [registry, id] = args.as_slice() else { continue };
        let Some(name) = last_string_literal(id) else { continue };
        out.push(Entry {
            kind: kind_from_registry(registry),
            name,
            file: path.to_path_buf(),
            line: line_of(text, start),
            missing_model: false,
            missing_lang: false,
        });
    }
    out
}

/// All registrations in the given (path, contents) pairs. Declarations are collected across all
/// files first, since `ModBlocks.BLOCKS.register(...)` often lives in another file.
pub fn scan_sources(files: &[(PathBuf, String)]) -> Vec<Entry> {
    let cleaned: Vec<(&PathBuf, String)> = files.iter().map(|(p, t)| (p, strip_comments(t))).collect();
    let mut vars = HashMap::new();
    for (_, text) in &cleaned {
        vars.extend(declared_registers(text));
    }
    let mut entries = Vec::new();
    for (path, text) in &cleaned {
        entries.extend(deferred_entries(path, text, &vars));
        entries.extend(fabric_entries(path, text));
    }
    entries.sort_by(|a, b| {
        (a.kind, a.name.to_lowercase(), &a.file, a.line).cmp(&(b.kind, b.name.to_lowercase(), &b.file, b.line))
    });
    entries
}

// ---------------------------------------------------------------------------------------------
// Assets (touches disk)
// ---------------------------------------------------------------------------------------------

/// Mod ids: fabric.mod.json `id`, `modId` in the Forge/NeoForge toml, and `assets/<modid>` folders.
pub fn mod_ids(root: &Path) -> Vec<String> {
    let resources = root.join("src/main/resources");
    let mut ids = Vec::new();
    if let Ok(text) = std::fs::read_to_string(resources.join("fabric.mod.json"))
        && let Ok(value) = serde_json_lenient::from_str::<serde_json::Value>(&text)
        && let Some(id) = value.get("id").and_then(|id| id.as_str())
    {
        ids.push(id.to_string());
    }
    for toml in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        let Ok(text) = std::fs::read_to_string(resources.join(toml)) else { continue };
        for line in text.lines() {
            if let Some(value) = line.trim().strip_prefix("modId").and_then(|r| r.trim_start().strip_prefix('=')) {
                ids.push(value.trim().trim_matches(['"', '\'']).to_string());
            }
        }
    }
    if let Ok(dir) = std::fs::read_dir(resources.join("assets")) {
        for entry in dir.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name != "minecraft" && entry.path().is_dir() {
                ids.push(name);
            }
        }
    }
    ids.retain(|id| !id.is_empty() && !id.contains("${"));
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    ids
}

/// Sets `missing_model` / `missing_lang` on item and block entries. No-op without a known mod id.
pub fn check_assets(root: &Path, entries: &mut [Entry]) {
    let ids = mod_ids(root);
    if ids.is_empty() {
        return;
    }
    let assets = root.join("src/main/resources/assets");
    let mut lang_keys = HashSet::new();
    for id in &ids {
        let Ok(text) = std::fs::read_to_string(assets.join(id).join("lang/en_us.json")) else { continue };
        if let Ok(serde_json::Value::Object(map)) = serde_json_lenient::from_str::<serde_json::Value>(&text) {
            lang_keys.extend(map.keys().cloned());
        }
    }
    for entry in entries.iter_mut() {
        let (lang_prefix, model_dirs): (&str, &[&str]) = match entry.kind {
            Kind::Items => ("item", &["models/item", "items"]),
            Kind::Blocks => ("block", &["models/item", "items", "models/block"]),
            _ => continue,
        };
        entry.missing_model = !ids.iter().any(|id| {
            model_dirs.iter().any(|dir| assets.join(id).join(dir).join(format!("{}.json", entry.name)).exists())
        });
        entry.missing_lang = !ids.iter().any(|id| lang_keys.contains(&format!("{lang_prefix}.{id}.{}", entry.name)));
    }
}

/// Gradle wrapper plus a Minecraft loader in the build files (same idea as contributions.rs).
pub fn is_minecraft_project(root: &Path) -> bool {
    if !root.join("gradlew").exists() {
        return false;
    }
    let build = ["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts", "gradle.properties"]
        .iter()
        .filter_map(|name| std::fs::read_to_string(root.join(name)).ok())
        .collect::<String>()
        .to_lowercase();
    ["neoforge", "net.neoforged", "fabric-loom", "net.fabricmc", "net.minecraftforge", "forgegradle"]
        .iter()
        .any(|marker| build.contains(marker))
}

fn collect_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if !matches!(name.as_str(), "build" | ".gradle" | "out") {
                collect_sources(&path, out);
            }
        } else if name.ends_with(".java") || name.ends_with(".kt") {
            out.push(path);
        }
    }
}

/// `None` when this is not a Minecraft mod project.
// shortcut: only <root>/src/main, no multi-module (common/fabric/neoforge) layouts, upgrade when a split project needs it
pub fn scan_project(root: &Path) -> Option<Vec<Entry>> {
    if !is_minecraft_project(root) {
        return None;
    }
    let mut paths = Vec::new();
    for sub in ["src/main/java", "src/main/kotlin"] {
        collect_sources(&root.join(sub), &mut paths);
    }
    paths.sort();
    let files: Vec<(PathBuf, String)> =
        paths.into_iter().filter_map(|p| Some((p.clone(), std::fs::read_to_string(&p).ok()?))).collect();
    let mut entries = scan_sources(&files);
    check_assets(root, &mut entries);
    Some(entries)
}

// ---------------------------------------------------------------------------------------------
// Panel
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum State {
    NotMod,
    Scanning,
    Ready,
}

pub struct McRegistryPanel {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    position: DockPosition,
    zoomed: bool,
    state: State,
    entries: Vec<Entry>,
    collapsed: HashSet<Kind>,
    filter: Entity<Editor>,
    _scan: Task<()>,
    _filter_subscription: Subscription,
}

impl McRegistryPanel {
    fn new(
        workspace: WeakEntity<Workspace>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Filter by registry name", window, cx);
            editor
        });
        let subscription = cx.subscribe(&filter, |_, _, _: &editor::EditorEvent, cx| cx.notify());
        Self {
            workspace,
            project,
            position: DockPosition::Right,
            zoomed: false,
            state: State::NotMod,
            entries: Vec::new(),
            collapsed: HashSet::new(),
            filter,
            _scan: Task::ready(()),
            _filter_subscription: subscription,
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let root = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
        let Some(root) = root else {
            self.state = State::NotMod;
            self.entries.clear();
            cx.notify();
            return;
        };
        self.state = State::Scanning;
        cx.notify();
        self._scan = cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { scan_project(&root) }).await;
            this.update(cx, |this, cx| {
                match result {
                    Some(entries) => {
                        this.entries = entries;
                        this.state = State::Ready;
                    }
                    None => {
                        this.entries.clear();
                        this.state = State::NotMod;
                    }
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn open_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(entry), Some(workspace)) = (self.entries.get(index), self.workspace.upgrade()) else { return };
        let (path, row) = (entry.file.clone(), entry.line.saturating_sub(1) as u32);
        let open = workspace.update(cx, |workspace, cx| {
            workspace.open_abs_path(path, OpenOptions::default(), window, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let item = open.await?;
            if let Some(editor) = item.downcast::<Editor>() {
                editor.update_in(cx, |editor, window, cx| {
                    // Point is not re-exported by `editor`; borrow one from the buffer and move it.
                    let mut point = editor.buffer().read(cx).snapshot(cx).max_point();
                    point.row = row.min(point.row);
                    point.column = 0;
                    editor.go_to_singleton_buffer_point(point, window, cx);
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn render_row(&self, index: usize, entry: &Entry, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = cx.theme().colors().ghost_element_hover;
        let warning = |id: (&'static str, usize), text: &'static str| {
            div()
                .id(id)
                .tooltip(Tooltip::text(text))
                .child(Icon::new(IconName::Warning).size(IconSize::XSmall).color(Color::Warning))
        };
        let file = entry.file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        h_flex()
            .id(("zedpp-mc-row", index))
            .w_full()
            .pl_5()
            .pr_2()
            .gap_2()
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(move |this, _, window, cx| this.open_entry(index, window, cx)))
            .child(Label::new(entry.name.clone()).size(LabelSize::Small))
            .when(entry.missing_model, |row| {
                row.child(warning(("zedpp-mc-nomodel", index), "No item model found under assets/<modid>/models/item"))
            })
            .when(entry.missing_lang, |row| {
                row.child(warning(("zedpp-mc-nolang", index), "No entry for this name in lang/en_us.json"))
            })
            .child(div().flex_1())
            .child(Label::new(format!("{file}:{}", entry.line)).size(LabelSize::XSmall).color(Color::Muted))
    }
}

impl Render for McRegistryPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().colors().border;
        let hover = cx.theme().colors().ghost_element_hover;
        let message = |text: &str| {
            div().p_3().child(Label::new(text.to_string()).color(Color::Muted))
        };
        let needle = self.filter.read(cx).text(cx).trim().to_lowercase();
        let mut list = v_flex().id("zedpp-mc-list").size_full().overflow_y_scroll();
        match self.state {
            State::NotMod => list = list.child(message("Open a Minecraft mod project")),
            State::Scanning => list = list.child(message("Scanning…")),
            State::Ready if self.entries.is_empty() => list = list.child(message("No registrations found.")),
            State::Ready => {
                for (kind_index, kind) in ALL_KINDS.into_iter().enumerate() {
                    let rows: Vec<usize> = (0..self.entries.len())
                        .filter(|i| {
                            let entry = &self.entries[*i];
                            entry.kind == kind && entry.name.to_lowercase().contains(&needle)
                        })
                        .collect();
                    if rows.is_empty() {
                        continue;
                    }
                    let collapsed = self.collapsed.contains(&kind);
                    list = list.child(
                        h_flex()
                            .id(("zedpp-mc-kind", kind_index))
                            .w_full()
                            .px_2()
                            .gap_1()
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.collapsed.remove(&kind) {
                                    this.collapsed.insert(kind);
                                }
                                cx.notify();
                            }))
                            .child(
                                Icon::new(if collapsed { IconName::ChevronRight } else { IconName::ChevronDown })
                                    .size(IconSize::XSmall),
                            )
                            .child(Label::new(format!("{} ({})", kind.label(), rows.len()))),
                    );
                    if !collapsed {
                        for i in rows {
                            let entry = self.entries[i].clone();
                            list = list.child(self.render_row(i, &entry, cx));
                        }
                    }
                }
            }
        }
        v_flex()
            .key_context("McRegistryPanel")
            .size_full()
            .child(
                h_flex()
                    .gap_1()
                    .p_1()
                    .border_b_1()
                    .border_color(border)
                    .child(div().flex_1().child(self.filter.clone()))
                    .child(
                        IconButton::new("zedpp-mc-refresh", IconName::RotateCw)
                            .tooltip(Tooltip::text("Rescan the project"))
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    ),
            )
            .child(list)
    }
}

impl Focusable for McRegistryPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        // Focus the filter box so typing filters right away.
        self.filter.focus_handle(cx)
    }
}

impl EventEmitter<PanelEvent> for McRegistryPanel {}

impl Panel for McRegistryPanel {
    fn persistent_name() -> &'static str {
        "ZedppMcRegistryPanel"
    }

    fn panel_key() -> &'static str {
        "ZedppMcRegistryPanel"
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position != DockPosition::Bottom
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        self.position = position;
        cx.notify();
    }

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(320.)
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Box)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Minecraft registry")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        52
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active {
            // Mid-update of the workspace: scan on the next tick.
            cx.spawn(async move |this, cx| this.update(cx, |this, cx| this.refresh(cx)).ok()).detach();
        }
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

    fn scan(files: &[(&str, &str)]) -> Vec<(Kind, String, usize)> {
        let files: Vec<(PathBuf, String)> =
            files.iter().map(|(p, t)| (PathBuf::from(p), t.to_string())).collect();
        scan_sources(&files).into_iter().map(|e| (e.kind, e.name, e.line)).collect()
    }

    const NEOFORGE_ITEMS: &str = r#"package com.example;

public class ModItems {
    public static final DeferredRegister.Items ITEMS = DeferredRegister.createItems(ExampleMod.MOD_ID);
    // public static final DeferredItem<Item> OLD = ITEMS.register("commented_out", () -> null);
    public static final DeferredItem<Item> RUBY = ITEMS.registerSimpleItem("ruby",
            new Item.Properties());
    public static final DeferredItem<SwordItem> RUBY_SWORD = ITEMS.register("ruby_sword",
            () -> new SwordItem(Tiers.DIAMOND, new Item.Properties()));
}
"#;

    const NEOFORGE_BLOCKS: &str = r#"public class ModBlocks {
    public static final DeferredRegister<Block> BLOCKS = DeferredRegister.create(Registries.BLOCK, MOD_ID);
    public static final DeferredRegister<BlockEntityType<?>> BE =
        DeferredRegister.create(Registries.BLOCK_ENTITY_TYPE, MOD_ID);
    public static final DeferredRegister<EntityType<?>> ENTITIES = DeferredRegister.create(BuiltInRegistries.ENTITY_TYPE, MOD_ID);
    public static final DeferredRegister<SoundEvent> SOUNDS = DeferredRegister.create(Registries.SOUND_EVENT, MOD_ID);
    public static final DeferredRegister<CreativeModeTab> TABS = DeferredRegister.create(Registries.CREATIVE_MODE_TAB, MOD_ID);
    public static final DeferredRegister<Fluid> FLUIDS = DeferredRegister.create(Registries.FLUID, MOD_ID);

    public static final DeferredBlock<Block> RUBY_BLOCK = BLOCKS.registerSimpleBlock("ruby_block", BlockBehaviour.Properties.of());
    public static final Supplier<BlockEntityType<RubyBe>> RUBY_BE = BE.register("ruby_be", () -> null);
    public static final Supplier<EntityType<Boar>> BOAR = ENTITIES.register("boar", () -> null);
    public static final Supplier<SoundEvent> PING = SOUNDS.register("ping", () -> SoundEvent.createVariableRangeEvent(loc("ping")));
    public static final Supplier<CreativeModeTab> TAB = TABS.register("main", () -> CreativeModeTab.builder().build());
    public static final Supplier<Fluid> OIL = FLUIDS.register("oil", () -> null);
}
"#;

    const FORGE_KOTLIN: &str = r#"object Reg {
    val ITEMS: DeferredRegister<Item> = DeferredRegister.create(ForgeRegistries.ITEMS, "mod")
    val GEM by ITEMS.register("gem") { Item(Item.Properties()) }
}
"#;

    const FABRIC: &str = r#"public class ModItems {
    public static final Item RUBY = register("x", null);
    public static void init() {
        Registry.register(Registries.ITEM, Identifier.of(MOD_ID, "ruby"), new Item(new Item.Settings()));
        Registry.register(
            Registries.BLOCK,
            Identifier.of(MOD_ID, "ruby_block"),
            new Block(AbstractBlock.Settings.create()));
        Registry.register(Registries.ITEM_GROUP, RegistryKey.of(RegistryKeys.ITEM_GROUP, Identifier.of(MOD_ID, "tab")), null);
        Registry.register(Registries.PARTICLE_TYPE, Identifier.of(MOD_ID, "spark"), null);
        Registry.register(Registries.ITEM, Identifier.of(MOD_ID, name), null);
    }
}
"#;

    #[test]
    fn neoforge_items() {
        let found = scan(&[("ModItems.java", NEOFORGE_ITEMS)]);
        assert_eq!(
            found,
            vec![(Kind::Items, "ruby".into(), 6), (Kind::Items, "ruby_sword".into(), 8)]
        );
    }

    #[test]
    fn neoforge_all_kinds_with_registers_in_another_file() {
        let usage = "class X { static { ModBlocks.BLOCKS.registerBlock(\"late_block\", Block::new); } }";
        let found = scan(&[("ModBlocks.java", NEOFORGE_BLOCKS), ("X.java", usage)]);
        let kinds: Vec<_> = found.iter().map(|(k, n, _)| (*k, n.as_str())).collect();
        assert_eq!(
            kinds,
            vec![
                (Kind::Blocks, "late_block"),
                (Kind::Blocks, "ruby_block"),
                (Kind::BlockEntities, "ruby_be"),
                (Kind::Entities, "boar"),
                (Kind::Sounds, "ping"),
                (Kind::CreativeTabs, "main"),
                (Kind::Other, "oil"),
            ]
        );
    }

    #[test]
    fn forge_kotlin_with_registries_constant() {
        assert_eq!(scan(&[("Reg.kt", FORGE_KOTLIN)]), vec![(Kind::Items, "gem".into(), 3)]);
    }

    #[test]
    fn fabric_register_calls() {
        let found = scan(&[("ModItems.java", FABRIC)]);
        assert_eq!(
            found,
            vec![
                (Kind::Items, "ruby".into(), 4),
                (Kind::Blocks, "ruby_block".into(), 5),
                (Kind::CreativeTabs, "tab".into(), 9),
                (Kind::Other, "spark".into(), 10),
            ]
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(last_string_literal(r#"Identifier.of("a", "b\"c")"#).as_deref(), Some("b\"c"));
        assert_eq!(first_args("(a, f(b, c), \"d,e\") tail", 1, 3), vec!["a", "f(b, c)", "\"d,e\""]);
        assert_eq!(kind_from_registry(" ForgeRegistries.BLOCK_ENTITY_TYPES "), Kind::BlockEntities);
    }

    #[test]
    fn asset_checks_in_temp_dir() {
        let root = std::env::temp_dir().join(format!(
            "zedpp-mc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let assets = root.join("src/main/resources/assets/examplemod");
        std::fs::create_dir_all(assets.join("models/item")).unwrap();
        std::fs::create_dir_all(assets.join("lang")).unwrap();
        std::fs::write(assets.join("models/item/ruby.json"), "{}").unwrap();
        std::fs::write(
            assets.join("lang/en_us.json"),
            r#"{ "item.examplemod.ruby": "Ruby", "block.examplemod.ruby_block": "Ruby Block", }"#,
        )
        .unwrap();
        std::fs::write(
            root.join("src/main/resources/fabric.mod.json"),
            r#"{ "schemaVersion": 1, "id": "examplemod" }"#,
        )
        .unwrap();
        assert_eq!(mod_ids(&root), vec!["examplemod".to_string()]);

        let entry = |kind, name: &str| Entry {
            kind,
            name: name.into(),
            file: PathBuf::new(),
            line: 1,
            missing_model: false,
            missing_lang: false,
        };
        let mut entries = vec![
            entry(Kind::Items, "ruby"),
            entry(Kind::Items, "ruby_sword"),
            entry(Kind::Blocks, "ruby_block"),
            entry(Kind::Sounds, "ping"),
        ];
        check_assets(&root, &mut entries);
        let flags: Vec<_> = entries.iter().map(|e| (e.missing_model, e.missing_lang)).collect();
        assert_eq!(flags, vec![(false, false), (true, true), (true, false), (false, false)]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn project_detection() {
        let root = std::env::temp_dir().join(format!("zedpp-mc-detect-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        assert!(!is_minecraft_project(&root));
        std::fs::write(root.join("gradlew"), "").unwrap();
        std::fs::write(root.join("build.gradle"), "plugins { id 'net.neoforged.moddev' }").unwrap();
        assert!(is_minecraft_project(&root));
        std::fs::remove_dir_all(&root).ok();
    }
}
