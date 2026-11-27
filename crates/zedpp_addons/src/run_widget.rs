//! IntelliJ-style run widget in the title bar: `[▶ Selected option] [▾]`.
//! The options follow the active file: matching run configurations from your tasks (by tag or
//! label prefix, e.g. `cargo clippy` for Rust) and, for `.sql` files, the Database panel's run
//! actions. Picking an option runs it and makes it the ▶ default; "All tasks…" opens Zed's picker.

use std::sync::Arc;

use gpui::{Action, Anchor, App, Subscription, Task, WeakEntity};
use title_bar::TitleBar;
use ui::{ContextMenu, PopoverMenu, Tooltip, prelude::*};
use workspace::Workspace;
use zed_actions::Spawn;

use crate::{active_extension, database};

#[derive(Clone)]
enum RunOption {
    /// A task from tasks.json / add-ons, spawned by name so it resolves with the current cursor.
    Task(SharedString),
    /// A built-in action, e.g. the Database panel's "run statement".
    Action(SharedString, fn() -> Box<dyn Action>),
}

impl RunOption {
    fn label(&self) -> SharedString {
        match self {
            RunOption::Task(label) | RunOption::Action(label, _) => label.clone(),
        }
    }

    fn action(&self) -> Box<dyn Action> {
        match self {
            RunOption::Task(label) => Box::new(Spawn::ByName {
                task_name: label.to_string(),
                reveal_target: None,
            }),
            RunOption::Action(_, make) => make(),
        }
    }
}

pub fn init(cx: &mut App) {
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

struct RunWidget {
    workspace: WeakEntity<Workspace>,
    options: Vec<RunOption>,
    selected: Option<SharedString>,
    _load_options: Task<()>,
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
        Self {
            workspace,
            options: Vec::new(),
            selected: None,
            _load_options: Task::ready(()),
            _subscription: subscription,
        }
    }

    fn load_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        let (extension, contexts, inventory) = workspace.update(cx, |workspace, cx| {
            let inventory = workspace
                .project()
                .read(cx)
                .task_store()
                .read(cx)
                .task_inventory()
                .cloned();
            (
                active_extension(workspace, cx).unwrap_or_default(),
                tasks_ui::task_contexts(workspace, window, cx),
                inventory,
            )
        });
        self.options = builtin_options(&extension);
        cx.notify();
        let Some(inventory) = inventory else { return };
        self._load_options = cx.spawn(async move |this, cx| {
            let contexts = Arc::new(contexts.await);
            let tasks = inventory.update(cx, |inventory, cx| {
                inventory.used_and_current_resolved_tasks(contexts, cx)
            });
            let (used, current) = tasks.await;
            let mut labels: Vec<SharedString> = Vec::new();
            for (_, task) in used.iter().chain(current.iter()) {
                let template = task.original_task();
                let label = SharedString::from(template.label.clone());
                if relevant(&extension, &label, &template.tags) && !labels.contains(&label) {
                    labels.push(label);
                }
            }
            this.update(cx, |this, cx| {
                this.options = builtin_options(&extension)
                    .into_iter()
                    .chain(labels.into_iter().map(RunOption::Task))
                    .collect();
                cx.notify();
            })
            .ok();
        });
    }

    fn current(&self) -> Option<&RunOption> {
        self.options
            .iter()
            .find(|option| Some(option.label()) == self.selected)
            .or_else(|| self.options.first())
    }
}

impl Render for RunWidget {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.current().cloned();
        let label = current
            .as_ref()
            .map(RunOption::label)
            .unwrap_or_else(|| "No run options for this file".into());
        let options = self.options.clone();
        let this = cx.weak_entity();
        h_flex()
            .gap_0p5()
            .child(
                Button::new("zedpp-run", label)
                    .label_size(LabelSize::Small)
                    .start_icon(
                        Icon::new(IconName::PlayFilled)
                            .size(IconSize::Small)
                            .color(if current.is_some() { Color::Success } else { Color::Disabled }),
                    )
                    .disabled(current.is_none())
                    .tooltip(Tooltip::text("Run (pick another option with the arrow)"))
                    .on_click(move |_, window, cx| {
                        if let Some(option) = &current {
                            window.dispatch_action(option.action(), cx);
                        }
                    }),
            )
            .child(
                PopoverMenu::new("zedpp-run-menu")
                    .anchor(Anchor::TopRight)
                    .trigger_with_tooltip(
                        IconButton::new("zedpp-run-options", IconName::ChevronDown)
                            .icon_size(IconSize::XSmall),
                        Tooltip::text("Run options"),
                    )
                    .menu(move |window, cx| {
                        let options = options.clone();
                        let this = this.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            if options.is_empty() {
                                menu = menu.header("No run configurations for this file");
                            }
                            for option in options {
                                let this = this.clone();
                                menu = menu.entry(option.label(), None, move |window, cx| {
                                    this.update(cx, |this, cx| {
                                        this.selected = Some(option.label());
                                        cx.notify();
                                    })
                                    .ok();
                                    window.dispatch_action(option.action(), cx);
                                });
                            }
                            menu.separator().entry("All tasks…", None, |window, cx| {
                                window.dispatch_action(Box::new(Spawn::modal()), cx)
                            })
                        }))
                    }),
            )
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
}
