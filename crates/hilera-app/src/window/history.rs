//! The card with the finished jobs.

use gpui::{Context, Div, FontWeight, IntoElement, div, list, prelude::*, px};
use hilera_core::dashboard::{JobView, Snapshot, duration};

use super::{
    MainWindow, card, details, gigabytes, heading, length,
    queue::{job_button, one_line},
    tag,
    theme::{MONO, Theme},
    time_text,
};

impl MainWindow {
    pub(super) fn history_card(
        &self,
        snapshot: &Snapshot,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let card = card(theme)
            .flex_grow(4.)
            .flex_basis(px(0.))
            .pb_0()
            .child(heading("Finished jobs, last 7 days").pb_2());
        if snapshot.finished.is_empty() {
            return card.child(div().text_color(theme.soft).child("No finished job yet."));
        }
        let finished = snapshot.finished.clone();
        let open = self.open.clone();
        let this = cx.weak_entity();
        let rows = list(self.history.clone(), move |row, _, _| {
            // The list can have one job more than the facts for a moment.
            let Some(job) = finished.get(row) else {
                return div().into_any_element();
            };
            let (this, id) = (this.clone(), job.id.clone());
            let is_open = open.contains(&job.id);
            let button = job_button(job, theme)
                .aria_expanded(is_open)
                .on_click(move |_, _, cx| {
                    let _ = this.update(cx, |this, cx| this.toggle(&id, cx));
                });
            div()
                .py_1()
                .border_t_1()
                .border_color(theme.line)
                .child(cells(button, job, theme))
                .when(is_open, |this| {
                    this.child(details(job, used(job), theme).pb_2())
                })
                .into_any_element()
        });
        card.child(
            div()
                .flex()
                .gap_3()
                .pb_1()
                // The border of a row.
                .px(px(2.))
                .text_size(px(13.))
                .text_color(theme.soft)
                .child(div().flex_none().w(px(112.)).child("Type"))
                .child(div().flex_1().min_w_0().child("Job and thread"))
                .child(div().flex_none().w(RESULT).child("Result"))
                .child(div().flex_none().w(TIME).child("Waited"))
                .child(div().flex_none().w(TIME).child("Ran"))
                .child(div().flex_none().w(TIME).child("Finished")),
        )
        .child(rows.flex_1().min_h_0())
    }
}

const RESULT: gpui::Pixels = px(150.);
const TIME: gpui::Pixels = px(84.);

/// What a job used until its end. Jobs of an older version do not have it.
fn used(job: &JobView) -> Option<(&'static str, String)> {
    let used = job.ended?.used?;
    let (time, memory) = (duration(used.cpu_time), gigabytes(used.peak_memory));
    Some(("Used", format!("{time} CPU time, at most {memory} memory")))
}

fn cells(row: impl ParentElement + IntoElement, job: &JobView, theme: Theme) -> impl IntoElement {
    let outcome = job.outcome();
    let last = job.ended.map_or(job.queued, |end| end.time);
    let time = |text: String| {
        div()
            .flex_none()
            .w(TIME)
            .font_family(MONO)
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(13.))
            .child(text)
    };
    row.child(tag(job, theme))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(one_line(&job.name)),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .text_color(theme.soft)
                        .child(one_line(&job.thread_text())),
                ),
        )
        .child(
            div()
                .flex_none()
                .w(RESULT)
                .text_size(px(13.))
                .when(outcome.is_bad(), |this| {
                    this.text_color(theme.warning).font_weight(FontWeight::BOLD)
                })
                .child(outcome.text()),
        )
        .child(time(length(job.started.map(|start| start - job.queued))))
        .child(time(length(job.run_time())))
        .child(time(time_text(last, "%a %H:%M")).text_color(theme.soft))
}
