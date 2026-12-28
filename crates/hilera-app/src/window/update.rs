//! The button that installs a new version, and the messages about it.

use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, Role, SharedString, Stateful, div, prelude::*,
};

use super::theme::Theme;
use crate::update::{Owner, PAGE, State, Updates, Version};

/// The right side of the first line: the new version, this version and the switch.
pub(super) fn version(theme: Theme, cx: &App) -> Div {
    let line = div().flex().flex_none().items_center().gap_3();
    let this = format!("Version {}", Version::current());
    let Some(updates) = Updates::global(cx) else {
        return line.child(this);
    };
    let updates = updates.read(cx);
    let switch = if updates.is_on() { "on" } else { "off" };
    line.children(offer(updates, theme)).child(this).child(
        button("update-switch", format!("Updates: {switch}"), theme)
            .text_color(theme.soft)
            .on_click(|_, _, cx| change(cx, Updates::toggle)),
    )
}

/// What the user can do about a new version. It is `None` if there is no new version.
fn offer(updates: &Updates, theme: Theme) -> Option<AnyElement> {
    let text = |text: String| Some(div().text_color(theme.ink).child(text).into_any_element());
    let release = match &updates.state {
        State::Current => return None,
        State::Downloads(release, percent) => {
            return text(format!("Downloads {}: {percent}%", release.version));
        }
        State::Installs(release) => return text(format!("Installs {}…", release.version)),
        State::Available(release) | State::Failed(release, _) => release,
    };
    let version = release.version;
    let button = match &updates.owner {
        Owner::App(_) => button("update", format!("Update to {version}"), theme)
            .on_click(|_, _, cx| change(cx, Updates::install)),
        Owner::Manager(command) => {
            return text(format!("Version {version} is available: {command}"));
        }
        Owner::Developer => button("update-page", format!("See version {version}"), theme)
            .on_click(|_, _, cx| cx.open_url(PAGE)),
    };
    let button = button.border_color(theme.signal).text_color(theme.signal);
    Some(button.into_any_element())
}

/// The reason why an update failed.
pub(super) fn notice(theme: Theme, cx: &App) -> Option<Div> {
    let updates = Updates::global(cx)?;
    let State::Failed(release, error) = &updates.read(cx).state else {
        return None;
    };
    let text = format!(
        "Cannot update to {}: {error}. You still have version {}.",
        release.version,
        Version::current()
    );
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
            .text_color(theme.warning)
            .child(div().flex_1().min_w_0().child(text))
            .child(
                button("update-by-hand", "Download by Hand", theme)
                    .on_click(|_, _, cx| cx.open_url(PAGE)),
            )
            .child(
                button("update-close", "Close", theme)
                    .on_click(|_, _, cx| change(cx, Updates::dismiss)),
            ),
    )
}

fn change(cx: &mut App, action: fn(&mut Updates, &mut gpui::Context<Updates>)) {
    if let Some(updates) = Updates::global(cx) {
        updates.update(cx, action);
    }
}

fn button(id: &'static str, label: impl Into<SharedString>, theme: Theme) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .debug_selector(move || id.into())
        .role(Role::Button)
        .aria_label(label.clone())
        .tab_index(0)
        .cursor_pointer()
        .flex_none()
        .px_2()
        .border_1()
        .border_color(theme.soft)
        .text_color(theme.ink)
        .font_weight(FontWeight::SEMIBOLD)
        .hover(move |style| style.bg(theme.tint).text_color(theme.ink))
        .focus_visible(move |style| style.border_color(theme.signal))
        .child(label)
}
