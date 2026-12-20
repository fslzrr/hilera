//! The title bar on Linux desktops that do not draw one, for example GNOME with Wayland.
//!
//! GPUI asks the desktop for a title bar. If the desktop does not draw it, GPUI reports
//! `Decorations::Client`, and the window draws this bar. On macOS and on most other desktops, the
//! desktop draws the title bar, and the window draws nothing here.

use std::{cell::Cell, rc::Rc};

use gpui::{App, Decorations, FontWeight, MouseButton, Role, Window, div, prelude::*, px, svg};

use super::theme::{CROSS, Theme};
use crate::NAME;

/// True if the window must draw its own title bar.
pub(super) fn is_needed(window: &Window) -> bool {
    matches!(window.window_decorations(), Decorations::Client { .. })
}

/// The bar with the name of the app and a close button. A drag on the bar moves the window, a
/// double click maximizes or restores it, and a right click opens the menu of the desktop for the
/// window.
pub(super) fn title_bar(theme: Theme, window: &mut Window, cx: &mut App) -> impl IntoElement {
    // True from a press on the bar until the mouse moves or the button goes up. A move starts only
    // when the mouse moves, so that a simple click or a double click starts no move.
    let pressed = window.use_keyed_state("title-bar", cx, |_, _| Rc::new(Cell::new(false)));
    let pressed = pressed.read(cx).clone();
    let (on_down, on_move, on_up, on_up_out) =
        (pressed.clone(), pressed.clone(), pressed.clone(), pressed);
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
        // Without these, a press on the button also counts as a press on the bar.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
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
        .on_mouse_down(MouseButton::Left, move |_, _, _| on_down.set(true))
        .on_mouse_move(move |event, window, _| {
            if event.pressed_button == Some(MouseButton::Left) && on_move.replace(false) {
                window.start_window_move();
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, _, _| on_up.set(false))
        .on_mouse_up_out(MouseButton::Left, move |_, _, _| on_up_out.set(false))
        .on_click(|event, window, _| {
            if event.click_count() == 2 {
                window.zoom_window();
            }
        })
        .on_mouse_down(MouseButton::Right, |event, window, _| {
            window.show_window_menu(event.position);
        })
        .child(div().font_weight(FontWeight::BOLD).child(NAME))
        .child(close)
}
