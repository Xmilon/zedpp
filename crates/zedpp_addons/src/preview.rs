//! Status-bar button that toggles a live-reloading browser preview of the project.
//! The server and window are handled by the `zedpp-preview` script (installed by the zedpp installer).

use std::path::PathBuf;

use gpui::{App, Entity, actions};
use project::Project;
use ui::{Tooltip, prelude::*};
use workspace::{ItemHandle, StatusItemView, Workspace};

actions!(
    zedpp_preview,
    [
        /// Starts or stops the live browser preview of the project.
        Toggle
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else { return };
        // Hold the project, not the workspace: the status bar calls us while the workspace is mid-update.
        let project = workspace.project().clone();
        let button = cx.new(|_| PreviewButton {
            project,
            active_file: None,
            running: false,
        });
        let action_button = button.clone();
        workspace.register_action(move |_, _: &Toggle, _, cx| {
            action_button.update(cx, |button, cx| button.toggle(cx));
        });
        workspace.status_bar().update(cx, |status_bar, cx| {
            status_bar.add_right_item(button, window, cx);
        });
    })
    .detach();
}

struct PreviewButton {
    project: Entity<Project>,
    active_file: Option<PathBuf>,
    running: bool,
}

impl PreviewButton {
    fn project_root(&self, cx: &App) -> Option<PathBuf> {
        let project = self.project.read(cx);
        let worktree = project.visible_worktrees(cx).next()?;
        Some(worktree.read(cx).abs_path().to_path_buf())
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project_root(cx) else { return };
        let mut command = std::process::Command::new("zedpp-preview");
        command.arg("toggle").arg(&root);
        if let Some(file) = &self.active_file {
            command.arg(file);
        }
        // The script returns quickly; run it off the UI thread anyway.
        cx.background_spawn(async move {
            if let Err(error) = command.status() {
                log::error!("zedpp-preview failed to start: {error}");
            }
        })
        .detach();
        self.running = !self.running;
        cx.notify();
    }
}

impl Render for PreviewButton {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (icon, tooltip) = if self.running {
            (IconName::EyeOff, "Stop live preview")
        } else {
            (IconName::Eye, "Live preview (opens a window that reloads on save)")
        };
        IconButton::new("zedpp-preview", icon)
            .icon_size(IconSize::Small)
            .toggle_state(self.running)
            .tooltip(Tooltip::text(tooltip))
            .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
    }
}

impl StatusItemView for PreviewButton {
    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        None
    }

    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_file = active_pane_item
            .and_then(|item| item.project_path(cx))
            .and_then(|path| self.project.read(cx).absolute_path(&path, cx));
    }
}
