//! The small slice of the Kit facade this crate uses directly.

use gpui::{AnyWindowHandle, App, AppContext as _, Entity, Render, Result, Window, WindowOptions};

/// Opens a platform application, as `gpui-kit` did.
pub fn application() -> gpui::Application {
    gpui_platform::application()
}

/// Initializes the component library (and `gpui-base` with it).
pub fn init(cx: &mut App) {
    gpui_component::init(cx);
}

/// Opens a window wrapped in `gpui-base`'s Root.
pub fn open_window<V: Render>(
    options: WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
) -> Result<(AnyWindowHandle, Entity<V>)> {
    let mut built = None;
    let window = cx.open_window(options, |window, cx| {
        let view = build(window, cx);
        built = Some(view.clone());
        cx.new(|cx| gpui_base::Root::new(view, window, cx))
    })?;
    Ok((
        window.into(),
        built.expect("open_window ran its build closure"),
    ))
}
