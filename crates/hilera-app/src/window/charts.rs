//! The CPU use of the last 30 minutes with the jobs that ran, and the jobs of the last 12 hours.

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Bounds, Context, Div, Font, FontWeight, Hsla, PathBuilder, Pixels, Point, TextAlign,
    TextRun, TransformationMatrix, Window, canvas, div, fill, point, prelude::*, px, quad, size,
};
use hilera_core::dashboard::{
    COMPUTER_SPAN, ComputerPoint, JobType, Run, Snapshot, describe_computer, duration,
};

use super::{
    MainWindow, card, heading,
    queue::one_line,
    theme::{CROSS, MONO, Theme, icon_data},
    time_of_day,
};

const HALF_DAY: f64 = 12.0 * 3600.0;
/// The space for the numbers at the left side of the chart of the CPU use.
const LEFT: f32 = 34.0;
/// The space for the jobs and the texts below the curve.
const BELOW: f32 = 52.0;
/// Without a measurement for this time, the computer slept. The curve has a gap there.
const GAP: f64 = 30.0;
/// Many bars of the last 12 hours are very narrow. The mouse can be this far from a bar.
const REACH: f32 = 4.0;

/// The mouse over the bars of the last 12 hours.
#[derive(Default)]
pub(super) struct DayHover {
    /// The place of the bars in the window, from the last time that they were drawn.
    strip: Rc<Cell<Bounds<Pixels>>>,
    /// The place of the mouse, from the left side of the window.
    mouse: Option<Pixels>,
}

impl DayHover {
    /// The job at the mouse. `from` is the time at the left side.
    fn run<'a, 'b>(&self, runs: &'a [Run<'b>], from: f64) -> Option<&'a Run<'b>> {
        let strip = self.strip.get();
        let second = f64::from(f32::from(strip.size.width)) / HALF_DAY;
        let mouse = f64::from(f32::from(self.mouse? - strip.left()));
        let distance = |run: &Run| {
            let (start, end) = ((run.start - from) * second, (run.end - from) * second);
            (start - mouse).max(mouse - end).max(0.0)
        };
        let nearest = runs.iter().min_by(|a, b| {
            // The bar of a short job can be on top of the bar of a long one.
            let length = |run: &Run| run.end - run.start;
            let by_length = length(a).total_cmp(&length(b));
            distance(a).total_cmp(&distance(b)).then(by_length)
        })?;
        (distance(nearest) <= f64::from(REACH)).then_some(nearest)
    }
}

impl MainWindow {
    pub(super) fn computer_card(
        &self,
        snapshot: &Snapshot,
        now: f64,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let (state, numbers) = describe_computer(&snapshot.computer).unwrap_or_default();
        let chart = CpuChart {
            points: snapshot.computer.clone(),
            bars: bars(&snapshot.runs(now - COMPUTER_SPAN, now)),
            now,
            hover: self.hover,
            theme,
        };
        card(theme)
            .flex_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .gap_x_3()
                    .pb_2()
                    .child(heading(state).max_w_full())
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(theme.soft)
                            .child(numbers),
                    ),
            )
            .child(
                div()
                    .id("cpu")
                    .flex_1()
                    .min_h_0()
                    .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                        this.hover = Some(event.position.x);
                        cx.notify();
                    }))
                    .on_hover(cx.listener(|this, is_over: &bool, _, cx| {
                        if !is_over {
                            this.hover = None;
                            cx.notify();
                        }
                    }))
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, cx| chart.paint(bounds, window, cx),
                        )
                        .size_full(),
                    ),
            )
    }
}

impl MainWindow {
    /// The card with one bar for each job of the last 12 hours.
    pub(super) fn day_card(
        &self,
        snapshot: &Snapshot,
        now: f64,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let from = now - HALF_DAY;
        let runs = snapshot.runs(from, now);
        let busy = busy(&runs, from);
        let jobs = if runs.len() == 1 { "job" } else { "jobs" };
        let text = format!("{} {jobs}, busy {}", runs.len(), duration(busy));
        let label = self.day.run(&runs, from).map(|run| {
            let text = format!("{}: {}", run.job.name, duration(run.end - run.start));
            div()
                .absolute()
                .bottom(px(38.))
                .left_0()
                .max_w_full()
                .px_3()
                .py_2()
                .border_1()
                .border_color(theme.line)
                .bg(theme.background)
                .text_size(px(13.))
                .child(one_line(&text))
        });
        let place = self.day.strip.clone();
        let bars = bars(&runs);
        let strip = canvas(
            move |bounds, _, _| place.set(bounds),
            move |bounds, (), window, _| {
                window.paint_quad(fill(bounds, theme.background));
                for bar in &bars {
                    let place = |time: f64| ((time - from) / HALF_DAY).clamp(0.0, 1.0) as f32;
                    let width = bounds.size.width;
                    let length = (width * (place(bar.end) - place(bar.start))).max(px(2.));
                    let left = (width * place(bar.start)).min(width - px(2.));
                    let color = match bar {
                        Bar {
                            is_active: true, ..
                        } => theme.signal,
                        Bar { is_bad: true, .. } => theme.warning,
                        _ => theme.idle,
                    };
                    let origin = bounds.origin + point(left, px(0.));
                    let place = Bounds::new(origin, size(length, bounds.size.height));
                    if bar.is_beside {
                        let (gap, bar) = lower_half(place);
                        window.paint_quad(fill(gap, theme.background));
                        window.paint_quad(fill(bar, color));
                    } else {
                        window.paint_quad(fill(place, color));
                    }
                }
            },
        );
        card(theme)
            .flex_none()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .gap_x_3()
                    .pb_2()
                    .child(heading("Last 12 hours"))
                    .child(div().text_size(px(13.)).text_color(theme.soft).child(text)),
            )
            .child(
                div()
                    .id("day")
                    .relative()
                    .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                        this.day.mouse = Some(event.position.x);
                        cx.notify();
                    }))
                    .on_hover(cx.listener(|this, is_over: &bool, _, cx| {
                        if !is_over {
                            this.day.mouse = None;
                            cx.notify();
                        }
                    }))
                    .child(strip.w_full().h(px(32.)))
                    // The label covers the line above the bars.
                    .children(label.map(gpui::deferred)),
            )
    }
}

/// A job in a chart.
struct Bar {
    start: f64,
    end: f64,
    job_type: JobType,
    is_active: bool,
    is_bad: bool,
    /// Another job already ran when this one started. The bar is then on top of the other one.
    is_beside: bool,
}

/// The bars in the order in which the chart draws them: the bars that are on top come last.
fn bars(runs: &[Run]) -> Vec<Bar> {
    let mut runs: Vec<_> = runs.iter().collect();
    runs.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut main_end = f64::MIN;
    let bar = |run: &Run| {
        let is_beside = run.start < main_end;
        if !is_beside {
            main_end = run.end;
        }
        Bar {
            start: run.start,
            end: run.end,
            job_type: run.job.job_type,
            is_active: run.is_active,
            is_bad: !run.is_active && run.job.outcome().is_bad(),
            is_beside,
        }
    };
    let mut bars: Vec<_> = runs.into_iter().map(bar).collect();
    bars.sort_by_key(|bar| bar.is_beside);
    bars
}

/// The place of a bar on top of another one, with the gap that separates them.
fn lower_half(place: Bounds<Pixels>) -> (Bounds<Pixels>, Bounds<Pixels>) {
    let from = |top: Pixels| {
        let origin = place.origin + point(px(0.), top);
        Bounds::new(origin, size(place.size.width, place.size.height - top))
    };
    let middle = place.size.height / 2.;
    (from(middle - px(1.)), from(middle + px(1.)))
}

/// The time in which one job or more ran, from `from` on.
fn busy(runs: &[Run], from: f64) -> f64 {
    let mut times: Vec<_> = runs.iter().map(|run| (run.start, run.end)).collect();
    times.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut until = from;
    let mut busy = 0.0;
    for (start, end) in times {
        busy += (end - start.max(until)).max(0.0);
        until = until.max(end);
    }
    busy
}

struct CpuChart {
    points: Vec<ComputerPoint>,
    bars: Vec<Bar>,
    now: f64,
    hover: Option<Pixels>,
    theme: Theme,
}

impl CpuChart {
    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let theme = self.theme;
        let (left, right) = (bounds.left() + px(LEFT), bounds.right() - px(4.));
        let (top, bottom) = (bounds.top() + px(26.), bounds.bottom() - px(BELOW));
        if right <= left || bottom <= top {
            return;
        }
        let x = |time: f64| left + (right - left) * place(time, self.now);
        // The top is all cores.
        let y = |p: &ComputerPoint| {
            let share = p.used.busy_cores / p.used.cores.max(1) as f64;
            bottom - (bottom - top) * share.clamp(0.0, 1.0) as f32
        };
        let line = |y: Pixels| Bounds::new(point(left, y), size(right - left, px(1.)));

        window.paint_quad(fill(line(bottom), theme.line));
        for part in parts(&self.points) {
            let curve: Vec<_> = part.iter().map(|p| point(x(p.time), y(p))).collect();
            paint_curve(&curve, bottom, theme, window);
        }
        let mut dashes = PathBuilder::stroke(px(1.)).dash_array(&[px(5.), px(4.)]);
        dashes.move_to(point(left, top));
        dashes.line_to(point(right, top));
        if let Ok(path) = dashes.build() {
            window.paint_path(path, theme.ink);
        }

        for bar in &self.bars {
            let start = x(bar.start);
            let length = (x(bar.end) - start - px(2.)).max(px(3.));
            let place = Bounds::new(point(start, bottom + px(7.)), size(length, px(22.)));
            if bar.is_beside {
                let (gap, place) = lower_half(place);
                window.paint_quad(fill(gap, theme.surface));
                paint_job(bar, place, theme, window, cx);
            } else {
                paint_job(bar, place, theme, window, cx);
            }
        }

        let mut text = |text: String, at: Point<Pixels>, align| {
            let mut font = window.text_style().font();
            font.family = MONO.into();
            font.weight = FontWeight::MEDIUM;
            paint_text(text, bounds, at, align, font, theme.soft, window, cx);
        };
        let middle = px(8.);
        if let Some(last) = self.points.last() {
            let place = point(bounds.left(), top - middle);
            text(last.used.cores.to_string(), place, TextAlign::Left);
        }
        text(
            "0".into(),
            point(bounds.left(), bottom - middle),
            TextAlign::Left,
        );
        let below = bounds.bottom() - px(17.);
        text("30 min ago".into(), point(left, below), TextAlign::Left);
        text("now".into(), point(right, below), TextAlign::Right);

        let nearest = match self.hover {
            Some(hover) => self.points.iter().min_by(|a, b| {
                let distance = |p: &ComputerPoint| f32::from(x(p.time) - hover).abs();
                distance(a).total_cmp(&distance(b))
            }),
            None => self.points.last(),
        };
        let Some(nearest) = nearest else { return };
        let dot = point(x(nearest.time), y(nearest));
        if self.hover.is_some() {
            let line = Bounds::new(point(dot.x, top), size(px(1.), bottom - top));
            window.paint_quad(fill(line, theme.soft));
            let is_right = dot.x > left + (right - left) * 0.5;
            let (at, align) = if is_right {
                (dot.x - px(8.), TextAlign::Right)
            } else {
                (dot.x + px(8.), TextAlign::Left)
            };
            let text = self.hover_text(nearest);
            // This sentence can be as wide as the chart, so it has the narrower font.
            let mut font = window.text_style().font();
            font.weight = FontWeight::BOLD;
            paint_text(
                text,
                bounds,
                // Above the line of all cores.
                point(at, bounds.top()),
                align,
                font,
                theme.ink,
                window,
                cx,
            );
        }
        let place = Bounds::centered_at(dot, size(px(10.), px(10.)));
        let mark = quad(
            place,
            px(0.),
            theme.signal,
            px(2.),
            theme.surface,
            Default::default(),
        );
        window.paint_quad(mark);
    }

    /// The time, the busy cores and the jobs at a point.
    fn hover_text(&self, at: &ComputerPoint) -> String {
        let ran = |bar: &&Bar| bar.start <= at.time && (bar.is_active || bar.end >= at.time);
        let jobs = self.bars.iter().filter(ran);
        let jobs: Vec<_> = jobs.map(|bar| bar.job_type.label()).collect();
        let jobs = if jobs.is_empty() {
            String::new()
        } else {
            format!(", {}", jobs.join(" + "))
        };
        let (time, busy) = (time_of_day(at.time), at.used.busy_cores.round());
        format!("{time}, {busy} of {} cores busy{jobs}", at.used.cores)
    }
}

/// The place of a time in the last 30 minutes, from 0 to 1.
fn place(time: f64, now: f64) -> f32 {
    ((time - now + COMPUTER_SPAN) / COMPUTER_SPAN).clamp(0.0, 1.0) as f32
}

/// The points without a gap between them.
fn parts(points: &[ComputerPoint]) -> impl Iterator<Item = &[ComputerPoint]> {
    points.chunk_by(|a, b| b.time - a.time <= GAP)
}

fn paint_curve(curve: &[Point<Pixels>], bottom: Pixels, theme: Theme, window: &mut Window) {
    let [first, .., last] = curve else { return };
    let mut area = PathBuilder::fill();
    area.move_to(point(first.x, bottom));
    let mut line = PathBuilder::stroke(px(2.));
    line.move_to(*first);
    for at in curve {
        area.line_to(*at);
        line.line_to(*at);
    }
    area.line_to(point(last.x, bottom));
    area.close();
    for (path, color) in [(area, theme.tint), (line, theme.signal)] {
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

fn paint_job(bar: &Bar, place: Bounds<Pixels>, theme: Theme, window: &mut Window, cx: &App) {
    let color = theme.job_type(bar.job_type);
    let (fill, border, icon) = if bar.is_bad {
        (theme.surface, px(2.), theme.warning)
    } else {
        (color, px(0.), theme.on_color)
    };
    let shape = quad(
        place,
        px(0.),
        fill,
        border,
        theme.warning,
        Default::default(),
    );
    window.paint_quad(shape);
    if place.size.width > px(22.) && place.size.height > px(16.) {
        let icon_place = Bounds::centered_at(place.center(), size(px(16.), px(16.)));
        // GPUI keeps the picture of an icon under its name.
        let (name, data) = if bar.is_bad {
            ("bad", CROSS)
        } else {
            (bar.job_type.label(), icon_data(bar.job_type))
        };
        let same_size = TransformationMatrix::unit();
        let _ = window.paint_svg(icon_place, name.into(), Some(data), same_size, icon, cx);
    }
}

/// Paints one line. The text moves if it does not fit into `bounds` at its place.
#[allow(clippy::too_many_arguments)]
fn paint_text(
    text: String,
    bounds: Bounds<Pixels>,
    at: Point<Pixels>,
    align: TextAlign,
    font: Font,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let run = TextRun {
        len: text.len(),
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(text.into(), px(12.), &[run], None);
    let left = match align {
        TextAlign::Right => at.x - line.width,
        _ => at.x,
    };
    let left = left.min(bounds.right() - line.width).max(bounds.left());
    let _ = line.paint(
        point(left, at.y),
        px(16.),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use hilera_core::{ComputerUse, Memory, Pressure};

    #[test]
    fn the_curve_has_a_gap_where_the_computer_slept() {
        let used = ComputerUse {
            cores: 10,
            busy_cores: 1.0,
            memory: Memory {
                pressure: Pressure::Normal,
                available: 0,
            },
        };
        let points = [0.0, 5.0, 100.0, 105.0].map(|time| ComputerPoint { time, used });
        let lengths: Vec<_> = parts(&points).map(<[_]>::len).collect();
        assert_eq!(lengths, [2, 2]);
    }

    #[test]
    fn the_mouse_finds_the_job_of_a_narrow_bar() {
        let jobs = ["wide", "narrow"].map(|name| super::super::tests::job(1, name));
        let run = |n: usize, start: f64, end: f64| Run {
            job: &jobs[n],
            start,
            end,
            is_active: false,
        };
        // One point of the window is one minute.
        let strip = Bounds::new(point(px(100.), px(0.)), size(px(720.), px(32.)));
        let runs = [run(0, 0.0, 6000.0), run(1, 12000.0, 12001.0)];
        let find = |mouse: f32| {
            let hover = DayHover {
                strip: Rc::new(Cell::new(strip)),
                mouse: Some(px(mouse)),
            };
            hover.run(&runs, 0.0).map(|run| run.job.name.clone())
        };
        assert_eq!(find(150.).as_deref(), Some("wide"));
        assert_eq!(find(297.).as_deref(), Some("narrow"));
        assert_eq!(find(303.).as_deref(), Some("narrow"));
        assert_eq!(find(250.), None);
    }

    #[test]
    fn a_job_beside_another_one_gets_its_own_bar() {
        let job = super::super::tests::job(1, "a job");
        let run = |start: f64, end: f64| Run {
            job: &job,
            start,
            end,
            is_active: false,
        };
        // The last main job starts while the second short job still runs.
        let runs = [
            run(90.0, 200.0),
            run(0.0, 80.0),
            run(70.0, 100.0),
            run(10.0, 20.0),
        ];
        let starts: Vec<_> = bars(&runs)
            .iter()
            .map(|bar| (bar.start, bar.is_beside))
            .collect();
        let expected = [(0.0, false), (90.0, false), (10.0, true), (70.0, true)];
        assert_eq!(starts, expected);
        assert_eq!(busy(&runs, 0.0), 200.0, "no time counts twice");
        assert_eq!(busy(&runs, 50.0), 150.0);
    }

    #[test]
    fn a_time_before_the_chart_is_at_its_left_side() {
        assert_eq!(place(0.0, 5000.0), 0.0);
        assert_eq!(place(5000.0 - COMPUTER_SPAN / 2.0, 5000.0), 0.5);
        assert_eq!(place(5000.0, 5000.0), 1.0);
    }
}
