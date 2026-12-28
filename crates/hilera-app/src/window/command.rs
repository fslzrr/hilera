//! What the user must know about the installation of the app and its command.

use gpui::{App, Div, FontWeight, IntoElement, Role, div, prelude::*};

use super::theme::Theme;
use crate::command::{Command, State};

pub(super) fn notice(theme: Theme, cx: &App) -> Option<Div> {
    let command = Command::global(cx)?;
    let state = &command.read(cx).state;
    let text = state.message()?;
    let color = match state {
        State::Failed(_) => theme.warning,
        _ => theme.ink,
    };
    Some(
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_1()
            .border_color(theme.line)
            .bg(theme.surface)
            .text_color(color)
            .child(div().flex_1().min_w_0().child(text))
            .child(close_button(theme)),
    )
}

fn close_button(theme: Theme) -> impl IntoElement {
    let label = "Close";
    div()
        .id(label)
        .debug_selector(move || label.into())
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .cursor_pointer()
        .flex_none()
        .px_3()
        .py_1()
        .border_1()
        .border_color(theme.soft)
        .text_color(theme.ink)
        .font_weight(FontWeight::SEMIBOLD)
        .hover(|style| style.bg(theme.tint))
        .focus_visible(|style| style.border_color(theme.signal))
        .on_click(move |_, _, cx| {
            if let Some(command) = Command::global(cx) {
                command.update(cx, Command::hide);
            }
        })
        .child(label)
}
