//! The card with the active jobs and the waiting jobs.

use gpui::{
    Context, Div, FontWeight, IntoElement, Role, SharedString, Stateful, Svg, Window, div,
    prelude::*, px, relative, svg,
};
use hilera_core::dashboard::{Active, JobView, Snapshot, clock, duration};

use super::{
    MainWindow, card, details, gigabytes, heading, tag,
    theme::{MONO, TRIANGLE, Theme},
};

impl MainWindow {
    pub(super) fn queue_card(
        &self,
        snapshot: &Snapshot,
        now: f64,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let active: Vec<_> = snapshot
            .active
            .iter()
            .map(|active| self.active_job(active, now, theme, cx).into_any_element())
            .collect();
        let is_idle = active.is_empty();
        let starts = snapshot.schedule(now).starts;
        let rows = snapshot.waiting.iter().zip(starts).enumerate();
        let rows: Vec<_> = rows
            .map(|(n, (job, start))| self.waiting_job(n + 1, job, start, theme, cx))
            .collect();
        let is_empty = rows.is_empty();
        card(theme)
            .flex_grow(7.)
            .flex_basis(px(0.))
            .px_0()
            .pb_0()
            .child(heading("Now and next").px_4().pb_2())
            .child(
                div()
                    .id("jobs")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(active)
                    .when(is_idle, |this| {
                        this.child(no_active_job(snapshot, now, theme))
                    })
                    .child(div().px_4().children(rows).when(is_empty, |this| {
                        let text = div().py_3().text_color(theme.soft);
                        this.child(text.child("No job waits."))
                    })),
            )
    }

    fn active_job(
        &self,
        active: &Active,
        now: f64,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let job = &active.job;
        let ran = now - job.started.unwrap_or(now);
        let time = div()
            .flex_none()
            .text_right()
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                div()
                    .font_family(MONO)
                    .text_size(px(32.))
                    .line_height(px(36.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.signal)
                    .child(clock(ran)),
            )
            .child(job.time_left(now));
        let bar = job.expected.map(|expected| {
            let part = (ran / expected.max(1.0)).clamp(0.0, 1.0) as f32;
            div()
                .mt_2()
                .h(px(8.))
                .bg(theme.signal.opacity(0.28))
                .child(div().h_full().w(relative(part)).bg(theme.signal))
        });
        let usage = active.usage.map(|usage| {
            let (cpu, memory) = (usage.cpu.round(), gigabytes(usage.memory));
            let text = format!("{cpu}% CPU (100% is one core), {memory} memory");
            ("Uses", text)
        });
        let is_open = self.open.contains(&job.id);
        let cancel = if active.has_queue {
            self.cancel_job(job, theme, cx)
        } else {
            let text = "Cannot cancel this job: its queue process is gone.";
            let text = div().pt_2().text_size(px(13.)).child(text);
            is_open.then(|| text.text_color(theme.soft))
        };
        div()
            .flex_none()
            .px_4()
            .py_3()
            .bg(theme.tint)
            .when(active.is_beside, |this| {
                this.border_t_1().border_color(theme.ink.opacity(0.25))
            })
            .child(self.button(active_mark(theme), theme.signal, job, time, true, theme, cx))
            .children(bar)
            .children((!active.steps.is_empty()).then(|| steps(active, now, theme)))
            .when(is_open, |this| this.child(details(job, usage, theme)))
            .children(cancel)
    }

    fn waiting_job(
        &self,
        number: usize,
        job: &JobView,
        start: Option<f64>,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let start = match start {
            None => "later".to_string(),
            Some(start) if start < 30.0 => "next".to_string(),
            Some(start) => format!("in {}", duration(start)),
        };
        let runs = match job.expected {
            Some(time) => format!("runs {}", duration(time)),
            None => "time not known".to_string(),
        };
        let time = div()
            .flex_none()
            .text_right()
            .text_size(px(13.))
            .text_color(theme.soft)
            .child(
                div()
                    .font_family(MONO)
                    .text_size(px(16.))
                    .line_height(px(22.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.ink)
                    .child(start),
            )
            .child(runs);
        let number = number.to_string();
        div()
            .py_2()
            .border_t_1()
            .border_color(theme.line)
            .child(self.button(number, theme.soft, job, time, false, theme, cx))
            .when(self.open.contains(&job.id), |this| {
                this.child(details(job, None, theme))
            })
            .children(self.cancel_job(job, theme, cx))
    }

    /// The main line of a job. A click shows or hides the details.
    #[allow(clippy::too_many_arguments)]
    fn button(
        &self,
        mark: impl IntoElement,
        mark_color: gpui::Hsla,
        job: &JobView,
        time: Div,
        is_active: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = job.id.clone();
        job_button(job, theme)
            .aria_expanded(self.open.contains(&id))
            .on_click(cx.listener(move |this, _, _: &mut Window, cx| this.toggle(&id, cx)))
            .child(
                div()
                    .flex_none()
                    // The number of a waiting job can have more than one digit.
                    .min_w(px(28.))
                    .whitespace_nowrap()
                    .font_family(MONO)
                    .text_size(px(17.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(mark_color)
                    .child(mark),
            )
            .child(tag(job, theme))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .line_clamp(2)
                            .text_ellipsis()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(is_active, |this| {
                                this.text_size(px(17.)).line_height(px(21.))
                            })
                            .child(one_line(&job.title())),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .text_color(theme.soft)
                            .child(one_line(&job.subtitle())),
                    ),
            )
            .child(time)
    }
}

/// The mark of an active job. It is not the character "▶": the fonts do not have it, and Linux can
/// then show an emoji with its own color.
fn active_mark(theme: Theme) -> Svg {
    svg().data(TRIANGLE).size(px(12.)).text_color(theme.signal)
}

/// A line that a click or the keyboard can open.
pub(super) fn job_button(job: &JobView, theme: Theme) -> Stateful<Div> {
    div()
        .id(SharedString::from(job.id.clone()))
        .role(Role::Button)
        .aria_label(job.name.clone())
        .tab_index(0)
        .cursor_pointer()
        .flex()
        .items_center()
        .gap_3()
        .border_2()
        .border_color(gpui::transparent_black())
        .focus_visible(|style| style.border_color(theme.signal))
}

pub(super) fn one_line(text: &str) -> String {
    text.replace('\n', " ")
}

fn no_active_job(snapshot: &Snapshot, now: f64, theme: Theme) -> Div {
    let last = snapshot
        .finished
        .iter()
        .find_map(|job| job.run_time().and(job.ended));
    let text = match last {
        Some(end) => format!("The last job finished {} ago.", duration(now - end.time)),
        None => "No job is running.".to_string(),
    };
    div()
        .flex_none()
        .px_4()
        .py_3()
        .bg(theme.tint)
        .child(
            heading("The computer is free")
                .text_size(px(17.))
                .line_height(px(21.)),
        )
        .child(div().text_size(px(13.)).text_color(theme.soft).child(text))
}

/// Each step ends when the next one starts. The last one still runs.
fn steps(active: &Active, now: f64, theme: Theme) -> Div {
    let ends = active.steps.iter().skip(1).map(|next| Some(next.since));
    let steps = active.steps.iter().zip(ends.chain([None]));
    div()
        .mt_2()
        .flex()
        .flex_wrap()
        .gap_1()
        .children(steps.map(|(step, end)| {
            let time = match end {
                Some(end) => duration(end - step.since),
                None => clock(now - step.since),
            };
            div()
                .px_2()
                .border_1()
                .font_family(MONO)
                .font_weight(FontWeight::MEDIUM)
                .text_size(px(12.))
                .border_color(theme.ink.opacity(0.25))
                .when(end.is_none(), |this| {
                    this.border_color(theme.signal)
                        .text_color(theme.signal)
                        .font_weight(FontWeight::BOLD)
                })
                .child(format!("{} {time}", step.name))
        }))
}
