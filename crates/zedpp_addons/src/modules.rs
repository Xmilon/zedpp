//! Modules panel: find, enable and disable language servers, extensions, Zed++ plugins and add-ons.

use std::path::{Path, PathBuf};

use editor::{Editor, EditorEvent};
use extension_host::ExtensionStore;
use gpui::{
    App, Entity, EventEmitter, FocusHandle, Focusable, Subscription, WeakEntity, actions, px,
};
use language::{LanguageName, language_settings::AllLanguageSettings};
use project::Project;
use settings::Settings as _;
use ui::{Switch, ToggleState, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

use crate::{contributions, run_widget};

actions!(
    zedpp,
    [
        /// Opens or focuses the Modules panel.
        ToggleModules
    ]
);

const CORE_LANGUAGES: [&str; 8] = [
    "C",
    "C++",
    "Rust",
    "Python",
    "Go",
    "JavaScript",
    "TypeScript",
    "Java",
];

/// Main binaries (and the language server binary where there is one) each core language needs.
fn toolchain(language: &str) -> &'static [&'static str] {
    match language {
        "C" | "C++" => &["clangd", "g++"],
        "Rust" => &["cargo", "rust-analyzer"],
        "Python" => &["python3"],
        "Go" => &["go", "gopls"],
        "JavaScript" | "TypeScript" => &["node"],
        "Java" => &["java", "javac"],
        _ => &[],
    }
}

fn extension_for(language: &str) -> Option<&'static str> {
    Some(match language {
        "C" => "c",
        "C++" => "cpp",
        "Rust" => "rs",
        "Python" => "py",
        "Go" => "go",
        "JavaScript" => "js",
        "TypeScript" => "ts",
        "Java" => "java",
        _ => return None,
    })
}

/// Core languages first (in the order of `CORE_LANGUAGES`), the rest alphabetical, keeping only names containing `filter`.
fn ordered_languages(names: Vec<String>, filter: &str) -> Vec<String> {
    let needle = filter.to_lowercase();
    let mut names: Vec<String> = names
        .into_iter()
        .filter(|name| name.to_lowercase().contains(&needle))
        .collect();
    names.sort_by_key(|name| {
        let pinned = CORE_LANGUAGES
            .iter()
            .position(|core| core == name)
            .unwrap_or(CORE_LANGUAGES.len());
        (pinned, name.to_lowercase())
    });
    names
}

pub(crate) fn read_disabled_plugins(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json_lenient::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| serde_json::from_value(value.get("disabled")?.clone()).ok())
        .unwrap_or_default()
}

/// Rewrites the file with the new `disabled` list; other keys survive, comments do not.
fn write_disabled_plugins(path: &Path, disabled: &[String]) -> anyhow::Result<()> {
    let mut value = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json_lenient::from_str::<serde_json::Value>(&text).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    value["disabled"] = serde_json::json!(disabled);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(&value)?)?;
    Ok(())
}

struct LanguageRow {
    name: String,
    language_servers: Vec<String>,
    lsp_enabled: bool,
    run_build: Option<(bool, bool)>,
    toolchain: Vec<(&'static str, bool)>,
}

struct AddonRow {
    name: String,
    path: PathBuf,
    enabled: bool,
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else { return };
        workspace.register_action(|workspace, _: &ToggleModules, window, cx| {
            workspace.toggle_panel_focus::<ModulesPanel>(window, cx);
        });
        let project = workspace.project().downgrade();
        let panel = cx.new(|cx| ModulesPanel::new(project, window, cx));
        workspace.add_panel(panel, window, cx);
    })
    .detach();
}

struct ModulesPanel {
    project: WeakEntity<Project>,
    filter: Entity<Editor>,
    focus_handle: FocusHandle,
    position: DockPosition,
    _filter_subscription: Subscription,
}

impl ModulesPanel {
    fn new(project: WeakEntity<Project>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Filter modules", window, cx);
            editor
        });
        let filter_subscription = cx.subscribe(&filter, |_, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                cx.notify();
            }
        });
        Self {
            project,
            filter,
            focus_handle: cx.focus_handle(),
            position: DockPosition::Right,
            _filter_subscription: filter_subscription,
        }
    }

    fn language_rows(&self, filter: &str, cx: &App) -> Vec<LanguageRow> {
        let Some(project) = self.project.upgrade() else {
            return Vec::new();
        };
        let registry = project.read(cx).languages().clone();
        let names: Vec<String> = registry
            .language_names()
            .iter()
            .map(|name| name.to_string())
            .collect();
        ordered_languages(names, filter)
            .into_iter()
            .map(|name| {
                let language_name = LanguageName::new(&name);
                let lsp_enabled = AllLanguageSettings::get(None, cx)
                    .language(None, Some(&language_name), cx)
                    .enable_language_server;
                let language_servers = registry
                    .lsp_adapters(&language_name)
                    .iter()
                    .map(|adapter| adapter.name().to_string())
                    .collect();
                let run_build = extension_for(&name).map(run_widget::supports);
                let toolchain = toolchain(&name)
                    .iter()
                    .map(|binary| (*binary, which::which(binary).is_ok()))
                    .collect();
                LanguageRow {
                    name,
                    language_servers,
                    lsp_enabled,
                    run_build,
                    toolchain,
                }
            })
            .collect()
    }

    fn addon_rows(filter: &str) -> Vec<AddonRow> {
        let needle = filter.to_lowercase();
        let Ok(entries) = std::fs::read_dir(contributions::addons_dir()) else {
            return Vec::new();
        };
        let mut rows: Vec<AddonRow> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .map(|entry| AddonRow {
                name: entry.file_name().to_string_lossy().into_owned(),
                enabled: !entry.path().join("disabled").exists(),
                path: entry.path(),
            })
            .filter(|row| row.name.to_lowercase().contains(&needle))
            .collect();
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        rows
    }

    fn set_language_server(&self, name: String, enabled: bool, cx: &App) {
        let Some(project) = self.project.upgrade() else {
            return;
        };
        let fs = project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            settings
                .languages_mut()
                .entry(name)
                .or_default()
                .enable_language_server = Some(enabled);
        });
    }

    fn set_plugin_enabled(id: &str, enabled: bool) {
        let path = zedpp_plugin_api::settings_file();
        let mut disabled = read_disabled_plugins(&path);
        disabled.retain(|existing| existing != id);
        if !enabled {
            disabled.push(id.to_string());
        }
        write_disabled_plugins(&path, &disabled).log_err();
    }

    fn set_addon_enabled(path: &Path, enabled: bool) {
        let flag = path.join("disabled");
        if enabled {
            if flag.exists() {
                std::fs::remove_file(&flag).log_err();
            }
        } else {
            std::fs::write(&flag, "").log_err();
        }
    }

    fn heading(title: &'static str) -> impl IntoElement {
        Label::new(title)
            .size(LabelSize::Large)
            .weight(gpui::FontWeight::BOLD)
    }

    fn render_language(&self, row: LanguageRow, cx: &mut Context<Self>) -> impl IntoElement {
        let name = row.name.clone();
        let mut details = Vec::new();
        if !row.language_servers.is_empty() {
            details.push(row.language_servers.join(", "));
        }
        if let Some((run, build)) = row.run_build {
            details.push(format!("run {} build {}", mark(run), mark(build)));
        }
        let toolchain = row
            .toolchain
            .iter()
            .map(|(binary, found)| format!("{binary} {}", if *found { "found" } else { "missing" }))
            .collect::<Vec<_>>()
            .join(", ");
        if !toolchain.is_empty() {
            details.push(toolchain);
        }
        h_flex()
            .id(SharedString::from(format!("language-{}", row.name)))
            .w_full()
            .px_2()
            .py_1()
            .gap_2()
            .justify_between()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(row.name.clone()))
                    .child(
                        Label::new(details.join("  |  "))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .child(
                div().flex_none().child(
                    Switch::new(
                        SharedString::from(format!("language-switch-{}", row.name)),
                        ToggleState::from(row.lsp_enabled),
                    )
                    .on_click(cx.listener(
                        move |this, state: &ToggleState, _, cx| {
                            this.set_language_server(
                                name.clone(),
                                *state == ToggleState::Selected,
                                cx,
                            );
                            cx.notify();
                        },
                    )),
                ),
            )
    }
}

fn mark(supported: bool) -> &'static str {
    if supported { "yes" } else { "no" }
}

impl Render for ModulesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let filter = self.filter.read(cx).text(cx);
        let needle = filter.to_lowercase();

        let language_rows: Vec<_> = self
            .language_rows(&filter, cx)
            .into_iter()
            .map(|row| self.render_language(row, cx).into_any_element())
            .collect();

        let extensions: Vec<(String, String)> = ExtensionStore::try_global(cx)
            .map(|store| {
                store
                    .read(cx)
                    .installed_extensions()
                    .iter()
                    .map(|(id, entry)| (id.to_string(), entry.manifest.name.clone()))
                    .filter(|(id, name)| {
                        id.to_lowercase().contains(&needle) || name.to_lowercase().contains(&needle)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let extension_rows: Vec<_> = extensions
            .into_iter()
            .map(|(id, name)| {
                h_flex()
                    .id(SharedString::from(format!("extension-{id}")))
                    .w_full()
                    .px_2()
                    .justify_between()
                    .child(Label::new(name))
                    .child(
                        Button::new(SharedString::from(format!("uninstall-{id}")), "Uninstall")
                            .on_click(move |_, _, cx| {
                                if let Some(store) = ExtensionStore::try_global(cx) {
                                    let id: std::sync::Arc<str> = id.clone().into();
                                    store.update(cx, |store, cx| {
                                        store.uninstall_extension(id, cx).detach_and_log_err(cx)
                                    });
                                }
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        let disabled_plugins = read_disabled_plugins(&zedpp_plugin_api::settings_file());
        let builtin_rows: Vec<_> = crate::BUILTIN_FEATURES
            .iter()
            .filter(|feature| {
                feature.name.to_lowercase().contains(&needle)
                    || feature.description.to_lowercase().contains(&needle)
            })
            .map(|feature| {
                let id = crate::builtin_disabled_id(feature.id);
                let enabled = !disabled_plugins.contains(&id);
                h_flex()
                    .id(SharedString::from(format!("builtin-{}", feature.id)))
                    .w_full()
                    .px_2()
                    .gap_2()
                    .justify_between()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(feature.name))
                            .child(
                                Label::new(feature.description)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    )
                    .child(
                        div().flex_none().child(
                            Switch::new(
                                SharedString::from(format!("builtin-switch-{}", feature.id)),
                                ToggleState::from(enabled),
                            )
                            .on_click(cx.listener(
                                move |_, state: &ToggleState, _, cx| {
                                    Self::set_plugin_enabled(&id, *state == ToggleState::Selected);
                                    cx.notify();
                                },
                            )),
                        ),
                    )
                    .into_any_element()
            })
            .collect();
        let mut plugins: Vec<(String, String, bool)> = zedpp_plugin_api::loaded(cx)
            .into_iter()
            .map(|manifest| {
                (
                    manifest.id.to_string(),
                    manifest.name.to_string(),
                    !disabled_plugins.iter().any(|id| id == manifest.id),
                )
            })
            .collect();
        for id in &disabled_plugins {
            if !plugins.iter().any(|(existing, _, _)| existing == id) {
                plugins.push((id.clone(), id.clone(), false));
            }
        }
        plugins.retain(|(id, name, _)| {
            id.to_lowercase().contains(&needle) || name.to_lowercase().contains(&needle)
        });
        let plugin_rows: Vec<_> = plugins
            .into_iter()
            .map(|(id, name, enabled)| {
                h_flex()
                    .id(SharedString::from(format!("plugin-{id}")))
                    .w_full()
                    .px_2()
                    .justify_between()
                    .child(Label::new(name))
                    .child(
                        Switch::new(
                            SharedString::from(format!("plugin-switch-{id}")),
                            ToggleState::from(enabled),
                        )
                        .on_click(cx.listener(
                            move |_, state: &ToggleState, _, cx| {
                                Self::set_plugin_enabled(&id, *state == ToggleState::Selected);
                                cx.notify();
                            },
                        )),
                    )
                    .into_any_element()
            })
            .collect();

        let addon_rows: Vec<_> = Self::addon_rows(&filter)
            .into_iter()
            .map(|row| {
                let toggle_path = row.path.clone();
                h_flex()
                    .id(SharedString::from(format!("addon-{}", row.name)))
                    .w_full()
                    .px_2()
                    .justify_between()
                    .child(Label::new(row.name.clone()))
                    .child(
                        Switch::new(
                            SharedString::from(format!("addon-switch-{}", row.name)),
                            ToggleState::from(row.enabled),
                        )
                        .on_click(cx.listener(
                            move |_, state: &ToggleState, _, cx| {
                                Self::set_addon_enabled(
                                    &toggle_path,
                                    *state == ToggleState::Selected,
                                );
                                cx.notify();
                            },
                        )),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .id("zedpp-modules")
            .key_context("ZedppModules")
            .track_focus(&self.focus_handle)
            .size_full()
            .gap_2()
            .p_2()
            .overflow_y_scroll()
            .child(self.filter.clone())
            .child(Self::heading("Built-in features"))
            .child(
                Label::new("Changes apply after restart.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .children(builtin_rows)
            .child(Self::heading("Languages"))
            .child(
                Label::new("Switch toggles the language server.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .children(language_rows)
            .child(Self::heading("Extensions"))
            .children(extension_rows)
            .child(
                Button::new("browse-extensions", "Browse / add extensions...").on_click(
                    |_, window, cx| {
                        window.dispatch_action(Box::new(zed_actions::Extensions::default()), cx);
                    },
                ),
            )
            .child(Self::heading("Zed++ plugins"))
            .child(
                Label::new("Changes apply after restart.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .children(plugin_rows)
            .child(Self::heading("Add-ons"))
            .children(addon_rows)
            .child(
                Button::new("open-addons", "Open folder").on_click(|_, _, cx| {
                    cx.reveal_path(&contributions::addons_dir());
                }),
            )
    }
}

impl EventEmitter<PanelEvent> for ModulesPanel {}

impl Focusable for ModulesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for ModulesPanel {
    fn persistent_name() -> &'static str {
        "ZedppModulesPanel"
    }

    fn panel_key() -> &'static str {
        "ZedppModulesPanel"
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
        Some(IconName::Blocks)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Modules")
    }

    fn toggle_action(&self) -> Box<dyn gpui::Action> {
        Box::new(ToggleModules)
    }

    fn activation_priority(&self) -> u32 {
        51
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_core_languages_and_filters() {
        let names = ["Zig", "Python", "Ada", "C++", "Rust"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            ordered_languages(names.clone(), ""),
            ["C++", "Rust", "Python", "Ada", "Zig"].map(String::from)
        );
        assert_eq!(ordered_languages(names, "PY"), ["Python".to_string()]);
    }

    #[test]
    fn plugins_json_round_trip_keeps_other_keys() {
        let directory =
            std::env::temp_dir().join(format!("zedpp-modules-test-{}", std::process::id()));
        let path = directory.join("plugins.json");
        assert!(read_disabled_plugins(&path).is_empty());
        std::fs::create_dir_all(&directory).log_err();
        std::fs::write(&path, r#"{"other": 1}"#).log_err();
        write_disabled_plugins(&path, &["a".to_string(), "b".to_string()]).log_err();
        assert_eq!(read_disabled_plugins(&path), ["a", "b"]);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(text.contains("\"other\""));
        std::fs::remove_dir_all(&directory).log_err();
    }
}
