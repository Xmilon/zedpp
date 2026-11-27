//! Database engines behind the panel. Each talks to the engine's own command-line client
//! (`sqlite3`, `psql`, `mysql`/`mariadb`), so Zed++ needs no database drivers compiled in, and
//! passwords stay where those clients already look (`~/.pgpass`, `~/.my.cnf`) or in an env var.
//!
//! Server connections live in `~/.config/zed/zedpp/connections.json`:
//! ```jsonc
//! [
//!   { "name": "Local MySQL", "engine": "mysql", "host": "127.0.0.1", "port": 3306, "user": "root", "database": "shop" },
//!   { "name": "Local Postgres", "engine": "postgres", "url": "postgresql://postgres@localhost/postgres",
//!     "password_env": "PGPASS_LOCAL" }
//! ]
//! ```

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, bail};
use serde::Deserialize;

use crate::sql;

/// What the clients print for NULL, so the grid can tell NULL from an empty string.
pub const NULL_MARKER: &str = "\u{2400}";
/// Hidden first column that identifies rows of tables without a primary key.
pub const ROW_ID_COLUMN: &str = "__zedpp_rowid";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Sqlite,
    Mysql,
    #[serde(alias = "postgresql", alias = "pg")]
    Postgres,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ServerConnection {
    pub name: String,
    pub engine: Engine,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub database: Option<String>,
    /// Postgres only: a full `postgresql://` URL instead of host/port/user/database.
    pub url: Option<String>,
    /// Name of an environment variable holding the password (never the password itself).
    pub password_env: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Sqlite(PathBuf),
    Server(ServerConnection),
}

impl Target {
    pub fn engine(&self) -> Engine {
        match self {
            Target::Sqlite(_) => Engine::Sqlite,
            Target::Server(connection) => connection.engine,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRef {
    pub schema: Option<String>,
    pub name: String,
}

impl TableRef {
    pub fn display(&self) -> String {
        match self.schema.as_deref() {
            None | Some("public") => self.name.clone(),
            Some(schema) => format!("{schema}.{}", self.name),
        }
    }
}

/// How rows of a table are identified for UPDATE/DELETE.
#[derive(Clone, Debug, PartialEq)]
pub enum RowKey {
    PrimaryKey(Vec<String>),
    /// SQLite rowid / Postgres ctid, selected as the hidden [`ROW_ID_COLUMN`].
    RowId,
    /// No way to address single rows: the grid is read-only.
    None,
}

pub fn connections_file() -> PathBuf {
    paths::config_dir().join("zedpp").join("connections.json")
}

pub const CONNECTIONS_TEMPLATE: &str = r#"// Zed++ database connections (MySQL/MariaDB and Postgres). SQLite files in the project
// show up on their own. Passwords are not stored here: use ~/.my.cnf or ~/.pgpass, or
// "password_env": "NAME_OF_AN_ENV_VAR". Needs the `mariadb-clients` / `postgresql-libs` packages.
[
  // { "name": "Local MySQL", "engine": "mysql", "host": "127.0.0.1", "port": 3306, "user": "root", "database": "" },
  // { "name": "Local Postgres", "engine": "postgres", "url": "postgresql://postgres@localhost:5432/postgres" },
]
"#;

pub fn load_connections() -> anyhow::Result<Vec<ServerConnection>> {
    let path = connections_file();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path)?;
    serde_json_lenient::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
}

pub fn quote_identifier(engine: Engine, name: &str) -> String {
    match engine {
        Engine::Mysql => format!("`{}`", name.replace('`', "``")),
        Engine::Sqlite | Engine::Postgres => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

pub fn quote_literal(engine: Engine, value: &str) -> String {
    match engine {
        Engine::Mysql => format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''")),
        Engine::Sqlite | Engine::Postgres => format!("'{}'", value.replace('\'', "''")),
    }
}

pub fn qualified(engine: Engine, table: &TableRef) -> String {
    match &table.schema {
        Some(schema) => format!("{}.{}", quote_identifier(engine, schema), quote_identifier(engine, &table.name)),
        None => quote_identifier(engine, &table.name),
    }
}

fn find_program(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    names.iter().find_map(|name| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

/// Runs `sql` and returns the result of its last statement (earlier results are discarded so
/// several SELECTs never mix in the grid). The running client's pid is kept in `pid_slot` so
/// the query can be cancelled.
pub fn run(target: &Target, sql_text: &str, readonly: bool, pid_slot: &Arc<Mutex<Option<u32>>>) -> anyhow::Result<QueryResult> {
    let statements = sql::statements(sql_text);
    let (mut command, script) = match target {
        Target::Sqlite(path) => {
            let mut command = Command::new("sqlite3");
            command.args(["-header", "-ascii", "-bail", "-nullvalue", NULL_MARKER]);
            if readonly {
                command.arg("-readonly");
            }
            command.arg(path);
            (command, last_result_script(&statements, ".output /dev/null", ".output stdout"))
        }
        Target::Server(connection) => match connection.engine {
            Engine::Postgres => (postgres_command(connection, readonly)?, last_result_script(&statements, "\\o /dev/null", "\\o")),
            Engine::Mysql => (mysql_command(connection, readonly)?, format!("{}\n", statements.join("\n"))),
            Engine::Sqlite => bail!("connection {:?}: SQLite files are opened from the project, not connections.json", connection.name),
        },
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not start {:?}", command.get_program()))?;
    let pid = child.id();
    *pid_slot.lock().unwrap() = Some(pid);
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // Written from a thread so a big script and a big result cannot block each other.
    let writer = std::thread::spawn(move || stdin.write_all(script.as_bytes()));
    let output = child.wait_with_output();
    // `cancel` takes our pid out of the slot (sqlite3 traps SIGTERM, so the exit status
    // cannot tell). Another query may own the slot by now; leave its pid alone.
    let cancelled = {
        let mut slot = pid_slot.lock().unwrap();
        let ours = *slot == Some(pid);
        if ours {
            *slot = None;
        }
        !ours
    };
    let output = output?;
    writer.join().map_err(|_| anyhow::anyhow!("query input thread panicked"))?.ok();
    if cancelled {
        bail!("Cancelled.");
    }
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(match target.engine() {
        Engine::Mysql => parse_mysql_xml(&text),
        Engine::Sqlite | Engine::Postgres => parse_separated(&text),
    })
}

/// Cancels the query whose client pid is in `pid_slot`.
pub fn cancel(pid_slot: &Arc<Mutex<Option<u32>>>) {
    if let Some(pid) = pid_slot.lock().unwrap().take() {
        // SAFETY: plain kill(2) on a child process we started.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
}

fn last_result_script(statements: &[&str], output_off: &str, output_on: &str) -> String {
    // The CLI clients only run a statement once it is terminated.
    let terminated: Vec<String> = statements
        .iter()
        .map(|statement| if statement.ends_with(';') { statement.to_string() } else { format!("{statement}\n;") })
        .collect();
    let statements: Vec<&str> = terminated.iter().map(String::as_str).collect();
    match statements.split_last() {
        Some((last, rest)) if !rest.is_empty() => {
            format!("{output_off}\n{}\n{output_on}\n{last}\n", rest.join("\n"))
        }
        Some((last, _)) => format!("{last}\n"),
        None => String::new(),
    }
}

fn postgres_command(connection: &ServerConnection, readonly: bool) -> anyhow::Result<Command> {
    let program = find_program(&["psql"]).context("Postgres needs psql: sudo pacman -S postgresql-libs")?;
    let mut command = Command::new(program);
    command.args(["-X", "-q", "-A", "-F", "\u{1f}", "-R", "\u{1e}", "-P", "footer=off", "-v", "ON_ERROR_STOP=1"]);
    command.args(["-P", &format!("null={NULL_MARKER}")]);
    let target = match &connection.url {
        Some(url) => url.clone(),
        None => {
            let mut parts = Vec::new();
            if let Some(host) = &connection.host {
                parts.push(format!("host={host}"));
            }
            if let Some(port) = connection.port {
                parts.push(format!("port={port}"));
            }
            if let Some(user) = &connection.user {
                parts.push(format!("user={user}"));
            }
            if let Some(database) = connection.database.as_ref().filter(|database| !database.is_empty()) {
                parts.push(format!("dbname={database}"));
            }
            parts.join(" ")
        }
    };
    command.args(["-d", &target]);
    if let Some(password) = password(connection) {
        command.env("PGPASSWORD", password);
    }
    if readonly {
        command.env("PGOPTIONS", "-c default_transaction_read_only=on");
    }
    Ok(command)
}

fn mysql_command(connection: &ServerConnection, readonly: bool) -> anyhow::Result<Command> {
    let program = find_program(&["mariadb", "mysql"]).context("MySQL needs a client: sudo pacman -S mariadb-clients")?;
    let mut command = Command::new(program);
    command.args(["--xml", "--batch"]);
    if let Some(host) = &connection.host {
        command.args(["-h", host]);
    }
    if let Some(port) = connection.port {
        command.args(["-P", &port.to_string()]);
    }
    if let Some(user) = &connection.user {
        command.args(["-u", user]);
    }
    if readonly {
        command.arg("--init-command=SET SESSION TRANSACTION READ ONLY");
    }
    if let Some(database) = connection.database.as_ref().filter(|database| !database.is_empty()) {
        command.arg(database);
    }
    if let Some(password) = password(connection) {
        command.env("MYSQL_PWD", password);
    }
    Ok(command)
}

fn password(connection: &ServerConnection) -> Option<String> {
    std::env::var(connection.password_env.as_ref()?).ok()
}

/// `sqlite3 -ascii -header` / `psql -A -F US -R RS`: fields split by 0x1F, rows by 0x1E.
pub fn parse_separated(text: &str) -> QueryResult {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut records = text
        .split('\u{1e}')
        .filter(|record| !record.is_empty())
        .map(|record| record.split('\u{1f}').map(str::to_string).collect::<Vec<_>>());
    QueryResult {
        columns: records.next().unwrap_or_default(),
        rows: records.collect(),
    }
}

/// The last `<resultset>` of `mysql --xml` output.
// shortcut: an empty result set carries no column names in MySQL's XML, so it shows as "0 rows"
pub fn parse_mysql_xml(text: &str) -> QueryResult {
    let Some(start) = text.rfind("<resultset") else { return QueryResult::default() };
    let body = &text[start..];
    let mut result = QueryResult::default();
    for row in body.split("<row>").skip(1) {
        let row = row.split("</row>").next().unwrap_or_default();
        let mut values = Vec::new();
        let mut names = Vec::new();
        for field in row.split("<field").skip(1) {
            let name = field
                .split_once("name=\"")
                .and_then(|(_, rest)| rest.split_once('"'))
                .map(|(name, _)| unescape_xml(name))
                .unwrap_or_default();
            let tag_end = field.find('>').unwrap_or(field.len());
            let tag = &field[..tag_end];
            let value = if tag.contains("xsi:nil=\"true\"") {
                NULL_MARKER.to_string()
            } else if tag.ends_with('/') {
                String::new()
            } else {
                unescape_xml(field[tag_end + 1..].split("</field>").next().unwrap_or_default())
            };
            names.push(name);
            values.push(value);
        }
        if result.columns.is_empty() {
            result.columns = names;
        }
        result.rows.push(values);
    }
    result
}

fn unescape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        let Some(semi) = after.find(';') else {
            out.push_str(after);
            return out;
        };
        let entity = &after[1..semi];
        let decoded = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => out.push_str(&after[..=semi]),
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

pub fn list_tables_sql(target: &Target) -> String {
    match target {
        Target::Sqlite(_) => "SELECT NULL, name FROM sqlite_schema WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name;".into(),
        Target::Server(connection) => match connection.engine {
            Engine::Postgres => "SELECT table_schema, table_name FROM information_schema.tables \
                WHERE table_schema NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2;"
                .into(),
            _ => {
                let only_current = connection.database.as_ref().is_some_and(|database| !database.is_empty());
                format!(
                    "SELECT table_schema, table_name FROM information_schema.tables \
                     WHERE table_schema NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys'){} ORDER BY 1, 2;",
                    if only_current { " AND table_schema = DATABASE()" } else { "" }
                )
            }
        },
    }
}

pub fn tables_from(result: &QueryResult, target: &Target) -> Vec<TableRef> {
    let hide_schema = matches!(target, Target::Server(connection)
        if connection.engine == Engine::Mysql && connection.database.as_ref().is_some_and(|database| !database.is_empty()));
    result
        .rows
        .iter()
        .filter_map(|row| {
            let schema = row.first().filter(|schema| !schema.is_empty() && *schema != NULL_MARKER).cloned();
            Some(TableRef {
                schema: if hide_schema { None } else { schema },
                name: row.get(1)?.clone(),
            })
        })
        .collect()
}

pub fn primary_key_sql(engine: Engine, table: &TableRef) -> String {
    match engine {
        Engine::Sqlite => format!(
            "SELECT name FROM pragma_table_info({}) WHERE pk > 0 ORDER BY pk;",
            quote_literal(engine, &table.name)
        ),
        Engine::Postgres => format!(
            "SELECT a.attname FROM pg_index i JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey) \
             WHERE i.indrelid = {}::regclass AND i.indisprimary ORDER BY array_position(i.indkey, a.attnum);",
            quote_literal(engine, &qualified(engine, table))
        ),
        Engine::Mysql => format!(
            "SELECT column_name FROM information_schema.key_column_usage WHERE table_schema = {} \
             AND table_name = {} AND constraint_name = 'PRIMARY' ORDER BY ordinal_position;",
            table.schema.as_deref().map_or("DATABASE()".to_string(), |schema| quote_literal(engine, schema)),
            quote_literal(engine, &table.name)
        ),
    }
}

pub fn row_key_from(engine: Engine, primary_key: &QueryResult) -> RowKey {
    let columns: Vec<String> = primary_key.rows.iter().filter_map(|row| row.first().cloned()).collect();
    match (columns.is_empty(), engine) {
        (false, _) => RowKey::PrimaryKey(columns),
        (true, Engine::Sqlite | Engine::Postgres) => RowKey::RowId,
        (true, Engine::Mysql) => RowKey::None,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrowseOptions {
    /// SQL condition typed by the user, without `WHERE`.
    pub filter: String,
    /// Column name and descending flag.
    pub order: Option<(String, bool)>,
    pub limit: usize,
    pub offset: usize,
}

pub fn browse_sql(engine: Engine, table: &TableRef, key: &RowKey, options: &BrowseOptions) -> String {
    let row_id = match (key, engine) {
        (RowKey::RowId, Engine::Sqlite) => format!("rowid AS {}, ", quote_identifier(engine, ROW_ID_COLUMN)),
        (RowKey::RowId, Engine::Postgres) => format!("ctid::text AS {}, ", quote_identifier(engine, ROW_ID_COLUMN)),
        _ => String::new(),
    };
    let mut sql = format!("SELECT {row_id}* FROM {}", qualified(engine, table));
    if !options.filter.trim().is_empty() {
        sql.push_str(&format!(" WHERE {}", options.filter.trim()));
    }
    if let Some((column, descending)) = &options.order {
        sql.push_str(&format!(" ORDER BY {}{}", quote_identifier(engine, column), if *descending { " DESC" } else { "" }));
    }
    sql.push_str(&format!(" LIMIT {} OFFSET {};", options.limit, options.offset));
    sql
}

pub fn count_sql(engine: Engine, table: &TableRef, filter: &str) -> String {
    let mut sql = format!("SELECT COUNT(*) FROM {}", qualified(engine, table));
    if !filter.trim().is_empty() {
        sql.push_str(&format!(" WHERE {}", filter.trim()));
    }
    sql.push(';');
    sql
}

/// `column = value` pairs that identify one row; values as shown in the grid.
fn where_row(engine: Engine, key: &[(String, String)]) -> String {
    key.iter()
        .map(|(column, value)| {
            if column == ROW_ID_COLUMN {
                match engine {
                    Engine::Postgres => format!("ctid = {}::tid", quote_literal(engine, value)),
                    _ => format!("rowid = {}", quote_literal(engine, value)),
                }
            } else if value == NULL_MARKER {
                format!("{} IS NULL", quote_identifier(engine, column))
            } else {
                format!("{} = {}", quote_identifier(engine, column), quote_literal(engine, value))
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// `value: None` sets NULL. Values are sent as text literals; the engines convert them to the
/// column type (numbers, dates, ...).
pub fn update_sql(engine: Engine, table: &TableRef, column: &str, value: Option<&str>, key: &[(String, String)]) -> String {
    format!(
        "UPDATE {} SET {} = {} WHERE {};",
        qualified(engine, table),
        quote_identifier(engine, column),
        value.map_or("NULL".to_string(), |value| quote_literal(engine, value)),
        where_row(engine, key)
    )
}

pub fn delete_sql(engine: Engine, table: &TableRef, key: &[(String, String)]) -> String {
    format!("DELETE FROM {} WHERE {};", qualified(engine, table), where_row(engine, key))
}

pub fn insert_default_sql(engine: Engine, table: &TableRef) -> String {
    match engine {
        Engine::Mysql => format!("INSERT INTO {} () VALUES ();", qualified(engine, table)),
        _ => format!("INSERT INTO {} DEFAULT VALUES;", qualified(engine, table)),
    }
}

pub fn find_sqlite_files(root: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", "build", ".venv", "__pycache__"];
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if depth > 0 && !SKIP_DIRS.contains(&name.as_ref()) {
                find_sqlite_files(&path, depth - 1, found);
            }
        } else if name.ends_with(".db") || name.ends_with(".sqlite") || name.ends_with(".sqlite3") {
            found.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("zedpp-engine-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("t.db");
        let _ = std::fs::remove_file(&db);
        (dir, db)
    }

    #[test]
    fn sqlite_runs_scripts_and_quotes_safely() {
        let (dir, db) = temp_db("basic");
        let target = Target::Sqlite(db);
        let slot = Arc::new(Mutex::new(None));
        run(&target, "CREATE TABLE \"we\"\"ird\" (a, b); INSERT INTO \"we\"\"ird\" VALUES ('x;y', NULL), ('line\nbreak', 2);", false, &slot).unwrap();
        let table = TableRef { schema: None, name: "we\"ird".into() };
        let result = run(&target, &format!("SELECT 'noise'; SELECT * FROM {}", qualified(Engine::Sqlite, &table)), true, &slot).unwrap();
        assert_eq!(result.columns, vec!["a", "b"]);
        assert_eq!(result.rows, vec![vec!["x;y".to_string(), NULL_MARKER.to_string()], vec!["line\nbreak".to_string(), "2".to_string()]]);
        assert!(run(&target, "SELECT nope FROM missing", true, &slot).is_err());
        assert!(run(&target, "DELETE FROM \"we\"\"ird\"", true, &slot).is_err(), "readonly must refuse writes");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sqlite_editing_round_trip() {
        let (dir, db) = temp_db("edit");
        let target = Target::Sqlite(db);
        let slot = Arc::new(Mutex::new(None));
        run(&target, "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT); CREATE TABLE notes (body TEXT); \
            INSERT INTO users VALUES (1, 'Ada'), (2, 'Linus'); INSERT INTO notes VALUES ('a'), ('b');", false, &slot).unwrap();
        let users = TableRef { schema: None, name: "users".into() };
        let notes = TableRef { schema: None, name: "notes".into() };
        let key = row_key_from(Engine::Sqlite, &run(&target, &primary_key_sql(Engine::Sqlite, &users), true, &slot).unwrap());
        assert_eq!(key, RowKey::PrimaryKey(vec!["id".into()]));
        let notes_key = row_key_from(Engine::Sqlite, &run(&target, &primary_key_sql(Engine::Sqlite, &notes), true, &slot).unwrap());
        assert_eq!(notes_key, RowKey::RowId);

        run(&target, &update_sql(Engine::Sqlite, &users, "name", Some("O'Brien"), &[("id".into(), "2".into())]), false, &slot).unwrap();
        run(&target, &update_sql(Engine::Sqlite, &users, "name", None, &[("id".into(), "1".into())]), false, &slot).unwrap();
        let options = BrowseOptions { order: Some(("id".into(), true)), limit: 10, ..Default::default() };
        let page = run(&target, &browse_sql(Engine::Sqlite, &users, &key, &options), true, &slot).unwrap();
        assert_eq!(page.rows, vec![vec!["2".to_string(), "O'Brien".to_string()], vec!["1".to_string(), NULL_MARKER.to_string()]]);

        let notes_page = run(&target, &browse_sql(Engine::Sqlite, &notes, &notes_key, &BrowseOptions { limit: 10, ..Default::default() }), true, &slot).unwrap();
        assert_eq!(notes_page.columns, vec![ROW_ID_COLUMN, "body"]);
        let first_rowid = notes_page.rows[0][0].clone();
        run(&target, &delete_sql(Engine::Sqlite, &notes, &[(ROW_ID_COLUMN.into(), first_rowid)]), false, &slot).unwrap();
        run(&target, &insert_default_sql(Engine::Sqlite, &notes), false, &slot).unwrap();
        let count = run(&target, &count_sql(Engine::Sqlite, &notes, "body IS NULL"), true, &slot).unwrap();
        assert_eq!(count.rows, vec![vec!["1".to_string()]]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancel_stops_a_running_query() {
        let (dir, db) = temp_db("cancel");
        let target = Target::Sqlite(db);
        let slot = Arc::new(Mutex::new(None));
        run(&target, "CREATE TABLE t(a);", false, &slot).unwrap();
        let worker_slot = slot.clone();
        let worker = std::thread::spawn(move || {
            run(&target, "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c;", true, &worker_slot)
        });
        while slot.lock().unwrap().is_none() {
            assert!(!worker.is_finished(), "query ended before it could be cancelled: {:?}", worker.join().unwrap());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        cancel(&slot);
        let error = worker.join().unwrap().unwrap_err();
        assert_eq!(error.to_string(), "Cancelled.");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_mysql_xml_and_postgres_output() {
        let xml = r#"<?xml version="1.0"?>
<resultset statement="SELECT 1" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <row><field name="noise">1</field></row>
</resultset>
<resultset statement="SELECT * FROM t" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <row>
	<field name="id">1</field>
	<field name="note">a &lt;b&gt; &amp; &#233;</field>
	<field name="empty"></field>
	<field name="gone" xsi:nil="true" />
  </row>
</resultset>
"#;
        let result = parse_mysql_xml(xml);
        assert_eq!(result.columns, vec!["id", "note", "empty", "gone"]);
        assert_eq!(result.rows, vec![vec!["1".to_string(), "a <b> & é".to_string(), String::new(), NULL_MARKER.to_string()]]);
        let psql = "id\u{1f}name\u{1e}1\u{1f}Ada\u{1e}2\u{1f}\u{2400}\n";
        assert_eq!(parse_separated(psql).rows, vec![vec!["1".to_string(), "Ada".to_string()], vec!["2".to_string(), NULL_MARKER.to_string()]]);
    }

    #[test]
    fn builds_server_sql() {
        let table = TableRef { schema: Some("shop".into()), name: "or`ders".into() };
        assert_eq!(qualified(Engine::Mysql, &table), "`shop`.`or``ders`");
        assert_eq!(quote_literal(Engine::Mysql, "a\\'b"), "'a\\\\''b'");
        assert_eq!(
            update_sql(Engine::Postgres, &TableRef { schema: Some("public".into()), name: "t".into() }, "c", Some("x"), &[(ROW_ID_COLUMN.into(), "(0,1)".into())]),
            "UPDATE \"public\".\"t\" SET \"c\" = 'x' WHERE ctid = '(0,1)'::tid;"
        );
        assert_eq!(insert_default_sql(Engine::Mysql, &table), "INSERT INTO `shop`.`or``ders` () VALUES ();");
        let connections: Vec<ServerConnection> = serde_json_lenient::from_str(CONNECTIONS_TEMPLATE).unwrap();
        assert!(connections.is_empty());
        let parsed: Vec<ServerConnection> = serde_json_lenient::from_str(
            r#"[{ "name": "pg", "engine": "postgresql", "url": "postgresql://x@y/z" }, // c
               { "name": "my", "engine": "mysql", "host": "127.0.0.1", "port": 3306 }]"#,
        )
        .unwrap();
        assert_eq!(parsed[0].engine, Engine::Postgres);
        assert_eq!(parsed[1].port, Some(3306));
    }
}
