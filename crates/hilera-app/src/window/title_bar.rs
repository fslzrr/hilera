//! The title bar on Linux desktops that do not draw one, for example GNOME with Wayland.
//!
//! GPUI asks the desktop for a title bar. If the desktop does not draw it, GPUI reports
//! `Decorations::Client`, and the window draws this bar. On macOS and on most other desktops, the
//! desktop draws the title bar, and the window draws nothing here.

use gpui::{Decorations, FontWeight, MouseButton, Role, Window, div, prelude::*, px, svg};

use super::theme::{CROSS, Theme};
use crate::NAME;

/// True if the window must draw its own title bar.
pub(super) fn is_needed(window: &Window) -> bool {
    matches!(window.window_decorations(), Decorations::Client { .. })
}

/// The bar with the name of the app and a close button. A drag on the bar moves the window, a
/// double click maximizes it, and a right click opens the menu of the desktop for the window.
pub(super) fn title_bar(theme: Theme) -> impl IntoElement {
    let close = div()
        .id("close-window")
        .debug_selector(|| "close-window".into())
        .role(Role::Button)
        .aria_label("Close Window")
        .cursor_pointer()
        .absolute()
        .right(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded_full()
        .hover(|style| style.bg(theme.tint))
        // Without this, the press also starts a move of the window.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, window, _| window.remove_window())
        .child(svg().data(CROSS).size(px(12.)).text_color(theme.ink));
    div()
        .id("title-bar")
        .debug_selector(|| "title-bar".into())
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(36.))
        .bg(theme.surface)
        .border_b_1()
        .border_color(theme.line)
        .on_mouse_down(MouseButton::Left, |event, window, _| {
            if event.click_count == 2 {
                window.zoom_window();
            } else {
                window.start_window_move();
            }
        })
        .on_mouse_down(MouseButton::Right, |event, window, _| {
            window.show_window_menu(event.position);
        })
        .child(div().font_weight(FontWeight::BOLD).child(NAME))
        .child(close)
}
