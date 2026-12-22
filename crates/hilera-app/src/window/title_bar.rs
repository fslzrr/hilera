//! The title bar on Linux desktops that do not draw one, for example GNOME with Wayland.
//!
//! GPUI asks the desktop for a title bar. If the desktop does not draw it, GPUI reports
//! `Decorations::Client`, and the window draws this bar. On macOS and on most other desktops, the
//! desktop draws the title bar, and the window draws nothing here.

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Decorations, FontWeight, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role,
    Window, canvas, div, prelude::*, px, svg, transparent_black,
};

use super::theme::{CROSS, Theme};
use crate::NAME;

/// How far the mouse moves with the button down before the window moves. GPUI allows the same
/// distance between the two presses of a double click.
const DRAG_DISTANCE: Pixels = px(5.);

/// True if the window must draw its own title bar.
pub(super) fn is_needed(window: &Window) -> bool {
    matches!(window.window_decorations(), Decorations::Client { .. })
}

/// The bar with the name of the app and a close button. A drag on the bar moves the window, a
/// double click maximizes or restores it, and a right click opens the menu of the desktop for the
/// window.
pub(super) fn title_bar(theme: Theme, window: &mut Window, cx: &mut App) -> impl IntoElement {
    // The place of the press on the bar, until the button goes up or the window moves. When a move
    // starts, the desktop takes the mouse, and a double click is lost. So a small movement of the
    // hand must not start one.
    let press = window.use_keyed_state("title-bar-press", cx, |_, _| {
        Rc::new(Cell::new(None::<Point<Pixels>>))
    });
    let press = press.read(cx).clone();
    let on_down = press.clone();
    // These listen to the whole window, because the mouse can leave the low bar before the distance
    // is long enough.
    let drag = canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            let on_up = press.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                if !phase.capture() {
                    return;
                }
                if event.pressed_button != Some(MouseButton::Left) {
                    // The desktop did not report the release.
                    press.set(None);
                } else if let Some(start) = press.get()
                    && (event.position - start).magnitude() > f64::from(DRAG_DISTANCE)
                {
                    press.set(None);
                    window.start_window_move();
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, _| {
                if phase.capture() && event.button == MouseButton::Left {
                    on_up.set(None);
                }
            });
        },
    )
    .absolute()
    .size_0();
    let close = div()
        .id("close-window")
        .debug_selector(|| "close-window".into())
        .role(Role::Button)
        .aria_label("Close Window")
        .tab_index(0)
        .cursor_pointer()
        .absolute()
        .right(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded_full()
        .border_1()
        .border_color(transparent_black())
        .focus_visible(|style| style.border_color(theme.signal))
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
        .on_mouse_down(MouseButton::Left, move |event, _, _| {
            on_down.set(Some(event.position))
        })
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
        .child(drag)
}
