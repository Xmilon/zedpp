//! IntelliJ-style run widget in the title bar: a green `▶ <option>` button, a `▾` menu with every
//! option, and a red stop button while a task runs.
//!
//! Options, grouped in the menu:
//! - **Project**: detected from the files around the active one (Minecraft Gradle mods,
//!   Sunrise mods, plain Gradle), see `contributions::project_options`.
//! - **Add-ons**: `"run"` entries from add-on manifests whose `when` matches.
//! - **This file**: built-in actions (e.g. SQL) and tasks whose tag or name fits the file type.
//! - **Other tasks**: every remaining task, so nothing is ever unreachable.
//!
//! Picking an option runs it and makes it the default for the big button.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{Action, Anchor, App, Subscription, Task, WeakEntity};
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use title_bar::TitleBar;
use ui::{ContextMenu, PopoverMenu, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{SaveIntent, Workspace};
use task::TaskTemplate;
use zed_actions::Spawn;

use crate::contributions::{self, Contribution, FileContext};
use crate::database;

#[derive(Clone)]
enum RunOption {
    /// A task from tasks.json / add-ons, spawned by name so it resolves with the current cursor.
    Task(SharedString),
    /// A built-in action, e.g. the Database panel's "run statement".
    Action(SharedString, fn() -> Box<dyn Action>),
    /// A command from project detection or an add-on's `"run"` list.
    Command(Contribution),
    /// A built-in command for the active file: the buffer is saved first.
    File(Contribution),
}

impl RunOption {
    fn label(&self) -> SharedString {
        match self {
            RunOption::Task(label) | RunOption::Action(label, _) => label.clone(),
            RunOption::Command(contribution) | RunOption::File(contribution) => contribution.label(),
        }
    }

    fn run(&self, workspace: &WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
        match self {
            RunOption::Task(label) => window.dispatch_action(
                Box::new(Spawn::ByName {
                    task_name: label.to_string(),
                    reveal_target: None,
                }),
                cx,
            ),
            RunOption::Action(_, make) => window.dispatch_action(make(), cx),
            RunOption::Command(contribution) => {
                let template = contribution.template.clone();
                workspace
                    .update(cx, |workspace, cx| contributions::spawn(workspace, template, window, cx))
                    .ok();
            }
            RunOption::File(contribution) => {
                let template = contribution.template.clone();
                workspace
                    .update(cx, |workspace, cx| {
                        let save = workspace.save_active_item(SaveIntent::Save, window, cx);
                        cx.spawn_in(window, async move |workspace, cx| {
                            save.await.log_err();
                            workspace
                                .update_in(cx, |workspace, window, cx| {
                                    contributions::spawn(workspace, template, window, cx)
                                })
                                .log_err();
                        })
                        .detach();
                    })
                    .ok();
            }
        }
    }
}

#[derive(Default)]
struct Markers {
    cmake_root: Option<PathBuf>,
    cmake_target: Option<String>,
    cargo_root: Option<PathBuf>,
}

impl Markers {
    /// Walks up from the file itself, not the project root: a scratch or loose file must not
    /// pick up the open project's build system.
    fn detect(path: &Path) -> Self {
        let file_name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let mut markers = Self::default();
        for directory in path.ancestors().skip(1) {
            if let Ok(text) = std::fs::read_to_string(directory.join("CMakeLists.txt")) {
                // shortcut: the file counts as part of the project when a CMakeLists.txt names it,
                // not real target parsing; the topmost CMakeLists.txt above it is the root.
                if markers.cmake_root.is_some() || text.contains(&file_name) {
                    markers.cmake_target = cmake_project_name(&text);
                    markers.cmake_root = Some(directory.to_path_buf());
                }
            }
            if markers.cargo_root.is_none() && directory.join("Cargo.toml").exists() {
                markers.cargo_root = Some(directory.to_path_buf());
            }
        }
        markers
    }
}

fn cmake_project_name(text: &str) -> Option<String> {
    let lowered = text.to_lowercase();
    let start = lowered.find("project(")? + "project(".len();
    let name = text.get(start..)?.split(|character: char| character.is_whitespace() || character == ')').next()?;
    (!name.is_empty() && !name.contains('$')).then(|| name.to_string())
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

fn is_cpp_family(extension: &str) -> bool {
    matches!(extension, "cpp" | "cc" | "cxx" | "c" )
}

/// Shell command and working directory that build `file`, if its type is supported.
fn build_command(extension: &str, file: &Path, markers: &Markers) -> Option<(String, PathBuf)> {
    let directory = file.parent()?;
    if is_cpp_family(extension)
        && let Some(root) = &markers.cmake_root
    {
        let (root_text, build_text) = (shell_quote(root), shell_quote(&root.join("build")));
        return Some((
            format!("cmake -S {root_text} -B {build_text} && cmake --build {build_text}"),
            root.clone(),
        ));
    }
    if extension == "rs"
        && let Some(root) = &markers.cargo_root
    {
        return Some(("cargo build".to_string(), root.clone()));
    }
    let source = shell_quote(file);
    let build_directory = directory.join("build");
    let output = shell_quote(&build_directory.join(file.file_stem()?));
    let prepare = format!("mkdir -p {}", shell_quote(&build_directory));
    let command = match extension {
        "cpp" | "cc" | "cxx" => format!("{prepare} && g++ -std=c++23 -g -Wall -o {output} {source}"),
        "c" => format!("{prepare} && gcc -std=c17 -g -Wall -o {output} {source} -lm"),
        "rs" => format!("{prepare} && rustc -g -o {output} {source}"),
        "go" => format!("{prepare} && go build -o {output} {source}"),
        "java" => format!("{prepare} && javac -d {} {source}", shell_quote(&build_directory)),
        "py" => format!("python3 -m py_compile {source}"),
        "js" | "mjs" | "cjs" => format!("node --check {source}"),
        "ts" | "mts" | "cts" => format!(
            "node -e \"require('node:module').stripTypeScriptTypes(require('node:fs').readFileSync(process.argv[1], 'utf8'))\" {source}"
        ),
        _ => return None,
    };
    Some((command, directory.to_path_buf()))
}

/// Shell command and working directory that run `file`, if its type is supported.
fn run_command(extension: &str, file: &Path, markers: &Markers) -> Option<(String, PathBuf)> {
    let directory = file.parent()?;
    let source = shell_quote(file);
    if is_cpp_family(extension)
        && let Some(root) = &markers.cmake_root
    {
        let (build, _) = build_command(extension, file, markers)?;
        let target = markers.cmake_target.as_ref()?;
        let binary = shell_quote(&root.join("build").join(target));
        return Some((format!("{build} && {binary}"), root.clone()));
    }
    if extension == "rs"
        && let Some(root) = &markers.cargo_root
    {
        return Some(("cargo run".to_string(), root.clone()));
    }
    let command = match extension {
        "cpp" | "cc" | "cxx" | "c" | "rs" => {
            let (build, _) = build_command(extension, file, markers)?;
            let binary = shell_quote(&directory.join("build").join(file.file_stem()?));
            format!("{build} && {binary}")
        }
        "py" => format!("python3 {source}"),
        "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" => format!("node {source}"),
        "go" => format!("go run {source}"),
        "java" => format!("java {source}"),
        _ => return None,
    };
    Some((command, directory.to_path_buf()))
}

/// Whether the built-in Run and Build commands cover files with this extension.
pub(crate) fn supports(extension: &str) -> (bool, bool) {
    let file = Path::new("/tmp/example").join(format!("file.{extension}"));
    let markers = Markers::default();
    (run_command(extension, &file, &markers).is_some(), build_command(extension, &file, &markers).is_some())
}

fn file_option(label: String, command: (String, PathBuf)) -> RunOption {
    let (command, directory) = command;
    RunOption::File(Contribution {
        template: TaskTemplate {
            label,
            command,
            cwd: Some(directory.to_string_lossy().into_owned()),
            ..TaskTemplate::default()
        },
        when: Default::default(),
    })
}

fn active_file_path(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    let path = workspace.active_item(cx)?.project_path(cx)?;
    workspace.project().read(cx).absolute_path(&path, cx)
}

gpui::actions!(
    zedpp,
    [
        /// Runs the active file (builds it first for compiled languages).
        RunActiveFile,
        /// Builds the active file, or its CMake / Cargo project.
        BuildActiveFile
    ]
);

fn file_options(file: &FileContext, file_path: Option<&Path>) -> (Option<RunOption>, Option<RunOption>) {
    let Some(path) = file_path else { return (None, None) };
    let extension = file.extension.clone().unwrap_or_default();
    let markers = Markers::detect(path);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    (
        run_command(&extension, path, &markers).map(|command| file_option(format!("Run {file_name}"), command)),
        build_command(&extension, path, &markers).map(|command| file_option(format!("Build {file_name}"), command)),
    )
}

fn run_active_file(workspace: &mut Workspace, build: bool, window: &mut Window, cx: &mut gpui::Context<Workspace>) {
    let file = FileContext::from_workspace(workspace, cx);
    let (run_option, build_option) = file_options(&file, active_file_path(workspace, cx).as_deref());
    let Some(option) = (if build { build_option } else { run_option }) else { return };
    let handle = cx.entity().downgrade();
    // Deferred: the option re-enters the workspace to save and spawn.
    window.defer(cx, move |window, cx| option.run(&handle, window, cx));
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace
            .register_action(|workspace, _: &RunActiveFile, window, cx| run_active_file(workspace, false, window, cx))
            .register_action(|workspace, _: &BuildActiveFile, window, cx| run_active_file(workspace, true, window, cx));
    })
    .detach();
    cx.observe_new(|title_bar: &mut TitleBar, window, cx| {
        let Some(window) = window else { return };
        let workspace = title_bar.workspace_handle();
        let widget = cx.new(|cx| RunWidget::new(workspace, window, cx));
        title_bar.add_extra_item(widget.into(), cx);
    })
    .detach();
}

/// Whether a task is a run configuration for files with this extension.
fn relevant(extension: &str, label: &str, tags: &[String]) -> bool {
    let (tag_prefixes, label_prefixes): (&[&str], &[&str]) = match extension {
        "rs" => (&["rust"], &["cargo", "rustc"]),
        "c" | "h" => (&["c-"], &["C:", "CMake"]),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => (&["cpp"], &["C++", "CMake"]),
        "java" => (&["java"], &["Java", "Maven", "Gradle"]),
        "py" => (&["python"], &["Python", "uv "]),
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" => (&["js"], &["Node"]),
        "html" | "htm" | "css" => (&[], &["HTML", "Live preview"]),
        "sql" => (&[], &["SQLite"]),
        _ => (&[], &[]),
    };
    label == "Run current file"
        || tags.iter().any(|tag| tag_prefixes.iter().any(|prefix| tag.starts_with(prefix)))
        || label_prefixes.iter().any(|prefix| label.starts_with(prefix))
}

fn builtin_options(extension: &str) -> Vec<RunOption> {
    match extension {
        "sql" => vec![
            RunOption::Action("Run statement / selection (Ctrl+Enter)".into(), || {
                Box::new(database::RunQuery)
            }),
            RunOption::Action("Run whole file".into(), || Box::new(database::RunFile)),
        ],
        _ => Vec::new(),
    }
}

/// Every terminal (dock and center) whose task is still running.
fn running_terminals(workspace: &Workspace, cx: &App) -> Vec<gpui::Entity<TerminalView>> {
    let mut panes: Vec<gpui::Entity<workspace::Pane>> = workspace.panes().to_vec();
    if let Some(panel) = workspace.panel::<TerminalPanel>(cx) {
        panes.extend(panel.read(cx).panes().into_iter().cloned());
    }
    panes
        .iter()
        .flat_map(|pane| pane.read(cx).items_of_type::<TerminalView>().collect::<Vec<_>>())
        .filter(|view| {
            view.read(cx)
                .terminal()
                .read(cx)
                .task()
                .is_some_and(|task| task.status == terminal::TaskStatus::Running)
        })
        .collect()
}

struct RunWidget {
    workspace: WeakEntity<Workspace>,
    groups: Vec<(SharedString, Vec<RunOption>)>,
    build: Option<RunOption>,
    selected: Option<SharedString>,
    running: bool,
    _load_options: Task<()>,
    _watch_running: Task<()>,
    _subscription: Option<Subscription>,
}

impl RunWidget {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Created while the workspace is being built: subscribe now, read it on the next tick.
        let subscription = workspace.upgrade().map(|workspace| {
            cx.subscribe_in(&workspace, window, |this, _, event: &workspace::Event, window, cx| {
                if matches!(event, workspace::Event::ActiveItemChanged) {
                    this.load_options(window, cx);
                }
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            this.update_in(cx, |this, window, cx| this.load_options(window, cx)).ok();
        })
        .detach();
        // A cheap poll keeps the stop button in sync with tasks started from anywhere.
        let watch_running = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(700)).await;
                let Ok(()) = this.update(cx, |this, cx| {
                    let running = this
                        .workspace
                        .upgrade()
                        .is_some_and(|workspace| !running_terminals(workspace.read(cx), cx).is_empty());
                    if running != this.running {
                        this.running = running;
                        cx.notify();
                    }
                }) else {
                    break;
                };
            }
        });
        Self {
            workspace,
            groups: Vec::new(),
            build: None,
            selected: None,
            running: false,
            _load_options: Task::ready(()),
            _watch_running: watch_running,
            _subscription: subscription,
        }
    }

    fn load_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        let (file, file_path, contexts, inventory) = workspace.update(cx, |workspace, cx| {
            let inventory = workspace
                .project()
                .read(cx)
                .task_store()
                .read(cx)
                .task_inventory()
                .cloned();
            (
                FileContext::from_workspace(workspace, cx),
                active_file_path(workspace, cx),
                tasks_ui::task_contexts(workspace, window, cx),
                inventory,
            )
        });
        let extension = file.extension.clone().unwrap_or_default();
        let project: Vec<RunOption> =
            contributions::project_options(&file).into_iter().map(RunOption::Command).collect();
        let addons: Vec<RunOption> = contributions::load("run")
            .into_iter()
            .filter(|contribution| contribution.when.matches(&file))
            .map(RunOption::Command)
            .collect();
        let (run_option, build_option) = file_options(&file, file_path.as_deref());
        self.build = build_option.clone();
        let base_groups = vec![
            SharedString::from("Built-in"),
            "Project".into(),
            "Add-ons".into(),
            "This file".into(),
            "Other tasks".into(),
        ];
        let mut groups: Vec<(SharedString, Vec<RunOption>)> = base_groups
            .into_iter()
            .zip([run_option.into_iter().chain(build_option).collect(), project, addons, builtin_options(&extension), Vec::new()])
            .collect();
        self.groups = groups.clone();
        cx.notify();
        let Some(inventory) = inventory else { return };
        self._load_options = cx.spawn(async move |this, cx| {
            let contexts = Arc::new(contexts.await);
            let tasks = inventory.update(cx, |inventory, cx| {
                inventory.used_and_current_resolved_tasks(contexts, cx)
            });
            let (used, current) = tasks.await;
            let mut seen: Vec<SharedString> = Vec::new();
            for (_, task) in used.iter().chain(current.iter()) {
                let template = task.original_task();
                let label = SharedString::from(template.label.clone());
                if seen.contains(&label) {
                    continue;
                }
                seen.push(label.clone());
                let group = if relevant(&extension, &label, &template.tags) { 3 } else { 4 };
                groups[group].1.push(RunOption::Task(label));
            }
            this.update(cx, |this, cx| {
                this.groups = groups;
                cx.notify();
            })
            .ok();
        });
    }

    /// The option the big button runs: the last one picked, else the first project/file option.
    fn current(&self) -> Option<&RunOption> {
        let mut main_options = self.groups.iter().take(4).flat_map(|(_, options)| options);
        let mut all = self.groups.iter().flat_map(|(_, options)| options);
        all.find(|option| Some(option.label()) == self.selected)
            .or_else(|| main_options.next())
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        for view in running_terminals(workspace.read(cx), cx) {
            view.read(cx).terminal().clone().update(cx, |terminal, _| terminal.kill_active_task());
        }
    }
}

impl Render for RunWidget {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.current().cloned();
        let label = current
            .as_ref()
            .map(RunOption::label)
            .unwrap_or_else(|| "No run options here".into());
        let groups = self.groups.clone();
        let this = cx.weak_entity();
        let workspace = self.workspace.clone();
        let status = cx.theme().status();
        let (green, green_hover) = (status.success, status.success.opacity(0.85));
        let enabled = current.is_some();
        let build = self.build.clone();
        let run_button = h_flex()
            .id("zedpp-run")
            .h(px(24.))
            .px_2()
            .gap_1p5()
            .rounded_md()
            .max_w(px(360.))
            .when(enabled, |button| {
                button
                    .bg(green)
                    .hover(move |button| button.bg(green_hover))
                    .cursor_pointer()
            })
            .when(!enabled, |button| button.bg(cx.theme().colors().element_disabled))
            .child(
                Icon::new(IconName::PlayFilled)
                    .size(IconSize::Small)
                    .color(Color::Custom(gpui::white())),
            )
            .child(
                div().min_w_0().overflow_hidden().child(
                    Label::new(label)
                        .size(LabelSize::Default)
                        .weight(gpui::FontWeight::SEMIBOLD)
                        .color(if enabled { Color::Custom(gpui::white()) } else { Color::Disabled })
                        .single_line()
                        .truncate(),
                ),
            )
            .tooltip(Tooltip::text("Run (the arrow lists every option)"))
            .on_click({
                let workspace = workspace.clone();
                move |_, window, cx| {
                    if let Some(option) = &current {
                        option.run(&workspace, window, cx);
                    }
                }
            });
        h_flex()
            .gap_1()
            .child(run_button)
            .child(
                IconButton::new("zedpp-build", IconName::ToolHammer)
                    .icon_size(IconSize::Small)
                    .disabled(build.is_none())
                    .tooltip(Tooltip::text("Build the active file"))
                    .on_click({
                        let workspace = workspace.clone();
                        move |_, window, cx| {
                            if let Some(option) = &build {
                                option.run(&workspace, window, cx);
                            }
                        }
                    }),
            )
            .child(
                PopoverMenu::new("zedpp-run-menu")
                    .anchor(Anchor::TopRight)
                    .trigger_with_tooltip(
                        IconButton::new("zedpp-run-options", IconName::ChevronDown).icon_size(IconSize::Small),
                        Tooltip::text("All run options"),
                    )
                    .menu(move |window, cx| {
                        let groups = groups.clone();
                        let this = this.clone();
                        let workspace = workspace.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            for (header, options) in groups.into_iter().filter(|(_, options)| !options.is_empty()) {
                                menu = menu.header(header);
                                for option in options {
                                    let this = this.clone();
                                    let workspace = workspace.clone();
                                    menu = menu.entry(option.label(), None, move |window, cx| {
                                        this.update(cx, |this, cx| {
                                            this.selected = Some(option.label());
                                            cx.notify();
                                        })
                                        .ok();
                                        option.run(&workspace, window, cx);
                                    });
                                }
                            }
                            menu.separator().entry("Search all tasks…", None, |window, cx| {
                                window.dispatch_action(Box::new(Spawn::modal()), cx)
                            })
                        }))
                    }),
            )
            .when(self.running, |widget| {
                widget.child(
                    IconButton::new("zedpp-run-stop", IconName::Stop)
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Error)
                        .tooltip(Tooltip::text("Stop running tasks"))
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_run_configurations_to_the_file_type() {
        let tags = |list: &[&str]| list.iter().map(|tag| tag.to_string()).collect::<Vec<_>>();
        assert!(relevant("rs", "cargo clippy", &tags(&["rust-main"])));
        assert!(relevant("rs", "Run current file", &[]));
        assert!(!relevant("rs", "C++: run (debug)", &tags(&["cpp-main"])));
        assert!(relevant("cpp", "C++: run (debug)", &tags(&["cpp-main"])));
        assert!(!relevant("c", "C++: run (debug)", &tags(&["cpp-main"])));
        assert!(relevant("sql", "SQLite: open shell on dev.db", &[]));
        assert!(!relevant("txt", "cargo run", &tags(&["rust-main"])));
    }

    #[test]
    fn builds_commands_per_file_type() {
        let none = Markers::default();
        let cpp = Path::new("/w/it's/main.cpp");
        let (command, directory) = build_command("cpp", cpp, &none).unwrap_or_default();
        assert!(command.contains("g++ -std=c++23 -g -Wall -o '/w/it'\\''s/build/main' '/w/it'\\''s/main.cpp'"));
        assert_eq!(directory, Path::new("/w/it's"));
        let (run, _) = run_command("cpp", cpp, &none).unwrap_or_default();
        assert!(run.ends_with("&& '/w/it'\\''s/build/main'"));

        let cmake = Markers {
            cmake_root: Some("/p".into()),
            cmake_target: Some("app".into()),
            ..Markers::default()
        };
        let (build, root) = build_command("cpp", Path::new("/p/src/a.cpp"), &cmake).unwrap_or_default();
        assert_eq!(build, "cmake -S '/p' -B '/p/build' && cmake --build '/p/build'");
        assert_eq!(root, Path::new("/p"));
        let (run, _) = run_command("cpp", Path::new("/p/src/a.cpp"), &cmake).unwrap_or_default();
        assert!(run.ends_with("&& '/p/build/app'"));

        let cargo = Markers { cargo_root: Some("/c".into()), ..Markers::default() };
        assert_eq!(run_command("rs", Path::new("/c/src/main.rs"), &cargo).unwrap_or_default().0, "cargo run");

        let (python, _) = run_command("py", Path::new("/w/a.py"), &none).unwrap_or_default();
        assert_eq!(python, "python3 '/w/a.py'");
        assert!(build_command("txt", Path::new("/w/a.txt"), &none).is_none());
        assert_eq!(cmake_project_name("cmake_minimum_required(VERSION 3.20)\nPROJECT(demo LANGUAGES CXX)"), Some("demo".into()));
    }

    #[test]
    fn cmake_only_for_files_the_project_names() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        std::fs::create_dir_all(root.join("src")).expect("mkdir");
        std::fs::write(root.join("CMakeLists.txt"), "project(demo CXX)\nadd_subdirectory(src)\n").expect("write");
        std::fs::write(root.join("src/CMakeLists.txt"), "add_executable(demo main.cpp)\n").expect("write");
        let listed = Markers::detect(&root.join("src/main.cpp"));
        assert_eq!(listed.cmake_root.as_deref(), Some(root));
        assert_eq!(listed.cmake_target.as_deref(), Some("demo"));
        assert!(Markers::detect(&root.join("src/other.cpp")).cmake_root.is_none());
    }
}
