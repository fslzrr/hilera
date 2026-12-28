//! The content of the main window.
//!
//! - `queue`: the active jobs and the waiting jobs
//! - `command`: what the user must know about the installation on macOS
//! - `cancel`: the button that cancels a job
//! - `copy`: the buttons that copy a fact of a job
//! - `charts`: the CPU use of the last 30 minutes and the jobs of the last 12 hours
//! - `history`: the finished jobs of the last 7 days
//! - `title_bar`: the title bar on Linux desktops that do not draw one

mod cancel;
mod charts;
#[cfg(target_os = "macos")]
mod command;
mod copy;
mod history;
mod queue;
#[cfg(test)]
mod tests;
mod theme;
mod title_bar;

use std::{collections::HashSet, process::Command, rc::Rc, time::Duration};

use gpui::{
    App, Context, Div, FocusHandle, FontFeatures, FontWeight, IntoElement, ListAlignment,
    ListState, Pixels, Render, SharedString, Window, div, prelude::*, px,
};
use hilera_core::{
    dashboard::{HEAVY_SPAN, JobView, Outside, Snapshot, duration},
    now,
};
use jiff::{Timestamp, tz::TimeZone};

use crate::{CloseWindow, cancel::Cancels, live::Live};
use copy::copy_button;
use theme::{Theme, icon};

pub struct MainWindow {
    /// The focus of the window itself. Without a focus, GPUI sends no keys to the window.
    focus: FocusHandle,
    /// `None` is the system font of GPUI.
    font: Option<SharedString>,
    /// The jobs whose details are visible.
    open: Rc<HashSet<String>>,
    /// The place of the mouse over the chart of the CPU use, from the left side of the window.
    hover: Option<Pixels>,
    day: charts::DayHover,
    history: ListState,
    /// The jobs in `history`.
    listed: Vec<String>,
}

impl MainWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&Live::global(cx), |this, live, cx| {
            if let Some(snapshot) = &live.read(cx).snapshot {
                this.list(&snapshot.finished);
            }
            cx.notify();
        })
        .detach();
        cx.observe(&Cancels::global(cx), |_, _, cx| cx.notify())
            .detach();
        #[cfg(target_os = "macos")]
        if let Some(command) = crate::command::Command::global(cx) {
            cx.observe(&command, |_, _, cx| cx.notify()).detach();
        }
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        // The clocks run each second, also when the queue does not change.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        // A button or a job with the focus can disappear.
        cx.on_focus_lost(window, |this, window, cx| this.focus.focus(window, cx))
            .detach();
        let mut this = Self {
            focus,
            font: desktop_font(cx),
            open: Rc::default(),
            hover: None,
            day: Default::default(),
            history: ListState::new(0, ListAlignment::Top, px(200.)),
            listed: Vec::new(),
        };
        if let Some(snapshot) = &Live::global(cx).read(cx).snapshot {
            this.list(&snapshot.finished);
        }
        this
    }

    /// Tells the list which rows are new, so that it keeps its place.
    fn list(&mut self, finished: &[JobView]) {
        // New jobs come at the top, and old jobs go at the end. Both can happen at the same time.
        let first = self.listed.first();
        let added = first.and_then(|first| finished.iter().position(|job| job.id == *first));
        let added = added.unwrap_or(0);
        let (old, new) = (&self.listed, &finished[added..]);
        let same = |(a, b): &(&String, &JobView)| **a == b.id;
        let start = old.iter().zip(new).take_while(same).count();
        let rest = old.len().min(new.len()) - start;
        let pairs = old.iter().rev().zip(new.iter().rev());
        let end = pairs.take(rest).take_while(same).count();
        let (changed, count) = (start..old.len() - end, new.len() - end - start);
        // A change of nothing would still move the place of the list.
        if !changed.is_empty() || count > 0 {
            self.history.splice(changed, count);
        }
        if added > 0 {
            let top = self.history.logical_scroll_top();
            self.history.splice(0..0, added);
            // At the top, the user wants to see the new jobs.
            if top.item_ix == 0 && top.offset_in_item <= px(0.) {
                self.history.scroll_to(top);
            }
        }
        self.listed = finished.iter().map(|job| job.id.clone()).collect();
    }

    /// Shows or hides the details of a job.
    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        let open = Rc::make_mut(&mut self.open);
        if !open.remove(id) {
            open.insert(id.to_string());
        }
        if let Some(row) = self.listed.iter().position(|job| job == id) {
            self.history.remeasure_items(row..row + 1);
        }
        cx.notify();
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window);
        let live = Live::global(cx).read(cx);
        let error = live.error.clone();
        let snapshot = live.snapshot.clone();
        let now = now();

        let bar = title_bar::is_needed(window).then(|| title_bar::title_bar(theme, window, cx));
        let frame = div()
            .id("main")
            .track_focus(&self.focus)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .on_key_down(|event, window, cx| {
                if event.keystroke.key == "tab" {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                }
            })
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.ink)
            .when_some(self.font.clone(), |this, font| this.font_family(font))
            .text_size(px(14.))
            .line_height(px(19.))
            // All digits get the same width, so a clock does not move.
            .font_features(FontFeatures(vec![("tnum".into(), 1)].into()))
            .children(bar);
        let content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_4()
            .children(error.map(|error| warning(format!("Cannot read the queue: {error}"), theme)));
        #[cfg(target_os = "macos")]
        let content = content.children(command::notice(theme, cx));
        let Some(snapshot) = snapshot else {
            return frame.child(content.child(div().text_color(theme.soft).child("Loading…")));
        };
        let log_error = snapshot.log_error.as_ref();
        let content = content
            .child(summary(&snapshot, now, theme))
            .children(
                log_error.map(|error| warning(format!("Cannot read the log: {error}"), theme)),
            )
            .children(snapshot.outside.iter().map(|work| outside(work, theme)))
            .child(
                div()
                    .flex()
                    .flex_grow(5.)
                    .flex_basis(px(0.))
                    // The chart of the CPU use needs this. The list of finished jobs can be lower.
                    .min_h(px(310.))
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_grow(5.)
                            .flex_basis(px(0.))
                            .min_w_0()
                            .gap_3()
                            .child(self.computer_card(&snapshot, now, theme, cx))
                            .child(self.day_card(&snapshot, now, theme, cx)),
                    )
                    .child(self.queue_card(&snapshot, now, theme, cx)),
            )
            .child(self.history_card(&snapshot, theme, cx));
        frame.child(content)
    }
}

/// The font of the desktop on Linux. GPUI uses "IBM Plex Sans" there. Without that font, it takes
/// another one and then shows no bold text.
fn desktop_font(cx: &App) -> Option<SharedString> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let mut command = Command::new("fc-match");
    command.args(["-f", "%{family[0]}", "system-ui"]);
    let font = String::from_utf8(command.output().ok()?.stdout).ok()?;
    let is_known = cx.text_system().all_font_names().contains(&font);
    is_known.then(|| font.into())
}

fn summary(snapshot: &Snapshot, now: f64, theme: Theme) -> Div {
    let waiting = snapshot.waiting.len();
    let text = if snapshot.active.is_empty() && waiting == 0 {
        "No job runs or waits".to_string()
    } else {
        let free = snapshot.schedule(now).free;
        let free = free.map(|free| format!(", free at about {}", time_of_day(now + free)));
        format!("{waiting} waiting{}", free.unwrap_or_default())
    };
    div()
        .flex()
        .justify_between()
        .text_color(theme.soft)
        .child(text)
        .child(concat!("Version ", env!("CARGO_PKG_VERSION")))
}

fn outside(work: &Outside, theme: Theme) -> Div {
    let place = work.place();
    let action = work.cores.map_or("runs now".into(), |cores| {
        format!("used {cores:.1} cores in the last {HEAVY_SPAN:.0} seconds")
    });
    let text = format!(
        "Outside the queue: {} (process {}) {action}. {place}",
        work.command, work.pid
    );
    warning(text, theme)
}

fn warning(text: String, theme: Theme) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(theme.warning)
        .text_color(theme.warning)
        .child(text)
}

fn card(theme: Theme) -> Div {
    div()
        .min_h_0()
        .min_w_0()
        .flex()
        .flex_col()
        .p_4()
        .bg(theme.surface)
        .border_1()
        .border_color(theme.line)
        .rounded(px(14.))
}

fn heading(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::BOLD).child(text.into())
}

/// The icon and the name of the type of a job.
fn tag(job: &JobView, theme: Theme) -> Div {
    let job_type = job.job_type;
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .w(px(112.))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(7.))
                .bg(theme.job_type(job_type))
                .child(icon(job_type).text_color(theme.on_color)),
        )
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_nowrap()
                .child(job_type.label()),
        )
}

/// The thread, branch, folder and command of a job.
fn details(job: &JobView, extra: Option<(&'static str, String)>, theme: Theme) -> Div {
    let waits = (job.started.is_none() && job.ended.is_none())
        .then(|| format!("since {}", time_of_day(job.queued)));
    let branch = job.branch.clone().unwrap_or_default();
    // The last value is the exact text for the clipboard. The window shows a shorter one.
    let facts = [
        ("Job", job.name.clone(), None),
        ("Thread", job.thread_text(), None),
        ("Branch", branch.clone(), Some(branch)),
        ("Folder", job.folder.clone(), Some(job.full_folder.clone())),
        (
            "Command",
            job.command.clone(),
            Some(job.shell_command.clone()),
        ),
        ("Waits", waits.unwrap_or_default(), None),
    ];
    let extra = extra.map(|(name, text)| (name, text, None));
    let facts = facts.into_iter().chain(extra);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .pt_2()
        .text_size(px(13.))
        .children(
            facts
                .filter(|(_, text, _)| !text.is_empty())
                .map(|(name, text, exact)| {
                    div()
                        .flex()
                        .gap_3()
                        .child(
                            div()
                                .flex_none()
                                .w(px(80.))
                                .whitespace_nowrap()
                                .text_color(theme.soft)
                                .child(name),
                        )
                        // GPUI cannot show a line end in some texts, and a command can have them.
                        .child(div().min_w_0().child(text.replace('\n', " ")))
                        .children(exact.map(|exact| copy_button(name, exact, job, theme)))
                }),
        )
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

fn time_text(time: f64, format: &str) -> String {
    Timestamp::from_second(time as i64).map_or_else(
        |_| String::new(),
        |time| {
            let time = time.to_zoned_datetime(TimeZone::system());
            time.strftime(format).to_string()
        },
    )
}

fn time_of_day(time: f64) -> String {
    time_text(time, "%H:%M")
}

fn length(seconds: Option<f64>) -> String {
    seconds.map_or("–".into(), duration)
}
