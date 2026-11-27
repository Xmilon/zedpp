//! Zed++ add-ons: native features compiled into the editor.
//!
//! Each add-on is a module with `pub fn init(cx: &mut App)`. It gets full access to Zed's UI:
//! panels, status-bar items, actions, editors. To add one: create `src/<name>.rs`,
//! then add `mod <name>;` and `<name>::init(cx);` below (or run `zedpp-dev new-addon <name>`).

use gpui::App;

mod database;
mod markdown;
mod preview;

pub fn init(cx: &mut App) {
    preview::init(cx);
    database::init(cx);
    markdown::init(cx);
}
