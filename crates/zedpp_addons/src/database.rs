//! Database panel: SQLite files in the project plus MySQL/Postgres connections, a table browser
//! with editing (double-click a cell), sorting (click a header), filtering and paging, and SQL
//! from the box, from .sql files (Ctrl+Enter, right-click) or from the run button.
//! The engines live in `db_engine.rs`; SQL splitting in `sql.rs`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use editor::{ContextMenuExtensions, Editor, EditorEvent, MultiBufferOffset};
use gpui::{
    AbsoluteLength, Action, App, ClickEvent, DragMoveEvent, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, PromptLevel, Stateful, Subscription, Task, WeakEntity, actions, px,
};
use ui::{
    ColumnWidthConfig, ResizableColumnsState, Table, TableInteractionState, TableResizeBehavior,
    Tooltip, prelude::*,
};
use workspace::{
    OpenOptions, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

use crate::db_engine::{
    self as engine, BrowseOptions, NULL_MARKER, QueryResult, ROW_ID_COLUMN, RowKey, ServerConnection,
    TableRef, Target,
};
use crate::sql;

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

/// Free queries keep at most this many rows; tables are browsed a page at a time.
const QUERY_ROW_LIMIT: usize = 10_000;
const PAGE_SIZE: usize = 500;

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
        let selection = editor.selections.newest::<MultiBufferOffset>(&editor.display_snapshot(cx));
        let text = editor.buffer().read(cx).snapshot(cx).text();
        (text, selection.start.0..selection.end.0)
    });
    let sql_text = if whole_file {
        text.clone()
    } else if selection.is_empty() {
        sql::statement_at(&text, selection.start)
    } else {
        text.get(selection).unwrap_or_default().to_string()
    };
    let db_hint = sql::db_hint(&text);
    workspace.open_panel::<DatabasePanel>(window, cx);
    if let Some(panel) = workspace.panel::<DatabasePanel>(cx) {
        // The workspace is mid-update here; the panel reads it, so run on the next tick.
        panel.update(cx, |_, cx| {
            cx.spawn(async move |this, cx| {
                this.update(cx, |this, cx| this.run_from_file(sql_text, db_hint, cx)).ok()
            })
            .detach()
        });
    }
}

fn initial_widths(columns: &[String], rows: &[Vec<String>], hidden: usize) -> Vec<AbsoluteLength> {
    let row_number = AbsoluteLength::Pixels(px(56.));
    let columns = columns.iter().enumerate().skip(hidden).map(|(ix, name)| {
        let longest = rows
            .iter()
            .take(50)
            .filter_map(|row| row.get(ix))
            .map(|value| value.chars().count())
            .chain([name.chars().count() + 2])
            .max()
            .unwrap_or(0);
        AbsoluteLength::Pixels(px((longest as f32 * 7.5 + 28.).clamp(70., 360.)))
    });
    std::iter::once(row_number).chain(columns).collect()
}

/// Compares cells as numbers when both are numbers, else as text; NULL sorts first.
fn compare_cells(a: &str, b: &str) -> std::cmp::Ordering {
    match (a == NULL_MARKER, b == NULL_MARKER) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => match (a.parse::<f64>(), b.parse::<f64>()) {
            (Ok(a), Ok(b)) => a.total_cmp(&b),
            _ => a.cmp(b),
        },
    }
}

struct DraggedSidebar;

impl Render for DraggedSidebar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// A table opened from the sidebar: edited, sorted, filtered and paged on the server.
struct Browse {
    table: TableRef,
    key: RowKey,
    options: BrowseOptions,
    total: Option<usize>,
}

struct CellEdit {
    row: usize,
    column: usize,
    editor: Entity<Editor>,
    _subscription: Subscription,
}

pub struct DatabasePanel {
    workspace: WeakEntity<Workspace>,
    position: DockPosition,
    zoomed: bool,
    root: Option<PathBuf>,
    sqlite_files: Vec<PathBuf>,
    connections: Vec<ServerConnection>,
    selected: Option<Target>,
    tables: Vec<TableRef>,
    browse: Option<Browse>,
    result: QueryResult,
    /// Result rows in display order (client-side filter and sort for free queries).
    view_rows: Vec<usize>,
    /// Client-side sort for free queries: display column and descending flag.
    sort: Option<(usize, bool)>,
    selected_cell: Option<(usize, usize)>,
    editing: Option<CellEdit>,
    status: String,
    query: Entity<Editor>,
    filter: Entity<Editor>,
    sidebar_width: Pixels,
    column_widths: Entity<ResizableColumnsState>,
    table_state: Entity<TableInteractionState>,
    pid_slot: Arc<Mutex<Option<u32>>>,
    running: bool,
    _query_task: Task<()>,
    _tables_task: Task<()>,
    _filter_subscription: Subscription,
}

impl DatabasePanel {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("SQL to run on the selected database, then Enter", window, cx);
            editor
        });
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Filter rows", window, cx);
            editor
        });
        let filter_subscription = cx.subscribe(&filter, |this, _, event: &EditorEvent, cx| {
            // Free-query results filter live; table filters are SQL and run on Enter.
            if matches!(event, EditorEvent::BufferEdited) && this.browse.is_none() {
                this.recompute_view(cx);
            }
        });
        Self {
            workspace,
            position: DockPosition::Bottom,
            zoomed: false,
            root: None,
            sqlite_files: Vec::new(),
            connections: Vec::new(),
            selected: None,
            tables: Vec::new(),
            browse: None,
            result: QueryResult::default(),
            view_rows: Vec::new(),
            sort: None,
            selected_cell: None,
            editing: None,
            status: "Pick a database on the left, or + to create one.".into(),
            query,
            filter,
            sidebar_width: px(240.),
            column_widths: cx.new(|_| {
                ResizableColumnsState::new(1, vec![px(56.)], vec![TableResizeBehavior::Resizable])
            }),
            table_state: cx.new(|cx| TableInteractionState::new(cx)),
            pid_slot: Arc::new(Mutex::new(None)),
            running: false,
            _query_task: Task::ready(()),
            _tables_task: Task::ready(()),
            _filter_subscription: filter_subscription,
        }
    }

    fn hidden_columns(&self) -> usize {
        usize::from(self.result.columns.first().is_some_and(|column| column == ROW_ID_COLUMN))
    }

    fn target_label(&self, target: &Target) -> String {
        match target {
            Target::Sqlite(path) => self
                .root
                .as_ref()
                .and_then(|root| path.strip_prefix(root).ok())
                .unwrap_or(path)
                .display()
                .to_string(),
            Target::Server(connection) => connection.name.clone(),
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.root = self.workspace.upgrade().and_then(|workspace| {
            let project = workspace.read(cx).project().read(cx);
            let worktree = project.visible_worktrees(cx).next()?;
            Some(worktree.read(cx).abs_path().to_path_buf())
        });
        let mut files = Vec::new();
        if let Some(root) = &self.root {
            engine::find_sqlite_files(root, 4, &mut files);
        }
        files.sort();
        self.sqlite_files = files;
        match engine::load_connections() {
            Ok(connections) => self.connections = connections,
            Err(error) => self.status = format!("Error in connections.json: {error:#}"),
        }
        match self.selected.clone() {
            Some(target) => self.load_tables(target, cx),
            None => {
                let first = self
                    .sqlite_files
                    .first()
                    .cloned()
                    .map(Target::Sqlite)
                    .or_else(|| self.connections.first().cloned().map(Target::Server));
                if let Some(target) = first {
                    self.select_target(target, cx);
                }
            }
        }
        cx.notify();
    }

    /// Runs SQL on the selected database; one query at a time, cancellable.
    fn query(
        &mut self,
        sql_text: String,
        readonly: bool,
        cx: &mut Context<Self>,
        on_done: impl FnOnce(&mut Self, anyhow::Result<QueryResult>, &mut Context<Self>) + 'static,
    ) {
        let Some(target) = self.selected.clone() else {
            self.status = "Select a database first.".into();
            cx.notify();
            return;
        };
        if self.running {
            engine::cancel(&self.pid_slot);
        }
        self.running = true;
        self.status = "Running…".into();
        cx.notify();
        let slot = self.pid_slot.clone();
        self._query_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine::run(&target, &sql_text, readonly, &slot) })
                .await;
            this.update(cx, |this, cx| {
                this.running = false;
                on_done(this, result, cx);
                cx.notify();
            })
            .ok();
        });
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        engine::cancel(&self.pid_slot);
        cx.notify();
    }

    fn load_tables(&mut self, target: Target, cx: &mut Context<Self>) {
        let sql_text = engine::list_tables_sql(&target);
        let slot = Arc::new(Mutex::new(None));
        self._tables_task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn({
                    let target = target.clone();
                    async move { engine::run(&target, &sql_text, true, &slot) }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.selected.as_ref() != Some(&target) {
                    return;
                }
                match result {
                    Ok(result) => this.tables = engine::tables_from(&result, &target),
                    Err(error) => this.status = format!("Error: {error:#}"),
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn select_target(&mut self, target: Target, cx: &mut Context<Self>) {
        self.status = self.target_label(&target);
        self.selected = Some(target.clone());
        self.tables.clear();
        self.browse = None;
        self.set_result(QueryResult::default(), cx);
        self.load_tables(target, cx);
        cx.notify();
    }

    fn set_result(&mut self, result: QueryResult, cx: &mut Context<Self>) {
        let hidden = usize::from(result.columns.first().is_some_and(|column| column == ROW_ID_COLUMN));
        let widths = initial_widths(&result.columns, &result.rows, hidden);
        let cols = widths.len();
        self.column_widths.update(cx, |state, _| {
            *state = ResizableColumnsState::new(cols, widths, vec![TableResizeBehavior::Resizable; cols])
        });
        self.result = result;
        self.selected_cell = None;
        self.editing = None;
        if self.browse.is_none() {
            self.sort = None;
        }
        self.recompute_view(cx);
    }

    fn recompute_view(&mut self, cx: &mut Context<Self>) {
        let mut rows: Vec<usize> = (0..self.result.rows.len()).collect();
        if self.browse.is_none() {
            let needle = self.filter.read(cx).text(cx).to_lowercase();
            if !needle.is_empty() {
                rows.retain(|&row| {
                    self.result.rows[row]
                        .iter()
                        .any(|value| value.to_lowercase().contains(&needle))
                });
            }
            if let Some((column, descending)) = self.sort {
                let ix = column + self.hidden_columns();
                rows.sort_by(|&a, &b| {
                    let ordering = compare_cells(
                        self.result.rows[a].get(ix).map_or("", String::as_str),
                        self.result.rows[b].get(ix).map_or("", String::as_str),
                    );
                    if descending { ordering.reverse() } else { ordering }
                });
            }
        }
        self.view_rows = rows;
        cx.notify();
    }

    fn select_table(&mut self, table: TableRef, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.selected.clone() else { return };
        let engine = target.engine();
        self.filter.update(cx, |filter, cx| {
            filter.set_text("", window, cx);
            filter.set_placeholder_text("WHERE …  (SQL condition, then Enter)", window, cx);
        });
        self.browse = Some(Browse {
            table: table.clone(),
            key: RowKey::None,
            options: BrowseOptions { limit: PAGE_SIZE, ..Default::default() },
            total: None,
        });
        self.query(engine::primary_key_sql(engine, &table), true, cx, move |this, result, cx| {
            if let Some(browse) = this.browse.as_mut().filter(|browse| browse.table == table) {
                browse.key = match result {
                    Ok(primary_key) => engine::row_key_from(engine, &primary_key),
                    Err(_) => RowKey::None,
                };
                this.load_page(cx);
            }
        });
    }

    fn load_page(&mut self, cx: &mut Context<Self>) {
        let (Some(target), Some(browse)) = (self.selected.clone(), self.browse.as_ref()) else { return };
        let engine = target.engine();
        let table = browse.table.clone();
        let key = browse.key.clone();
        let options = browse.options.clone();
        let sql_text = engine::browse_sql(engine, &table, &key, &options);
        self.query(sql_text, true, cx, move |this, result, cx| {
            match result {
                Ok(result) => {
                    this.set_result(result, cx);
                    this.status = match &key {
                        RowKey::None => "Read-only: no primary key or row id for this table.".into(),
                        _ => "Double-click a cell to edit · click a header to sort".into(),
                    };
                    // Then count the rows for the pager.
                    let count = engine::count_sql(engine, &table, &options.filter);
                    this.query(count, true, cx, |this, count, cx| {
                        if let (Some(browse), Ok(count)) = (this.browse.as_mut(), count) {
                            browse.total = count.rows.first().and_then(|row| row.first()?.parse().ok());
                        }
                        if this.status == "Running…" {
                            this.status = "Double-click a cell to edit · click a header to sort".into();
                        }
                        cx.notify();
                    });
                }
                // Views have no rowid/ctid: browse them read-only.
                Err(_) if key == RowKey::RowId => {
                    if let Some(browse) = this.browse.as_mut() {
                        browse.key = RowKey::None;
                    }
                    this.load_page(cx);
                }
                Err(error) => this.status = format!("Error: {error:#}"),
            }
        });
    }

    fn run_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sql_text = self.query.read(cx).text(cx);
        if sql_text.trim().is_empty() {
            return;
        }
        self.query.update(cx, |editor, cx| editor.select_all(&Default::default(), window, cx));
        self.filter.update(cx, |filter, cx| {
            filter.set_text("", window, cx);
            filter.set_placeholder_text("Filter rows", window, cx);
        });
        self.execute(sql_text, cx);
    }

    /// A free query (box, .sql file): runs read-write, then refreshes the table list.
    fn execute(&mut self, sql_text: String, cx: &mut Context<Self>) {
        self.browse = None;
        self.query(sql_text, false, cx, |this, result, cx| {
            match result {
                Ok(mut result) => {
                    let capped = result.rows.len() > QUERY_ROW_LIMIT;
                    result.rows.truncate(QUERY_ROW_LIMIT);
                    this.status = match result.rows.len() {
                        0 if result.columns.is_empty() => "Done.".into(),
                        _ if capped => format!("First {QUERY_ROW_LIMIT} rows (add LIMIT/OFFSET for more)"),
                        n => format!("{n} rows · filter box searches them, click a header to sort"),
                    };
                    this.set_result(result, cx);
                }
                Err(error) => this.status = format!("Error: {error:#}"),
            }
            if let Some(target) = this.selected.clone() {
                this.load_tables(target, cx);
            }
        });
    }

    fn run_from_file(&mut self, sql_text: String, db_hint: Option<String>, cx: &mut Context<Self>) {
        self.refresh(cx);
        if let Some(hint) = db_hint {
            let target = match self.connections.iter().find(|connection| connection.name == hint) {
                Some(connection) => Target::Server(connection.clone()),
                None => {
                    let path = match &self.root {
                        Some(root) => root.join(&hint),
                        None => PathBuf::from(&hint),
                    };
                    if !path.is_file() {
                        self.status = format!(
                            "Error: -- db: {hint} is neither a connection name nor a file (paths are relative to the project root)"
                        );
                        cx.notify();
                        return;
                    }
                    Target::Sqlite(path)
                }
            };
            if self.selected.as_ref() != Some(&target) {
                self.select_target(target, cx);
            }
        }
        if sql::is_blank(&sql_text) {
            self.status = "Nothing to run: put the cursor in a statement or select some SQL.".into();
            cx.notify();
            return;
        }
        self.execute(sql_text, cx);
    }

    fn row_key(&self, row: usize) -> Option<Vec<(String, String)>> {
        let browse = self.browse.as_ref()?;
        let values = self.result.rows.get(row)?;
        match &browse.key {
            RowKey::PrimaryKey(columns) => columns
                .iter()
                .map(|column| {
                    let ix = self.result.columns.iter().position(|name| name == column)?;
                    Some((column.clone(), values.get(ix)?.clone()))
                })
                .collect(),
            RowKey::RowId => Some(vec![(ROW_ID_COLUMN.to_string(), values.first()?.clone())]),
            RowKey::None => None,
        }
    }

    fn start_edit(&mut self, row: usize, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.row_key(row).is_none() {
            self.status = "Read-only here: open a table from the sidebar to edit its cells.".into();
            cx.notify();
            return;
        }
        let value = self.result.rows[row][column + self.hidden_columns()].clone();
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(if value == NULL_MARKER { "" } else { value.as_str() }, window, cx);
            editor.select_all(&Default::default(), window, cx);
            editor
        });
        window.focus(&editor.focus_handle(cx), cx);
        let subscription = cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::Blurred) {
                this.editing = None;
                cx.notify();
            }
        });
        self.editing = Some(CellEdit { row, column, editor, _subscription: subscription });
        cx.notify();
    }

    fn commit_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.editing.take() else { return };
        let value = edit.editor.read(cx).text(cx);
        self.write_cell(edit.row, edit.column, Some(value), cx);
    }

    fn write_cell(&mut self, row: usize, column: usize, value: Option<String>, cx: &mut Context<Self>) {
        let (Some(target), Some(browse), Some(key)) =
            (self.selected.clone(), self.browse.as_ref(), self.row_key(row))
        else {
            return;
        };
        let Some(column_name) = self.result.columns.get(column + self.hidden_columns()).cloned() else { return };
        let sql_text = engine::update_sql(target.engine(), &browse.table, &column_name, value.as_deref(), &key);
        self.query(sql_text, false, cx, |this, result, cx| match result {
            Ok(_) => this.load_page(cx),
            Err(error) => this.status = format!("Not saved: {error:#}"),
        });
    }

    fn set_null(&mut self, cx: &mut Context<Self>) {
        if let Some((row, column)) = self.selected_cell {
            self.write_cell(row, column, None, cx);
        }
    }

    fn add_row(&mut self, cx: &mut Context<Self>) {
        let (Some(target), Some(browse)) = (self.selected.clone(), self.browse.as_ref()) else { return };
        let sql_text = engine::insert_default_sql(target.engine(), &browse.table);
        self.query(sql_text, false, cx, |this, result, cx| match result {
            Ok(_) => {
                if let Some(browse) = this.browse.as_mut() {
                    // Show the last page, where a new row usually lands.
                    let total = browse.total.unwrap_or(0) + 1;
                    browse.options.offset = (total.saturating_sub(1) / PAGE_SIZE) * PAGE_SIZE;
                }
                this.load_page(cx);
            }
            Err(error) => this.status = format!("Not added: {error:#}"),
        });
    }

    fn delete_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((row, _)) = self.selected_cell else {
            self.status = "Click a cell in the row to delete first.".into();
            cx.notify();
            return;
        };
        let (Some(target), Some(browse), Some(key)) =
            (self.selected.clone(), self.browse.as_ref(), self.row_key(row))
        else {
            return;
        };
        let sql_text = engine::delete_sql(target.engine(), &browse.table, &key);
        let detail = key
            .iter()
            .map(|(column, value)| format!("{column} = {value}"))
            .collect::<Vec<_>>()
            .join(", ");
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Delete this row from {}?", browse.table.display()),
            Some(&format!("{detail}\nThis cannot be undone.")),
            &["Delete", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update(cx, |this, cx| {
                this.query(sql_text, false, cx, |this, result, cx| match result {
                    Ok(_) => this.load_page(cx),
                    Err(error) => this.status = format!("Not deleted: {error:#}"),
                })
            })
            .ok();
        })
        .detach();
    }

    fn sort_by(&mut self, column: usize, cx: &mut Context<Self>) {
        let hidden = self.hidden_columns();
        if let Some(browse) = self.browse.as_mut() {
            let Some(name) = self.result.columns.get(column + hidden).cloned() else { return };
            browse.options.order = match &browse.options.order {
                Some((current, false)) if *current == name => Some((name, true)),
                Some((current, true)) if *current == name => None,
                _ => Some((name, false)),
            };
            browse.options.offset = 0;
            self.load_page(cx);
        } else {
            self.sort = match self.sort {
                Some((current, false)) if current == column => Some((column, true)),
                Some((current, true)) if current == column => None,
                _ => Some((column, false)),
            };
            self.recompute_view(cx);
        }
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let text = self.filter.read(cx).text(cx);
        match self.browse.as_mut() {
            Some(browse) => {
                browse.options.filter = text;
                browse.options.offset = 0;
                self.load_page(cx);
            }
            None => self.recompute_view(cx),
        }
    }

    fn page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(browse) = self.browse.as_mut() else { return };
        let offset = browse.options.offset;
        if forward {
            let next = offset + PAGE_SIZE;
            if browse.total.is_some_and(|total| next >= total) {
                return;
            }
            browse.options.offset = next;
        } else {
            browse.options.offset = offset.saturating_sub(PAGE_SIZE);
        }
        self.load_page(cx);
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
        let slot = Arc::new(Mutex::new(None));
        match engine::run(&Target::Sqlite(path.clone()), "PRAGMA user_version = 1;", false, &slot) {
            Ok(_) => {
                self.selected = None;
                self.refresh(cx);
                self.select_target(Target::Sqlite(path.clone()), cx);
                self.status = format!("Created {}. Add tables with CREATE TABLE … above.", path.display());
            }
            Err(error) => self.status = format!("Error: could not create database: {error:#}"),
        }
        cx.notify();
    }

    fn open_in_workspace(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace.open_abs_path(path, OpenOptions::default(), window, cx).detach_and_log_err(cx);
            });
        }
    }

    fn edit_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = engine::connections_file();
        if !path.exists() {
            let created = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|_| std::fs::write(&path, engine::CONNECTIONS_TEMPLATE));
            if let Err(error) = created {
                self.status = format!("Error: could not create {}: {error}", path.display());
                cx.notify();
                return;
            }
        }
        self.status = "Edit connections, save, then press refresh.".into();
        self.open_in_workspace(path, window, cx);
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
            .selected
            .as_ref()
            .map_or_else(|| "database.db".to_string(), |target| self.target_label(target));
        let contents = format!(
            "-- db: {db}\n-- Ctrl+Enter or right-click runs the statement under the cursor (or the selection).\n\n\
             SELECT 1 AS hello;\n"
        );
        if let Err(error) = std::fs::write(&path, contents) {
            self.status = format!("Error: could not create {}: {error}", path.display());
            cx.notify();
            return;
        }
        self.open_in_workspace(path, window, cx);
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let (selected_bg, hover_bg) = (colors.element_selected, colors.element_hover);
        let header = |label: &'static str| Label::new(label).size(LabelSize::Small).color(Color::Muted);
        let icon_button = |id: &'static str, icon: IconName, tooltip: &'static str| {
            IconButton::new(id, icon).icon_size(IconSize::Small).tooltip(Tooltip::text(tooltip))
        };
        let mut list = v_flex()
            .id("zedpp-db-sidebar")
            .w(self.sidebar_width)
            .flex_none()
            .h_full()
            .p_1()
            .gap_0p5()
            .overflow_y_scroll()
            .child(
                h_flex()
                    .justify_between()
                    .child(header("SQLite files"))
                    .child(
                        h_flex()
                            .child(
                                icon_button("zedpp-db-new", IconName::Plus, "New SQLite database in the project root")
                                    .on_click(cx.listener(|this, _, _, cx| this.create_database(cx))),
                            )
                            .child(
                                icon_button(
                                    "zedpp-db-new-query",
                                    IconName::FileCode,
                                    "New query file (.sql) for the selected database",
                                )
                                .on_click(cx.listener(|this, _, window, cx| this.new_query_file(window, cx))),
                            )
                            .child(
                                icon_button("zedpp-db-refresh", IconName::RotateCw, "Refresh")
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                            ),
                    ),
            );
        if self.sqlite_files.is_empty() {
            list = list.child(Label::new("No .db files in this project").size(LabelSize::Small).color(Color::Muted));
        }
        let files: Vec<(Target, IconName)> = self
            .sqlite_files
            .iter()
            .cloned()
            .map(|path| (Target::Sqlite(path), IconName::DatabaseZap))
            .collect();
        let servers: Vec<(Target, IconName)> = self
            .connections
            .iter()
            .cloned()
            .map(|connection| (Target::Server(connection), IconName::Server))
            .collect();
        let add_targets = |mut list: Stateful<Div>, items: Vec<(Target, IconName)>, offset: usize, cx: &mut Context<Self>| {
            for (ix, (target, icon)) in items.into_iter().enumerate() {
                let selected = self.selected.as_ref() == Some(&target);
                let label = self.target_label(&target);
                let click_target = target.clone();
                list = list.child(
                    h_flex()
                        .id(("zedpp-db-target", offset + ix))
                        .gap_1()
                        .px_1()
                        .rounded_sm()
                        .when(selected, |row| row.bg(selected_bg))
                        .hover(|row| row.bg(hover_bg))
                        .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                        .child(Label::new(label).size(LabelSize::Small).truncate())
                        .on_click(cx.listener(move |this, _, _, cx| this.select_target(click_target.clone(), cx))),
                );
                if selected {
                    for (table_ix, table) in self.tables.iter().enumerate() {
                        let open = self.browse.as_ref().is_some_and(|browse| &browse.table == table);
                        let table = table.clone();
                        list = list.child(
                            h_flex()
                                .id(("zedpp-db-table", table_ix))
                                .gap_1()
                                .pl_4()
                                .rounded_sm()
                                .when(open, |row| row.bg(selected_bg))
                                .hover(|row| row.bg(hover_bg))
                                .child(Icon::new(IconName::Table).size(IconSize::Small).color(Color::Muted))
                                .child(Label::new(table.display()).size(LabelSize::Small).truncate())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_table(table.clone(), window, cx)
                                })),
                        );
                    }
                }
            }
            list
        };
        list = add_targets(list, files, 0, cx);
        list = list.child(
            h_flex()
                .pt_2()
                .justify_between()
                .child(header("Connections (MySQL, Postgres)"))
                .child(
                    icon_button("zedpp-db-connections", IconName::Plus, "Add or edit connections")
                        .on_click(cx.listener(|this, _, window, cx| this.edit_connections(window, cx))),
                ),
        );
        if self.connections.is_empty() {
            list = list.child(Label::new("None yet: + to add one").size(LabelSize::Small).color(Color::Muted));
        }
        add_targets(list, servers, 10_000, cx)
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().colors().border;
        let mut bar = h_flex().gap_1().px_1().py_0p5().border_b_1().border_color(border);
        let editable = self.browse.as_ref().is_some_and(|browse| browse.key != RowKey::None);
        if let Some(browse) = &self.browse {
            bar = bar
                .child(Label::new(browse.table.display()).size(LabelSize::Small).weight(FontWeight::BOLD))
                .child(
                    IconButton::new("zedpp-db-add-row", IconName::Plus)
                        .icon_size(IconSize::Small)
                        .disabled(!editable)
                        .tooltip(Tooltip::text("Add a row (with default values)"))
                        .on_click(cx.listener(|this, _, _, cx| this.add_row(cx))),
                )
                .child(
                    IconButton::new("zedpp-db-delete-row", IconName::Trash)
                        .icon_size(IconSize::Small)
                        .disabled(!editable)
                        .tooltip(Tooltip::text("Delete the selected cell's row"))
                        .on_click(cx.listener(|this, _, window, cx| this.delete_row(window, cx))),
                )
                .child(
                    Button::new("zedpp-db-set-null", "NULL")
                        .label_size(LabelSize::Small)
                        .disabled(!editable)
                        .tooltip(Tooltip::text("Set the selected cell to NULL"))
                        .on_click(cx.listener(|this, _, _, cx| this.set_null(cx))),
                );
        }
        bar = bar.child(
            div()
                .flex_1()
                .min_w(px(120.))
                .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.apply_filter(cx)))
                .child(self.filter.clone()),
        );
        if let Some(browse) = &self.browse {
            let first = browse.options.offset + usize::from(!self.result.rows.is_empty());
            let last = browse.options.offset + self.result.rows.len();
            let range = match browse.total {
                Some(total) => format!("{first}–{last} of {total}"),
                None => format!("{first}–{last}"),
            };
            bar = bar
                .child(
                    IconButton::new("zedpp-db-prev", IconName::ChevronLeft)
                        .icon_size(IconSize::Small)
                        .disabled(browse.options.offset == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.page(false, cx))),
                )
                .child(Label::new(range).size(LabelSize::Small).color(Color::Muted))
                .child(
                    IconButton::new("zedpp-db-next", IconName::ChevronRight)
                        .icon_size(IconSize::Small)
                        .disabled(browse.total.is_some_and(|total| last >= total))
                        .on_click(cx.listener(|this, _, _, cx| this.page(true, cx))),
                );
        } else if !self.result.columns.is_empty() {
            bar = bar.child(
                Label::new(format!("{} of {} rows", self.view_rows.len(), self.result.rows.len()))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );
        }
        bar
    }

    fn render_grid(&self, cx: &mut Context<Self>) -> AnyElement {
        let hidden = self.hidden_columns();
        let display_columns = self.result.columns.len().saturating_sub(hidden);
        let cols = display_columns + 1;
        if display_columns == 0 || self.column_widths.read(cx).cols() != cols {
            return div().into_any_element();
        }
        let order = match &self.browse {
            Some(browse) => browse.options.order.as_ref().and_then(|(name, descending)| {
                let ix = self.result.columns.iter().position(|column| column == name)?;
                Some((ix.checked_sub(hidden)?, *descending))
            }),
            None => self.sort,
        };
        let mut header = vec![Label::new("#").size(LabelSize::Small).color(Color::Muted).into_any_element()];
        for (column, name) in self.result.columns.iter().skip(hidden).enumerate() {
            let arrow = match order {
                Some((sorted, false)) if sorted == column => " ▲",
                Some((sorted, true)) if sorted == column => " ▼",
                _ => "",
            };
            header.push(
                div()
                    .id(("zedpp-db-head", column))
                    .w_full()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.sort_by(column, cx)))
                    .child(
                        Label::new(format!("{name}{arrow}"))
                            .size(LabelSize::Small)
                            .weight(FontWeight::BOLD)
                            .single_line()
                            .truncate(),
                    )
                    .into_any_element(),
            );
        }
        let row_offset = self.browse.as_ref().map_or(0, |browse| browse.options.offset);
        let selected_bg = cx.theme().colors().element_selected;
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
                        self.view_rows.len(),
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .map(|display_ix| this.render_row(display_ix, row_offset, hidden, selected_bg, cx))
                                .collect()
                        }),
                    ),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        display_ix: usize,
        row_offset: usize,
        hidden: usize,
        selected_bg: gpui::Hsla,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let row = self.view_rows[display_ix];
        let number = Label::new((row_offset + display_ix + 1).to_string())
            .size(LabelSize::Small)
            .color(Color::Muted)
            .into_any_element();
        let mut cells = vec![number];
        for (column, value) in self.result.rows[row].iter().skip(hidden).enumerate() {
            let editing = self
                .editing
                .as_ref()
                .filter(|edit| edit.row == row && edit.column == column)
                .map(|edit| edit.editor.clone());
            let selected = self.selected_cell == Some((row, column));
            let null = value == NULL_MARKER;
            let content = match editing {
                Some(editor) => div()
                    .w_full()
                    .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.commit_edit(cx)))
                    .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| {
                        this.editing = None;
                        cx.notify();
                    }))
                    .on_action(cx.listener(|this, _: &editor::actions::Cancel, _, cx| {
                        this.editing = None;
                        cx.notify();
                    }))
                    .child(editor)
                    .into_any_element(),
                None => Label::new(if null { "NULL".to_string() } else { value.clone() })
                    .size(LabelSize::Small)
                    .when(null, |label| label.color(Color::Disabled).italic())
                    .single_line()
                    .truncate()
                    .into_any_element(),
            };
            cells.push(
                div()
                    .id(("zedpp-db-cell", row * 4096 + column))
                    .w_full()
                    .when(selected, |cell| cell.bg(selected_bg))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.selected_cell = Some((row, column));
                        if event.click_count() >= 2 {
                            this.start_edit(row, column, window, cx);
                        }
                        cx.notify();
                    }))
                    .child(content)
                    .into_any_element(),
            );
        }
        cells
    }
}

impl Render for DatabasePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let (border, handle_hover) = (colors.border, colors.border_focused);
        let status_color = if self.status.starts_with("Error") || self.status.starts_with("Not ") {
            Color::Error
        } else {
            Color::Muted
        };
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
                    .border_l_1()
                    .border_color(border)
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
                            .child(
                                div()
                                    .flex_1()
                                    .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                                        this.run_query(window, cx)
                                    }))
                                    .child(self.query.clone()),
                            )
                            .when(self.running, |row| {
                                row.child(
                                    Button::new("zedpp-db-cancel", "Cancel")
                                        .style(ButtonStyle::Tinted(ui::TintColor::Error))
                                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                                )
                            })
                            .child(
                                Button::new("zedpp-db-run", "Run")
                                    .style(ButtonStyle::Filled)
                                    .on_click(cx.listener(|this, _, window, cx| this.run_query(window, cx))),
                            ),
                    )
                    .child(self.render_toolbar(cx))
                    .child(
                        div()
                            .px_1()
                            .child(Label::new(self.status.clone()).size(LabelSize::Small).color(status_color)),
                    )
                    .child(self.render_grid(cx)),
            )
    }
}

impl Focusable for DatabasePanel {
    // Focusing the panel puts the cursor in the SQL box, so you can type right away.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.editing {
            Some(edit) => edit.editor.focus_handle(cx),
            None => self.query.focus_handle(cx),
        }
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
            DockPosition::Bottom => px(360.),
            _ => px(520.),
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
    fn sorts_numbers_numerically_and_nulls_first() {
        let mut values = vec!["10", "9", NULL_MARKER, "abc", "-1"];
        values.sort_by(|a, b| compare_cells(a, b));
        assert_eq!(values, vec![NULL_MARKER, "-1", "9", "10", "abc"]);
    }
}
