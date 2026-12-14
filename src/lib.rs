//! AgentCode's library surface.
//!
//! The editor logic lives here so benchmarks and integration tests can reach
//! the hot paths (color scans, session serialization, indent detection) without
//! opening a window. The binary in `src/main.rs` is a thin shell over these
//! modules.

use std::path::PathBuf;

pub mod activation;
pub mod agent;
pub mod assets;
pub mod color_values;
pub mod diff;
pub mod document;
pub mod file_index;
pub mod file_search;
pub mod file_tree;
pub mod kit;
pub mod language;
pub mod line_ops;
pub mod links;
pub mod llm;
pub mod minimap;
pub mod session;
pub mod sidebar;
pub mod single_instance;
pub mod storage;
pub mod tab_color;
pub mod terminal;
pub mod text_format;
pub mod theme;
pub mod word_complete;
pub mod workspace;

/// Vendored from the Kit: UI observation helpers for widget tests.
#[cfg(test)]
#[allow(dead_code, unused_imports, clippy::all)]
pub(crate) mod kit_test;

/// Build a keybinding, resolving `secondary-` for the host platform.
pub fn kb<A: gpui::Action>(
    keystrokes: &str,
    action: A,
    context: Option<&str>,
    cx: &gpui::App,
) -> gpui::KeyBinding {
    let context_predicate =
        context.map(|c| std::rc::Rc::new(gpui::KeyBindingContextPredicate::parse(c).unwrap()));
    gpui::KeyBinding::load(
        keystrokes,
        Box::new(action),
        context_predicate,
        false,
        None,
        cx,
    )
    .unwrap()
}
/// Where the user home directory is, when the platform can tell us.
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}
