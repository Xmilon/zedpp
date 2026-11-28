//! Run options and right-click entries that do not need Rust: VS Code-style "contributes" read
//! from `~/.config/zed/addons/<name>/addon.json` (the same files the `zedpp` script manages), plus
//! built-in ones detected from the project (Minecraft Gradle mods, Sunrise Rust mods).
//!
//! ```jsonc
//! {
//!   "run": [
//!     { "label": "Deploy", "command": "./deploy.sh", "args": ["--fast"],
//!       "when": { "extensions": ["rs"], "files": ["Cargo.toml"] } }
//!   ],
//!   "contextMenu": [
//!     { "label": "Count words", "command": "wc -w \"$ZED_FILE\"", "when": { "extensions": ["md"] } }
//!   ],
//!   "statusBar": [
//!     { "label": "Lint", "command": "cargo clippy", "when": { "files": ["Cargo.toml"] } }
//!   ],
//!   "onSave": [
//!     { "label": "Format Java", "command": "google-java-format -i \"$ZED_FILE\"",
//!       "reveal": "never", "hide": "on_success", "when": { "extensions": ["java"] } }
//!   ]
//! }
//! ```
//! Each entry is a Zed task template (`command`, `args`, `cwd`, `env`, `reveal`, ...), so the task
//! variables work (`$ZED_FILE`, `$ZED_SELECTED_TEXT`, `$ZED_WORKTREE_ROOT`, ...).
//! Kinds: `run` (run button menu), `contextMenu` (editor right-click), `statusBar` (a button in
//! the status bar while `when` matches), `onSave` (runs after a matching file is saved).
//! `when.extensions` matches the active file; `when.files` must exist in the active file's folder
//! or one of its parents (up to the project root). An add-on with a `disabled` file is skipped.

use std::path::{Path, PathBuf};

use editor::{ContextMenuExtensions, Editor};
use gpui::{Action, App, Entity, SharedString, Window};
use ui::{Tooltip, prelude::*};
use workspace::{ItemHandle, StatusItemView};
use project::{Project, TaskSourceKind};
use serde::Deserialize;
use task::TaskTemplate;
use workspace::Workspace;

#[derive(Clone, Debug)]
pub struct Contribution {
    pub template: TaskTemplate,
    pub when: When,
}

impl Contribution {
    pub fn label(&self) -> SharedString {
        self.template.label.clone().into()
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct When {
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
}

/// Where the user is: the active file and the project root it belongs to.
#[derive(Clone, Debug, Default)]
pub struct FileContext {
    pub extension: Option<String>,
    pub dir: Option<PathBuf>,
    pub root: Option<PathBuf>,
}

impl FileContext {
    pub fn from_workspace(workspace: &Workspace, cx: &App) -> Self {
        let path = workspace
            .active_item(cx)
            .and_then(|item| item.project_path(cx))
            .and_then(|path| workspace.project().read(cx).absolute_path(&path, cx));
        Self::from_path(path, workspace.project().read(cx), cx)
    }

    pub fn from_path(path: Option<PathBuf>, project: &Project, cx: &App) -> Self {
        let root = path
            .as_ref()
            .and_then(|path| {
                project
                    .visible_worktrees(cx)
                    .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                    .find(|root| path.starts_with(root))
            })
            .or_else(|| {
                project
                    .visible_worktrees(cx)
                    .next()
                    .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            });
        Self {
            extension: path
                .as_ref()
                .and_then(|path| path.extension())
                .map(|extension| extension.to_string_lossy().to_lowercase()),
            dir: path.as_ref().and_then(|path| path.parent().map(Path::to_path_buf)),
            root,
        }
    }

    /// Folders from the active file's folder up to the project root (or just the root).
    fn search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(dir) = &self.dir {
            for ancestor in dir.ancestors() {
                dirs.push(ancestor.to_path_buf());
                if Some(ancestor) == self.root.as_deref() {
                    break;
                }
            }
        }
        if let Some(root) = &self.root
            && !dirs.contains(root)
        {
            dirs.push(root.clone());
        }
        dirs
    }

    /// The nearest folder (active file's folder upwards) that contains `file`.
    pub fn find_up(&self, file: &str) -> Option<PathBuf> {
        self.search_dirs().into_iter().find(|dir| dir.join(file).exists())
    }
}

impl When {
    pub fn matches(&self, file: &FileContext) -> bool {
        let extension_ok = self.extensions.is_empty()
            || file
                .extension
                .as_ref()
                .is_some_and(|extension| self.extensions.iter().any(|wanted| wanted.eq_ignore_ascii_case(extension)));
        extension_ok && self.files.iter().all(|wanted| file.find_up(wanted).is_some())
    }
}

/// Runs the add-on `"contextMenu"` or `"run"` entry with this label. Bindable in keymap.json:
/// `"ctrl-alt-d": ["zedpp::RunAddonCommand", { "label": "Deploy" }]`.
#[derive(Clone, PartialEq, Deserialize, schemars::JsonSchema, Action)]
#[action(namespace = zedpp)]
pub struct RunAddonCommand {
    pub label: String,
}

pub fn init(cx: &mut App) {
    cx.default_global::<ContextMenuExtensions>().0.push(Box::new(|editor, cx| {
        let file = file_context_for_editor(editor, cx);
        load("contextMenu")
            .into_iter()
            .filter(|contribution| contribution.when.matches(&file))
            .map(|contribution| {
                let action = RunAddonCommand { label: contribution.template.label.clone() };
                (contribution.label(), Box::new(action) as Box<dyn Action>)
            })
            .collect()
    }));
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        workspace.register_action(|workspace, action: &RunAddonCommand, window, cx| {
            let found = load("contextMenu")
                .into_iter()
                .chain(load("run"))
                .chain(load("statusBar"))
                .chain(load("onSave"))
                .find(|contribution| contribution.template.label == action.label);
            match found {
                Some(contribution) => spawn(workspace, contribution.template, window, cx),
                None => log::warn!("no add-on entry labelled {:?}", action.label),
            }
        });
        let Some(window) = window else { return };
        let project = workspace.project().clone();
        let buttons = cx.new(|_| StatusBarButtons { project, items: Vec::new() });
        workspace.status_bar().update(cx, |status_bar, cx| status_bar.add_left_item(buttons, window, cx));
    })
    .detach();
    // "onSave": subscribe each file editor's workspace to its Saved event. Deferred, because
    // editors are often created while the workspace is being updated.
    cx.observe_new(|editor: &mut Editor, window, cx| {
        // Only full editors can be saved; the workspace is attached after creation.
        let (Some(window), editor::EditorMode::Full { .. }) = (window, editor.mode()) else { return };
        let editor = cx.entity();
        window.defer(cx, move |window, cx| {
            let Some(workspace) = editor.read(cx).workspace() else { return };
            workspace.update(cx, |_, cx| {
                cx.subscribe_in(&editor, window, |workspace, editor, event: &editor::EditorEvent, window, cx| {
                    if !matches!(event, editor::EditorEvent::Saved) {
                        return;
                    }
                    let path = editor
                        .read(cx)
                        .buffer()
                        .read(cx)
                        .as_singleton()
                        .and_then(|buffer| buffer.read(cx).file()?.as_local().map(|file| file.abs_path(cx)));
                    if path.is_none() {
                        return;
                    }
                    let file = FileContext::from_path(path, workspace.project().read(cx), cx);
                    for hook in load("onSave").into_iter().filter(|hook| hook.when.matches(&file)) {
                        spawn(workspace, hook.template, window, cx);
                    }
                })
                .detach();
            });
        });
    })
    .detach();
}

/// Status bar buttons from add-on `"statusBar"` entries whose `when` matches the active file.
struct StatusBarButtons {
    project: Entity<Project>,
    items: Vec<SharedString>,
}

impl Render for StatusBarButtons {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        h_flex().gap_1().children(self.items.iter().enumerate().map(|(ix, label)| {
            let action = RunAddonCommand { label: label.to_string() };
            Button::new(("zedpp-status-hook", ix), label.clone())
                .label_size(LabelSize::Small)
                .tooltip(Tooltip::text("Add-on command (statusBar in addon.json)"))
                .on_click(cx.listener(move |_, _, window, cx| window.dispatch_action(action.boxed_clone(), cx)))
        }))
    }
}

impl StatusItemView for StatusBarButtons {
    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        None
    }

    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let path = active_pane_item
            .and_then(|item| item.project_path(cx))
            .and_then(|path| self.project.read(cx).absolute_path(&path, cx));
        let file = FileContext::from_path(path, self.project.read(cx), cx);
        self.items = load("statusBar")
            .into_iter()
            .filter(|item| item.when.matches(&file))
            .map(|item| item.label())
            .collect();
        cx.notify();
    }
}

fn file_context_for_editor(editor: &Editor, cx: &App) -> FileContext {
    let path = editor
        .buffer()
        .read(cx)
        .as_singleton()
        .and_then(|buffer| buffer.read(cx).file()?.as_local().map(|file| file.abs_path(cx)));
    FileContext {
        extension: path
            .as_ref()
            .and_then(|path| path.extension())
            .map(|extension| extension.to_string_lossy().to_lowercase()),
        dir: path.as_ref().and_then(|path| path.parent().map(Path::to_path_buf)),
        root: None,
    }
}

pub fn addons_dir() -> PathBuf {
    paths::config_dir().join("addons")
}

/// Reads `kind` ("run", "contextMenu", "statusBar", "onSave") entries from every enabled add-on.
pub fn load(kind: &str) -> Vec<Contribution> {
    let Ok(entries) = std::fs::read_dir(addons_dir()) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    dirs.sort();
    dirs.into_iter()
        .filter(|dir| !dir.join("disabled").exists())
        .filter_map(|dir| std::fs::read_to_string(dir.join("addon.json")).ok())
        .flat_map(|text| parse(&text, kind))
        .collect()
}

fn parse(text: &str, kind: &str) -> Vec<Contribution> {
    let Ok(manifest) = serde_json_lenient::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let Some(items) = manifest.get(kind).and_then(|items| items.as_array()) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let mut item = item.clone();
            let when = item
                .as_object_mut()?
                .remove("when")
                .and_then(|when| serde_json::from_value(when).ok())
                .unwrap_or_default();
            let template: TaskTemplate = serde_json::from_value(item).ok()?;
            Some(Contribution { template, when })
        })
        .collect()
}

fn command(label: &str, command: &str, args: &[&str], cwd: &Path) -> Contribution {
    Contribution {
        template: TaskTemplate {
            label: label.to_string(),
            command: command.to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: Some(cwd.to_string_lossy().into_owned()),
            ..TaskTemplate::default()
        },
        when: When::default(),
    }
}

/// Built-in run options for the kind of project the active file is in.
pub fn project_options(file: &FileContext) -> Vec<Contribution> {
    let mut options = Vec::new();
    if let Some(dir) = file.find_up("sunrise-mod.toml") {
        let sunrise = |label: &str, args: &[&str]| {
            let mut full = vec!["sunrise-mod"];
            full.extend_from_slice(args);
            command(label, "cargo", &full, &dir)
        };
        options.push(sunrise("Sunrise: run the game with this mod", &["run"]));
        options.push(sunrise("Sunrise: build mod (.smod)", &["build"]));
        options.push(sunrise("Sunrise: check mod", &["check"]));
        options.push(sunrise("Sunrise: check which API it uses", &["check", "--uses"]));
        options.push(command("Sunrise: run tests", "cargo", &["test"], &dir));
        options.push(command(
            "Sunrise: search API hooks…",
            "bash",
            &["-c", "read -rp 'Search Sunrise hooks for: ' q && cargo sunrise-mod hooks \"$q\" --all"],
            &dir,
        ));
        options.push(sunrise("Sunrise: pin newest SDK build (reports breakage)", &["pin"]));
        options.push(sunrise("Sunrise: release check", &["release", "--check"]));
        // shortcut: `build --wasm` is nightly-only per the Sunrise tool; listed so it is reachable
        options.push(sunrise("Sunrise: build as WASM (nightly tool)", &["build", "--wasm"]));
    }
    if let Some(dir) = file.find_up("gradlew") {
        let build_script = ["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts", "gradle.properties"]
            .iter()
            .filter_map(|name| std::fs::read_to_string(dir.join(name)).ok())
            .collect::<String>()
            .to_lowercase();
        let gradle = |label: &str, task: &str| command(label, "./gradlew", &[task], &dir);
        let loader = if build_script.contains("neoforge") || build_script.contains("net.neoforged") {
            Some("NeoForge")
        } else if build_script.contains("fabric-loom") || build_script.contains("net.fabricmc") {
            Some("Fabric")
        } else if build_script.contains("net.minecraftforge") || build_script.contains("forgegradle") {
            Some("Forge")
        } else {
            None
        };
        match loader {
            Some(loader) => {
                options.push(gradle(&format!("Minecraft ({loader}): run client"), "runClient"));
                options.push(gradle(&format!("Minecraft ({loader}): run server"), "runServer"));
                let datagen = if loader == "Fabric" { "runDatagen" } else { "runData" };
                options.push(gradle(&format!("Minecraft ({loader}): run data generation"), datagen));
                options.push(gradle(&format!("Minecraft ({loader}): build mod jar"), "build"));
                if loader == "Fabric" {
                    options.push(gradle(
                        "Minecraft (Fabric): generate sources (go-to-definition into Minecraft)",
                        "genSources",
                    ));
                }
                options.push(gradle(&format!("Minecraft ({loader}): clean"), "clean"));
            }
            None => {
                options.push(gradle("Gradle: build", "build"));
                options.push(gradle("Gradle: test", "test"));
                options.push(gradle("Gradle: run", "run"));
            }
        }
    }
    options
}

/// Runs a task template in Zed's terminal, with the task variables of the active file.
pub fn spawn(workspace: &mut Workspace, template: TaskTemplate, window: &mut Window, cx: &mut gpui::Context<Workspace>) {
    let contexts = tasks_ui::task_contexts(workspace, window, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let contexts = contexts.await;
        let context = contexts.active_context().cloned().unwrap_or_default();
        workspace
            .update_in(cx, |workspace, window, cx| {
                if let Some(resolved) = template.resolve_task("zedpp", &context) {
                    workspace.schedule_resolved_task(TaskSourceKind::UserInput, resolved, false, window, cx);
                }
            })
            .ok();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_contributions_with_comments_and_when() {
        let manifest = r#"{
            // comments are fine
            "run": [
                { "label": "Deploy", "command": "./deploy.sh", "args": ["--fast"], "when": { "extensions": ["RS"] } },
                { "label": "", "command": "broken but parsed" },
                { "nonsense": true },
            ],
        }"#;
        let run = parse(manifest, "run");
        assert_eq!(run.len(), 2);
        assert_eq!(run[0].template.args, vec!["--fast"]);
        let rust_file = FileContext { extension: Some("rs".into()), ..Default::default() };
        let java_file = FileContext { extension: Some("java".into()), ..Default::default() };
        assert!(run[0].when.matches(&rust_file));
        assert!(!run[0].when.matches(&java_file));
        assert!(parse(manifest, "contextMenu").is_empty());
    }

    #[test]
    fn detects_minecraft_and_sunrise_projects() {
        let root = std::env::temp_dir().join(format!("zedpp-detect-{}", std::process::id()));
        let fabric = root.join("fabric-mod");
        std::fs::create_dir_all(fabric.join("src/main/java")).unwrap();
        std::fs::write(fabric.join("gradlew"), "").unwrap();
        std::fs::write(fabric.join("build.gradle"), "plugins { id 'fabric-loom' version '1.9' }").unwrap();
        let file = FileContext {
            extension: Some("java".into()),
            dir: Some(fabric.join("src/main/java")),
            root: Some(root.clone()),
        };
        let labels: Vec<_> = project_options(&file).iter().map(|option| option.label()).collect();
        assert!(labels.iter().any(|label| label == "Minecraft (Fabric): run client"));
        assert!(labels.iter().any(|label| label.contains("genSources") || label.contains("generate sources")));
        assert_eq!(project_options(&file)[0].template.cwd.as_deref(), Some(fabric.to_str().unwrap()));

        let sunrise = root.join("my-mod");
        std::fs::create_dir_all(sunrise.join("src")).unwrap();
        std::fs::write(sunrise.join("sunrise-mod.toml"), "id = \"x\"").unwrap();
        let file = FileContext { extension: Some("rs".into()), dir: Some(sunrise.join("src")), root: Some(root.clone()) };
        let options = project_options(&file);
        assert_eq!(options[0].template.args, vec!["sunrise-mod", "run"]);
        assert!(When { files: vec!["sunrise-mod.toml".into()], ..Default::default() }.matches(&file));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
