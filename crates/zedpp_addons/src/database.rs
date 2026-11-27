//! Database panel: browse SQLite files in the project, view tables as a grid, run SQL.
//! Talks to the system `sqlite3` binary, so it needs no extra Rust dependencies.

use std::path::{Path, PathBuf};
use std::io::Write as _;
use std::process::{Command, Stdio};

use editor::{ContextMenuExtensions, Editor, MultiBufferOffset};
use gpui::{
    AbsoluteLength, Action, App, DragMoveEvent, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, WeakEntity, actions, px,
};
use ui::{
    ColumnWidthConfig, ResizableColumnsState, Table, TableInteractionState, TableResizeBehavior,
    Tooltip, prelude::*,
};
use workspace::{
    OpenOptions, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

actions!(
    zedpp_database,
    [
        /// Opens or focuses the Database panel.
        ToggleFocus,
        /// Runs the SQL statement under the cursor (or the selection) of the active file
        /// in the Database panel. Bound to ctrl-enter in .sql files.
        RunQuery,
        /// Runs the whole active .sql file in the Database panel (shows the last statement's result).
        RunFile
    ]
);

const ROW_LIMIT: usize = 1000;
/// What `sqlite3` prints for NULL, so the grid can tell NULL apart from an empty string.
const NULL_MARKER: &str = "\u{2400}";
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", "build", ".venv", "__pycache__"];

pub fn init(cx: &mut App) {
    // Right-click in a .sql file: run the selection/statement, or the whole file.
    cx.default_global::<ContextMenuExtensions>().0.push(Box::new(|editor, cx| {
        if crate::editor_extension(editor, cx).as_deref() != Some("sql") {
            return Vec::new();
        }
        let selection = editor.selections.newest_anchor();
        let label = if selection.start == selection.end { "Run SQL Statement" } else { "Run Selected SQL" };
        vec![
            (label.into(), Box::new(RunQuery) as Box<dyn Action>),
            ("Run SQL File".into(), Box::new(RunFile)),
        ]
    }));
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else { return };
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<DatabasePanel>(window, cx);
        });
        workspace.register_action(|workspace, _: &RunQuery, window, cx| {
            run_from_active_editor(workspace, false, window, cx)
        });
        workspace.register_action(|workspace, _: &RunFile, window, cx| {
            run_from_active_editor(workspace, true, window, cx)
        });
        let workspace_handle = cx.entity().downgrade();
        let panel = cx.new(|cx| DatabasePanel::new(workspace_handle, window, cx));
        workspace.add_panel(panel, window, cx);
    })
    .detach();
}


fn run_from_active_editor(
    workspace: &mut Workspace,
    whole_file: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(editor) = workspace.active_item_as::<Editor>(cx) else { return };
    let (text, selection) = editor.update(cx, |editor, cx| {
        let selection =
            editor.selections.newest::<MultiBufferOffset>(&editor.display_snapshot(cx));
        let text = editor.buffer().read(cx).snapshot(cx).text();
        (text, selection.start.0..selection.end.0)
    });
    let sql = if whole_file {
        text.clone()
    } else if selection.is_empty() {
        statement_at(&text, selection.start)
    } else {
        text.get(selection).unwrap_or_default().to_string()
    };
    let db_hint = db_hint(&text);
    workspace.open_panel::<DatabasePanel>(window, cx);
    if let Some(panel) = workspace.panel::<DatabasePanel>(cx) {
        // The workspace is mid-update here; the panel reads it, so run on the next tick.
        panel.update(cx, |_, cx| {
            cx.spawn(async move |this, cx| {
                this.update(cx, |this, cx| this.run_from_file(sql, db_hint, cx)).ok()
            })
            .detach()
        });
    }
}

struct QueryResult {
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
}

/// Runs SQL through `sqlite3 -ascii -header`: fields split by 0x1F, rows by 0x1E, so no quoting issues.
fn run_sqlite(db: &Path, sql: &str, readonly: bool) -> anyhow::Result<QueryResult> {
    let mut command = Command::new("sqlite3");
    command.args(["-header", "-ascii", "-bail", "-nullvalue", NULL_MARKER]);
    if readonly {
        command.arg("-readonly");
    }
    let mut child = command
        .arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let script = last_result_script(sql);
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // Written from a thread so a big script and a big result cannot block each other.
    let writer = std::thread::spawn(move || stdin.write_all(script.as_bytes()));
    let output = child.wait_with_output()?;
    writer.join().map_err(|_| anyhow::anyhow!("sqlite3 input thread panicked"))??;
    if !output.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut records = text
        .split('\u{1e}')
        .filter(|record| !record.is_empty())
        .map(|record| record.split('\u{1f}').map(str::to_string).collect::<Vec<_>>());
    let columns = records.next().unwrap_or_default();
    Ok(QueryResult {
        columns,
        rows: records.take(ROW_LIMIT).collect(),
    })
}

fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Byte ranges of the `;`-terminated statements in `text` (the last one may lack a `;`).
// shortcut: splits on every `;`, even inside strings or CREATE TRIGGER bodies; select the text to run those
fn statement_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (ix, ch) in text.char_indices() {
        if ch == ';' {
            ranges.push(start..ix + 1);
            start = ix + 1;
        }
    }
    ranges.push(start..text.len());
    ranges
}

fn is_blank_sql(sql: &str) -> bool {
    sql.lines().all(|line| {
        let line = line.trim();
        line.is_empty() || line == ";" || line.starts_with("--")
    })
}

/// Runs every statement but shows only the last one's result, so several SELECTs don't mix
/// their rows in the grid.
fn last_result_script(sql: &str) -> String {
    let statements: Vec<&str> = statement_ranges(sql)
        .into_iter()
        .map(|range| &sql[range])
        .filter(|statement| !is_blank_sql(statement))
        .collect();
    match statements.split_last() {
        Some((last, rest)) if !rest.is_empty() => {
            format!(".output /dev/null\n{}\n.output stdout\n{}\n", rest.join("\n"), last)
        }
        _ => format!("{sql}\n"),
    }
}

/// The `;`-terminated statement containing `offset`. A cursor right after a `;`, or on a blank or
/// comment-only stretch, picks the statement before it.
fn statement_at(text: &str, offset: usize) -> String {
    let segments = statement_ranges(text);
    let current = segments
        .iter()
        .position(|range| offset <= range.end)
        .unwrap_or(segments.len() - 1);
    segments[..=current]
        .iter()
        .rev()
        .find(|range| !is_blank_sql(&text[(*range).clone()]))
        .map(|range| text[range.clone()].trim().to_string())
        .unwrap_or_default()
}

/// A `-- db: path/to/file.db` line in a .sql file picks the database (relative to the project root).
fn db_hint(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.trim().strip_prefix("-- db:"))
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
}

fn initial_widths(result: &QueryResult) -> Vec<AbsoluteLength> {
    let row_number = AbsoluteLength::Pixels(px(52.));
    let columns = result.columns.iter().enumerate().map(|(ix, name)| {
        let longest = result
            .rows
            .iter()
            .take(50)
            .filter_map(|row| row.get(ix))
            .map(|value| value.chars().count())
            .chain([name.chars().count()])
            .max()
            .unwrap_or(0);
        AbsoluteLength::Pixels(px((longest as f32 * 7.5 + 28.).clamp(70., 360.)))
    });
    std::iter::once(row_number).chain(columns).collect()
}

struct DraggedSidebar;

impl Render for DraggedSidebar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

fn find_databases(root: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if depth > 0 && !SKIP_DIRS.contains(&name.as_ref()) {
                find_databases(&path, depth - 1, found);
            }
        } else if name.ends_with(".db") || name.ends_with(".sqlite") || name.ends_with(".sqlite3") {
            found.push(path);
        }
    }
}

pub struct DatabasePanel {
    workspace: WeakEntity<Workspace>,
    position: DockPosition,
    zoomed: bool,
    root: Option<PathBuf>,
    databases: Vec<PathBuf>,
    selected_db: Option<PathBuf>,
    tables: Vec<String>,
    selected_table: Option<String>,
    result: QueryResult,
    status: String,
    query: Entity<Editor>,
    sidebar_width: Pixels,
    column_widths: Entity<ResizableColumnsState>,
    table_state: Entity<TableInteractionState>,
}

impl DatabasePanel {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("SQL to run on the selected database, then Enter", window, cx);
            editor
        });
        Self {
            workspace,
            position: DockPosition::Bottom,
            zoomed: false,
            root: None,
            databases: Vec::new(),
            selected_db: None,
            tables: Vec::new(),
            selected_table: None,
            result: QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
            },
            status: "Pick a database on the left, or + to create one.".into(),
            query,
            sidebar_width: px(230.),
            column_widths: cx.new(|_| {
                ResizableColumnsState::new(1, vec![px(52.)], vec![TableResizeBehavior::Resizable])
            }),
            table_state: cx.new(|cx| TableInteractionState::new(cx)),
        }
    }

    fn run_from_file(&mut self, sql: String, db_hint: Option<String>, cx: &mut Context<Self>) {
        self.refresh(cx);
        if let Some(hint) = db_hint {
            let path = match &self.root {
                Some(root) => root.join(&hint),
                None => PathBuf::from(&hint),
            };
            if !path.is_file() {
                self.status = format!("-- db: {hint} not found (paths are relative to the project root)");
                cx.notify();
                return;
            }
            if self.selected_db.as_ref() != Some(&path) {
                self.select_db(path, cx);
            }
        }
        if sql.is_empty() {
            self.status = "Nothing to run: put the cursor in a statement or select some SQL.".into();
            cx.notify();
            return;
        }
        self.execute(sql, false, cx);
    }

    fn new_query_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let path = (0..)
            .map(|n| match n {
                0 => root.join("query.sql"),
                n => root.join(format!("query-{n}.sql")),
            })
            .find(|path| !path.exists())
            .expect("an unused name always exists");
        let db = self
            .selected_db
            .as_ref()
            .map(|db| db.strip_prefix(&root).unwrap_or(db).display().to_string())
            .unwrap_or_else(|| "database.db".into());
        let contents = format!(
            "-- db: {db}\n-- Ctrl+Enter runs the statement under the cursor (or the selection).\n\nSELECT name, type FROM sqlite_schema ORDER BY name;\n"
        );
        if let Err(error) = std::fs::write(&path, contents) {
            self.status = format!("Could not create {}: {error}", path.display());
            cx.notify();
            return;
        }
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace
                    .open_abs_path(path, OpenOptions::default(), window, cx)
                    .detach_and_log_err(cx);
            });
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.root = self.workspace.upgrade().and_then(|workspace| {
            let project = workspace.read(cx).project().read(cx);
            let worktree = project.visible_worktrees(cx).next()?;
            Some(worktree.read(cx).abs_path().to_path_buf())
        });
        let mut databases = Vec::new();
        if let Some(root) = &self.root {
            find_databases(root, 4, &mut databases);
        }
        databases.sort();
        self.databases = databases;
        match self.selected_db.clone() {
            Some(db) => self.load_tables(db, cx),
            None => {
                if let Some(first) = self.databases.first().cloned() {
                    self.select_db(first, cx);
                }
            }
        }
        cx.notify();
    }

    fn create_database(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            self.status = "Open a project folder first.".into();
            cx.notify();
            return;
        };
        let path = (0..)
            .map(|n| match n {
                0 => root.join("database.db"),
                n => root.join(format!("database-{n}.db")),
            })
            .find(|path| !path.exists())
            .expect("an unused name always exists");
        match run_sqlite(&path, "PRAGMA user_version = 1;", false) {
            Ok(_) => {
                self.status = format!(
                    "Created {}. Rename it in the project panel; add tables with CREATE TABLE … above.",
                    path.display()
                );
                self.selected_db = Some(path);
                self.refresh(cx);
            }
            Err(error) => self.status = format!("Could not create database: {error}"),
        }
        cx.notify();
    }

    fn load_tables(&mut self, db: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let db = db.clone();
                    async move {
                        run_sqlite(
                            &db,
                            "SELECT name FROM sqlite_schema WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name;",
                            true,
                        )
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(result) => {
                        this.tables = result.rows.into_iter().filter_map(|row| row.into_iter().next()).collect()
                    }
                    Err(error) => this.status = error.to_string(),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn select_db(&mut self, db: PathBuf, cx: &mut Context<Self>) {
        self.selected_db = Some(db.clone());
        self.selected_table = None;
        self.tables.clear();
        self.result = QueryResult {
            columns: Vec::new(),
            rows: Vec::new(),
        };
        self.status = db.display().to_string();
        self.load_tables(db, cx);
        cx.notify();
    }

    fn select_table(&mut self, table: String, cx: &mut Context<Self>) {
        let sql = format!("SELECT * FROM {} LIMIT {ROW_LIMIT};", quote_identifier(&table));
        self.selected_table = Some(table);
        self.execute(sql, true, cx);
    }

    fn run_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sql = self.query.read(cx).text(cx);
        if sql.trim().is_empty() {
            return;
        }
        self.query.update(cx, |editor, cx| editor.select_all(&Default::default(), window, cx));
        self.execute(sql, false, cx);
    }

    fn execute(&mut self, sql: String, readonly: bool, cx: &mut Context<Self>) {
        let Some(db) = self.selected_db.clone() else {
            self.status = "Select a database first.".into();
            cx.notify();
            return;
        };
        self.status = "Running…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let db = db.clone();
                    async move { run_sqlite(&db, &sql, readonly) }
                })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(result) => {
                        this.status = match result.rows.len() {
                            0 if result.columns.is_empty() => "Done.".into(),
                            ROW_LIMIT => format!("First {ROW_LIMIT} rows"),
                            n => format!("{n} rows"),
                        };
                        let widths = initial_widths(&result);
                        let cols = widths.len();
                        this.column_widths.update(cx, |state, _| {
                            *state = ResizableColumnsState::new(
                                cols,
                                widths,
                                vec![TableResizeBehavior::Resizable; cols],
                            )
                        });
                        this.result = result;
                    }
                    Err(error) => this.status = format!("Error: {error}"),
                }
                if !readonly {
                    this.load_tables(db, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let (selected_bg, hover_bg) = (colors.element_selected, colors.element_hover);
        let mut list = v_flex()
            .id("zedpp-db-sidebar")
            .w(self.sidebar_width)
            .flex_none()
            .h_full()
            .p_1()
            .gap_0p5()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(colors.border)
            .child(
                h_flex()
                    .justify_between()
                    .child(Label::new("Databases").size(LabelSize::Small).color(Color::Muted))
                    .child(
                        h_flex()
                            .child(
                                IconButton::new("zedpp-db-new", IconName::Plus)
                                    .icon_size(IconSize::Small)
                                    .tooltip(Tooltip::text("New SQLite database in the project root"))
                                    .on_click(cx.listener(|this, _, _, cx| this.create_database(cx))),
                            )
                            .child(
                                IconButton::new("zedpp-db-new-query", IconName::FileCode)
                                    .icon_size(IconSize::Small)
                                    .tooltip(Tooltip::text("New query file (.sql) for the selected database"))
                                    .on_click(cx.listener(|this, _, window, cx| this.new_query_file(window, cx))),
                            )
                            .child(
                                IconButton::new("zedpp-db-refresh", IconName::RotateCw)
                                    .icon_size(IconSize::Small)
                                    .tooltip(Tooltip::text("Refresh"))
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                            ),
                    ),
            );
        if self.databases.is_empty() {
            list = list.child(
                Label::new("No .db files in this project")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );
        }
        for (ix, db) in self.databases.iter().enumerate() {
            let selected = self.selected_db.as_ref() == Some(db);
            let name = self
                .root
                .as_ref()
                .and_then(|root| db.strip_prefix(root).ok())
                .unwrap_or(db)
                .display()
                .to_string();
            let db = db.clone();
            list = list.child(
                h_flex()
                    .id(("zedpp-db", ix))
                    .gap_1()
                    .px_1()
                    .rounded_sm()
                    .when(selected, |row| row.bg(selected_bg))
                    .hover(|row| row.bg(hover_bg))
                    .child(Icon::new(IconName::DatabaseZap).size(IconSize::Small).color(Color::Muted))
                    .child(Label::new(name).size(LabelSize::Small).truncate())
                    .on_click(cx.listener(move |this, _, _, cx| this.select_db(db.clone(), cx))),
            );
            if selected {
                for (table_ix, table) in self.tables.iter().enumerate() {
                    let table_selected = self.selected_table.as_ref() == Some(table);
                    let table = table.clone();
                    list = list.child(
                        h_flex()
                            .id(("zedpp-db-table", table_ix))
                            .gap_1()
                            .pl_4()
                            .rounded_sm()
                            .when(table_selected, |row| row.bg(selected_bg))
                            .hover(|row| row.bg(hover_bg))
                            .child(Icon::new(IconName::Table).size(IconSize::Small).color(Color::Muted))
                            .child(Label::new(table.clone()).size(LabelSize::Small).truncate())
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.select_table(table.clone(), cx)),
                            ),
                    );
                }
            }
        }
        list
    }

    fn render_grid(&self, cx: &mut Context<Self>) -> AnyElement {
        let cols = self.result.columns.len() + 1;
        if self.result.columns.is_empty() || self.column_widths.read(cx).cols() != cols {
            return div().into_any_element();
        }
        let header = std::iter::once("#".to_string())
            .chain(self.result.columns.iter().cloned())
            .map(|name| {
                Label::new(name)
                    .size(LabelSize::Small)
                    .weight(FontWeight::BOLD)
                    .single_line()
                    .truncate()
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        div()
            .flex_1()
            .min_h_0()
            .child(
                Table::new(cols)
                    .interactable(&self.table_state)
                    .width_config(ColumnWidthConfig::Resizable(self.column_widths.clone()))
                    .pin_cols(1)
                    .striped()
                    .header(header)
                    .uniform_list(
                        "zedpp-db-rows",
                        self.result.rows.len(),
                        cx.processor(|this, range: std::ops::Range<usize>, _, _| {
                            range
                                .map(|ix| {
                                    let number = Label::new((ix + 1).to_string())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .into_any_element();
                                    std::iter::once(number)
                                        .chain(this.result.rows[ix].iter().map(|value| {
                                            let null = value == NULL_MARKER;
                                            Label::new(if null { "NULL".to_string() } else { value.clone() })
                                                .size(LabelSize::Small)
                                                .when(null, |label| label.color(Color::Disabled).italic())
                                                .single_line()
                                                .truncate()
                                                .into_any_element()
                                        }))
                                        .collect()
                                })
                                .collect()
                        }),
                    ),
            )
            .into_any_element()
    }
}

impl Render for DatabasePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let (border, handle_hover) = (colors.border, colors.border_focused);
        h_flex()
            .key_context("DatabasePanel")
            .size_full()
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<DraggedSidebar>, _, cx| {
                this.sidebar_width = (event.event.position.x - event.bounds.left()).clamp(px(140.), px(600.));
                cx.notify();
            }))
            .child(self.render_sidebar(cx))
            .child(
                div()
                    .id("zedpp-db-sidebar-resize")
                    .w(px(4.))
                    .h_full()
                    .flex_none()
                    .cursor_col_resize()
                    .hover(|handle| handle.bg(handle_hover))
                    .on_drag(DraggedSidebar, |_, _, _, cx| cx.new(|_| DraggedSidebar)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_1()
                            .p_1()
                            .border_b_1()
                            .border_color(border)
                            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.run_query(window, cx)))
                            .child(div().flex_1().child(self.query.clone()))
                            .child(
                                Button::new("zedpp-db-run", "Run")
                                    .on_click(cx.listener(|this, _, window, cx| this.run_query(window, cx))),
                            ),
                    )
                    .child(
                        div()
                            .px_1()
                            .child(Label::new(self.status.clone()).size(LabelSize::Small).color(Color::Muted)),
                    )
                    .child(self.render_grid(cx)),
            )
    }
}

impl Focusable for DatabasePanel {
    // Focusing the panel puts the cursor in the SQL box, so you can type right away.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query.focus_handle(cx)
    }
}

impl EventEmitter<PanelEvent> for DatabasePanel {}

impl Panel for DatabasePanel {
    fn persistent_name() -> &'static str {
        "ZedppDatabasePanel"
    }

    fn panel_key() -> &'static str {
        "ZedppDatabasePanel"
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
        match self.position {
            DockPosition::Bottom => px(340.),
            _ => px(480.),
        }
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::DatabaseZap)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Database")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        50
    }


    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active {
            // The workspace is mid-update when a panel activates; read it on the next tick.
            cx.spawn(async move |this, cx| this.update(cx, |this, cx| this.refresh(cx)).ok())
                .detach();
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

    #[test]
    fn parses_ascii_output_and_quotes_identifiers() {
        let dir = std::env::temp_dir().join(format!("zedpp-db-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("t.db");
        let _ = std::fs::remove_file(&db);
        run_sqlite(&db, "CREATE TABLE \"we\"\"ird\" (a, b); INSERT INTO \"we\"\"ird\" VALUES ('x,y', NULL), ('line\nbreak', 2);", false).unwrap();
        let result = run_sqlite(&db, &format!("SELECT * FROM {}", quote_identifier("we\"ird")), true).unwrap();
        assert_eq!(result.columns, vec!["a", "b"]);
        assert_eq!(result.rows, vec![vec!["x,y".to_string(), NULL_MARKER.to_string()], vec!["line\nbreak".to_string(), "2".to_string()]]);
        assert!(run_sqlite(&db, "SELECT nope FROM missing", true).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn picks_statement_under_cursor() {
        let text = "-- db: dev.db\nSELECT 1;\n\nSELECT 2\n  FROM t;\n-- trailing\n";
        assert_eq!(statement_at(text, 15), "-- db: dev.db\nSELECT 1;");
        assert_eq!(statement_at(text, text.find("FROM").unwrap()), "SELECT 2\n  FROM t;");
        assert_eq!(statement_at(text, text.len()), "SELECT 2\n  FROM t;");
        assert_eq!(statement_at("", 0), "");
        assert_eq!(db_hint(text).as_deref(), Some("dev.db"));
        assert_eq!(db_hint("SELECT 1;"), None);
    }

    #[test]
    fn whole_file_shows_only_the_last_result() {
        let dir = std::env::temp_dir().join(format!("zedpp-db-test2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("t.db");
        let _ = std::fs::remove_file(&db);
        let script = "-- db: t.db\nCREATE TABLE t (a);\nINSERT INTO t VALUES (1), (2);\nSELECT 'noise';\nSELECT a FROM t ORDER BY a;\n-- end\n";
        let result = run_sqlite(&db, script, false).unwrap();
        assert_eq!(result.columns, vec!["a"]);
        assert_eq!(result.rows, vec![vec!["1".to_string()], vec!["2".to_string()]]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
