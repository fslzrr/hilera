//! What the user must know about the installation of the app and its command.

use gpui::{App, Div, FontWeight, IntoElement, Role, div, prelude::*};

use super::theme::Theme;
use crate::command::{Command, State};

pub(super) fn notice(theme: Theme, cx: &App) -> Option<Div> {
    let command = Command::global(cx)?;
    let (text, color) = match &command.read(cx).state {
        State::Hidden => return None,
        State::WrongFolder => (
            "This copy of Hilera is not the installed one. To use it, quit Hilera, drag this copy to the Applications folder and open it there.".into(),
            theme.ink,
        ),
        State::WrongName(name) => (
            format!("This app has the name \"{name}\", so it cannot add the command \"hilera\". Quit Hilera and rename the app to \"Hilera\" in the Applications folder. If another Hilera is there, delete it first. Then open the app again."),
            theme.ink,
        ),
        State::Installed => (
            "Hilera and the command \"hilera\" are installed. Open a new terminal to use the command.".into(),
            theme.ink,
        ),
        State::OtherShell => (
            "The command \"hilera\" is in ~/.local/bin. Add this folder to the PATH of your shell to use the command.".into(),
            theme.ink,
        ),
        State::Failed(error) => (
            format!("The command \"hilera\" is not ready: {error}"),
            theme.warning,
        ),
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
