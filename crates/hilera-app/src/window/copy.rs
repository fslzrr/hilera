//! The buttons that copy a fact of a job, because GPUI cannot select text.

use std::time::Duration;

use gpui::{
    App, ClipboardItem, IntoElement, RenderOnce, Role, SharedString, Task, Window, div, prelude::*,
    px,
};
use hilera_core::dashboard::JobView;

use super::theme::Theme;

/// How long a button shows that it copied.
const SHOWN: Duration = Duration::from_secs(2);

/// A button that copies one text.
///
/// The list can move just before a click, as for the buttons that cancel a job. But this button
/// always accepts the click: a wrong copy changes no job, the button beside the copied text shows
/// "Copied", and a second click corrects it.
#[derive(IntoElement)]
pub(super) struct CopyButton {
    id: SharedString,
    name: &'static str,
    text: String,
    theme: Theme,
}

/// `name` is the name of the fact, for example "Folder".
pub(super) fn copy_button(
    name: &'static str,
    text: String,
    job: &JobView,
    theme: Theme,
) -> CopyButton {
    CopyButton {
        id: format!("copy-{}-{}", name.to_lowercase(), job.id).into(),
        name,
        text,
        theme,
    }
}

/// The timer that ends "Copied". It is `None` if the button shows "Copy".
#[derive(Default)]
struct Copied(Option<Task<()>>);

impl RenderOnce for CopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            name,
            text,
            theme,
        } = self;
        // GPUI forgets this when the button disappears.
        let copied = window.use_keyed_state(id.clone(), cx, |_, _| Copied::default());
        let is_copied = copied.read(cx).0.is_some();
        let label = if is_copied { "Copied" } else { "Copy" };
        let selector = match is_copied {
            true => id.replacen("copy", "copied", 1),
            false => id.to_string(),
        };
        div()
            .id(id)
            .debug_selector(move || selector)
            .role(Role::Button)
            .aria_label(format!("{label}: {name}"))
            .tab_index(0)
            .cursor_pointer()
            .flex_none()
            // The same size for both labels and the height of one line, so that nothing moves.
            .w(px(56.))
            .h(px(19.))
            .line_height(px(17.))
            .text_size(px(12.))
            .text_center()
            .whitespace_nowrap()
            .border_1()
            .border_color(theme.soft)
            .text_color(if is_copied { theme.ink } else { theme.soft })
            // The soft color is not readable on two tints, which a button of the active job has.
            .hover(|style| style.bg(theme.tint).text_color(theme.ink))
            .focus_visible(|style| style.border_color(theme.signal))
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                copied.update(cx, |copied, cx| {
                    // A new click drops the old timer, so the time starts again.
                    copied.0 = Some(cx.spawn(async move |copied, cx| {
                        cx.background_executor().timer(SHOWN).await;
                        let _ = copied.update(cx, |copied, cx| {
                            copied.0 = None;
                            cx.notify();
                        });
                    }));
                    cx.notify();
                });
            })
            .child(label)
    }
}
