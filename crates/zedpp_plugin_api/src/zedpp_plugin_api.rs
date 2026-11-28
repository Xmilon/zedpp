//! The Zed++ plugin API.
//!
//! A plugin is a Rust crate in `plugins/<name>/` that exposes one `static PLUGIN: &dyn Plugin`.
//! Plugins never patch Zed: they declare what they contribute, and the host wires it in. The
//! model is ECS-like:
//!
//! - **Systems** run against an entity type when it appears: [`PluginApp::on_workspace`] runs for
//!   every workspace window (register actions, add panels, status bar items, open items),
//!   [`PluginApp::on_title_bar`] for every title bar.
//! - **Components** are what systems attach to those entities: panels, status items, actions,
//!   context-menu entries ([`PluginApp::context_menu`]), title bar views.
//! - **Resources** are shared state: any `gpui::Global` type a plugin inserts with
//!   [`PluginApp::insert_resource`], readable by other plugins that depend on its crate.
//!
//! Plugins are compiled into Zed++ (Rust has no stable plugin ABI), so installing one means a
//! rebuild of about a minute. `zedpp-plugin install <git url>` does all of that.
//! A plugin listed in `~/.config/zed/zedpp/plugins.json` under `"disabled"` is not started.

use std::path::PathBuf;

use editor::{ContextMenuExtensions, Editor};
use gpui::{Action, App, Context, Global, SharedString, Window, actions};
use serde::Deserialize;
use title_bar::TitleBar;
use workspace::Workspace;

/// Bumped when the API changes incompatibly; plugins declare the version they were written for.
pub const API_VERSION: u32 = 1;

#[derive(Clone, Debug)]
pub struct Manifest {
    /// Unique id, also the folder and crate name (`window_builder`).
    pub id: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub description: &'static str,
    pub api_version: u32,
}

pub trait Plugin: Sync {
    fn manifest(&self) -> Manifest;
    /// Called once at startup: declare systems, components and resources here.
    fn build(&self, app: &mut PluginApp);
}

type WorkspaceSystem = Box<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;
type TitleBarSystem = Box<dyn Fn(&mut TitleBar, &mut Window, &mut Context<TitleBar>)>;

/// What a plugin's `build` gets: the place to declare everything it adds.
pub struct PluginApp<'a> {
    cx: &'a mut App,
    plugin: &'static str,
}

impl PluginApp<'_> {
    /// Raw access for anything the API does not wrap (global actions, settings, observers).
    pub fn cx(&mut self) -> &mut App {
        self.cx
    }

    pub fn plugin_id(&self) -> &'static str {
        self.plugin
    }

    /// Runs `system` for every workspace window, now and later.
    pub fn on_workspace(&mut self, system: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static) {
        self.cx.default_global::<Registry>().workspace_systems.push(Box::new(system));
    }

    /// Runs `system` for every title bar (use `TitleBar::add_extra_item` to put a view there).
    pub fn on_title_bar(&mut self, system: impl Fn(&mut TitleBar, &mut Window, &mut Context<TitleBar>) + 'static) {
        self.cx.default_global::<Registry>().title_bar_systems.push(Box::new(system));
    }

    /// Adds entries to the top of the editor's right-click menu.
    pub fn context_menu(
        &mut self,
        provider: impl Fn(&Editor, &App) -> Vec<(SharedString, Box<dyn Action>)> + 'static,
    ) {
        self.cx.default_global::<ContextMenuExtensions>().0.push(Box::new(provider));
    }

    /// Shared state other plugins can read with `cx.global::<T>()`.
    pub fn insert_resource<T: Global>(&mut self, resource: T) {
        self.cx.set_global(resource);
    }
}

#[derive(Default)]
struct Registry {
    loaded: Vec<Manifest>,
    skipped: Vec<(Manifest, String)>,
    workspace_systems: Vec<WorkspaceSystem>,
    title_bar_systems: Vec<TitleBarSystem>,
    started: bool,
}

impl Global for Registry {}

actions!(
    zedpp_plugins,
    [
        /// Shows the installed Zed++ plugins.
        ShowInstalled
    ]
);

#[derive(Default, Deserialize)]
struct PluginSettings {
    #[serde(default)]
    disabled: Vec<String>,
}

pub fn settings_file() -> PathBuf {
    paths::config_dir().join("zedpp").join("plugins.json")
}

fn disabled() -> Vec<String> {
    std::fs::read_to_string(settings_file())
        .ok()
        .and_then(|text| serde_json_lenient::from_str::<PluginSettings>(&text).ok())
        .unwrap_or_default()
        .disabled
}

/// Starts `plugins` (called once by the generated `zedpp_plugins` crate).
pub fn start(plugins: &[&'static dyn Plugin], cx: &mut App) {
    let disabled = disabled();
    for plugin in plugins {
        let manifest = plugin.manifest();
        let skip = if manifest.api_version != API_VERSION {
            Some(format!(
                "written for plugin API {}, this Zed++ has {API_VERSION}",
                manifest.api_version
            ))
        } else if disabled.iter().any(|id| id == manifest.id) {
            Some("disabled in plugins.json".to_string())
        } else if cx.default_global::<Registry>().loaded.iter().any(|loaded| loaded.id == manifest.id) {
            Some("a plugin with this id is already loaded".to_string())
        } else {
            None
        };
        if let Some(reason) = skip {
            log::info!("zedpp plugin {} not started: {reason}", manifest.id);
            cx.default_global::<Registry>().skipped.push((manifest, reason));
            continue;
        }
        plugin.build(&mut PluginApp { cx, plugin: manifest.id });
        cx.default_global::<Registry>().loaded.push(manifest);
    }
    if std::mem::replace(&mut cx.default_global::<Registry>().started, true) {
        return;
    }
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else { return };
        workspace.register_action(|workspace, _: &ShowInstalled, _, cx| show_installed(workspace, cx));
        // Systems are taken out while they run, so a system may itself use the registry.
        let systems = std::mem::take(&mut cx.global_mut::<Registry>().workspace_systems);
        for system in &systems {
            system(workspace, window, cx);
        }
        cx.global_mut::<Registry>().workspace_systems = systems;
    })
    .detach();
    cx.observe_new(|title_bar: &mut TitleBar, window, cx| {
        let Some(window) = window else { return };
        let systems = std::mem::take(&mut cx.global_mut::<Registry>().title_bar_systems);
        for system in &systems {
            system(title_bar, window, cx);
        }
        cx.global_mut::<Registry>().title_bar_systems = systems;
    })
    .detach();
}

/// Loaded plugins, for other plugins that want to list them.
pub fn loaded(cx: &App) -> Vec<Manifest> {
    cx.try_global::<Registry>().map(|registry| registry.loaded.clone()).unwrap_or_default()
}

fn show_installed(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let registry = cx.default_global::<Registry>();
    let mut text = String::from("Zed++ plugins:\n");
    for manifest in &registry.loaded {
        text.push_str(&format!("✓ {} {} — {}\n", manifest.name, manifest.version, manifest.description));
    }
    for (manifest, reason) in &registry.skipped {
        text.push_str(&format!("✗ {} — {reason}\n", manifest.name));
    }
    if registry.loaded.is_empty() && registry.skipped.is_empty() {
        text.push_str("none. Install one with: zedpp-plugin install <git url>\n");
    }
    struct PluginList;
    workspace.show_toast(
        workspace::Toast::new(workspace::notifications::NotificationId::unique::<PluginList>(), text),
        cx,
    );
}
