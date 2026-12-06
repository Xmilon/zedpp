//! JetBrains-style scratch files: an untitled buffer that gets a real language is saved under the
//! data dir's `scratches/`, so language servers (which need a file) attach to it.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Context as _, Result};
use editor::Editor;
use gpui::{App, AppContext as _, Entity, TaskExt as _};
use language::{Buffer, BufferEvent};
use project::{Project, ProjectPath};

pub fn init(cx: &mut App) {
    cx.observe_new(|editor: &mut Editor, _, cx| {
        if !editor.mode().is_full() {
            return;
        }
        let Some(project) = editor.project().map(|project| project.downgrade()) else { return };
        let Some(buffer) = editor.buffer().read(cx).as_singleton() else { return };
        let started = Rc::new(Cell::new(false));
        cx.subscribe(&buffer, move |_, buffer, event, cx| {
            if !matches!(event, BufferEvent::LanguageChanged(true)) || started.get() {
                return;
            }
            // Weak: the project owns this buffer, a strong handle here would keep both alive.
            if let Some(project) = project.upgrade() {
                started.set(true);
                save_as_scratch(&project, buffer, cx);
            }
        })
        .detach();
    })
    .detach();
}

fn save_as_scratch<T: 'static>(
    project: &Entity<Project>,
    buffer: Entity<Buffer>,
    cx: &mut gpui::Context<T>,
) {
    let extension = {
        let buffer = buffer.read(cx);
        let project = project.read(cx);
        if buffer.file().is_some() || !project.is_local() {
            return;
        }
        let Some(suffix) = buffer
            .language()
            .and_then(|language| language.path_suffixes().first().cloned())
        else {
            return;
        };
        suffix.to_string()
    };
    let project = project.clone();
    cx.spawn(async move |_, cx| {
        let path = cx
            .background_spawn(async move { free_scratch_path(&extension) })
            .await?;
        let (worktree, relative_path) = project
            .update(cx, |project, cx| project.find_or_create_worktree(&path, false, cx))
            .await?;
        let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());
        project
            .update(cx, |project, cx| {
                project.save_buffer_as(
                    buffer,
                    ProjectPath { worktree_id, path: relative_path },
                    cx,
                )
            })
            .await
    })
    .detach_and_log_err(cx);
}

fn free_scratch_path(extension: &str) -> Result<PathBuf> {
    let directory = paths::data_dir().join("scratches");
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("creating {}", directory.display()))?;
    (1..)
        .map(|number| directory.join(format!("scratch_{number}.{extension}")))
        .find(|path| !path.exists())
        .context("no free scratch file name")
}
