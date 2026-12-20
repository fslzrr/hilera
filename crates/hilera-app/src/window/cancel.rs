//! The part of a job that cancels it.

use gpui::{App, Context, Div, FontWeight, Role, Stateful, Window, div, prelude::*, px};
use hilera_core::dashboard::JobView;

use super::{MainWindow, theme::Theme};
use crate::cancel::{Cancels, State};

type Action = fn(&mut Cancels, &JobView, &mut Context<Cancels>);

impl MainWindow {
    /// The button, the question, the progress or the error. The button is visible only with the
    /// details of the job.
    pub(super) fn cancel_job(
        &self,
        job: &JobView,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let cancels = Cancels::global(cx);
        let state = cancels.read(cx).state(job);
        if state.is_none() && !self.open.contains(&job.id) {
            return None;
        }
        let row = div()
            .flex()
            .items_center()
            .gap_2()
            .pt_2()
            .text_size(px(13.));
        // The text is at the place of the button. A double click on the button thus cannot stop an
        // active job without an answer to the question.
        let text = |text: String| div().flex_1().min_w_0().child(text);
        Some(match state {
            None => row.child(button("cancel", "Cancel Job", job, theme, Cancels::request)),
            Some(State::Asks) => row
                .child(text("This job is active. Stop it now?".into()))
                .child(button("keep", "Keep Job", job, theme, Cancels::dismiss))
                .child(
                    button("stop", "Stop Job", job, theme, Cancels::confirm)
                        .border_color(theme.warning)
                        .text_color(theme.warning),
                ),
            Some(State::Stops) => row
                .text_color(theme.soft)
                .child(text("Stopping… This can take up to 2 minutes.".into())),
            Some(State::Failed(error)) => row
                .child(text(format!("Cannot cancel the job: {error}")).text_color(theme.warning))
                .child(button("close", "Close", job, theme, Cancels::dismiss)),
        })
    }
}

fn button(
    id: &str,
    label: &'static str,
    job: &JobView,
    theme: Theme,
    action: Action,
) -> Stateful<Div> {
    let id = format!("{id}-{}", job.id);
    let job = job.clone();
    div()
        .id(gpui::SharedString::from(id))
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .cursor_pointer()
        .flex_none()
        .px_3()
        .py_1()
        .rounded(px(6.))
        .border_1()
        .border_color(theme.soft)
        .font_weight(FontWeight::SEMIBOLD)
        .hover(|style| style.bg(theme.tint))
        .focus_visible(|style| style.border_color(theme.signal))
        .on_click(move |_, _: &mut Window, cx: &mut App| {
            Cancels::global(cx).update(cx, |cancels, cx| action(cancels, &job, cx));
        })
        .child(label)
}
