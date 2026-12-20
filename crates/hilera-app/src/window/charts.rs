//! The load of the last 30 minutes with the jobs that ran, and the jobs of the last 12 hours.

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Bounds, Context, Div, FontWeight, Hsla, PathBuilder, Pixels, Point, TextAlign, TextRun,
    TransformationMatrix, Window, canvas, div, fill, point, prelude::*, px, quad, size,
};
use hilera_core::dashboard::{
    JobType, LOAD_SPAN, LoadPoint, Run, Snapshot, describe_load, duration,
};

use super::{
    MainWindow, card, heading,
    queue::one_line,
    theme::{CROSS, Theme, icon_data},
    time_of_day,
};

const HALF_DAY: f64 = 12.0 * 3600.0;
/// The space for the numbers at the left side of the load chart.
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
        let nearest = runs
            .iter()
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))?;
        (distance(nearest) <= f64::from(REACH)).then_some(nearest)
    }
}

impl MainWindow {
    pub(super) fn load_card(
        &self,
        snapshot: &Snapshot,
        now: f64,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let (state, numbers) = describe_load(&snapshot.loads, snapshot.cores).unwrap_or_default();
        let chart = LoadChart {
            points: snapshot.loads.clone(),
            cores: snapshot.cores,
            bars: bars(&snapshot.runs(now - LOAD_SPAN, now)),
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
                    .child(heading(state))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(theme.soft)
                            .child(numbers),
                    ),
            )
            .child(
                div()
                    .id("load")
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
        let busy: f64 = runs.iter().map(|run| run.end - run.start.max(from)).sum();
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
                .rounded_lg()
                .border_1()
                .border_color(theme.line)
                .bg(theme.background)
                .shadow_md()
                .text_size(px(13.))
                .child(one_line(&text))
        });
        let place = self.day.strip.clone();
        let bars = bars(&runs);
        let strip = canvas(
            move |bounds, _, _| place.set(bounds),
            move |bounds, (), window, _| {
                window.paint_quad(fill(bounds, theme.background).corner_radii(px(6.)));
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
                    let bounds = Bounds::new(origin, size(length, bounds.size.height));
                    window.paint_quad(fill(bounds, color));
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
}

fn bars(runs: &[Run]) -> Vec<Bar> {
    let bar = |run: &Run| Bar {
        start: run.start,
        end: run.end,
        job_type: run.job.job_type,
        is_active: run.is_active,
        is_bad: !run.is_active && run.job.outcome().is_bad(),
    };
    runs.iter().map(bar).collect()
}

struct LoadChart {
    points: Vec<LoadPoint>,
    cores: usize,
    bars: Vec<Bar>,
    now: f64,
    hover: Option<Pixels>,
    theme: Theme,
}

impl LoadChart {
    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let theme = self.theme;
        let (left, right) = (bounds.left() + px(LEFT), bounds.right() - px(4.));
        let (top, bottom) = (bounds.top() + px(10.), bounds.bottom() - px(BELOW));
        if right <= left || bottom <= top {
            return;
        }
        let top_load = top_load(&self.points, self.cores);
        let x = |time: f64| left + (right - left) * place(time, self.now);
        let y = |load: f64| bottom - (bottom - top) * (load / top_load).min(1.0) as f32;
        let line = |y: Pixels| Bounds::new(point(left, y), size(right - left, px(1.)));

        window.paint_quad(fill(line(bottom), theme.line));
        for part in parts(&self.points) {
            let curve: Vec<_> = part.iter().map(|p| point(x(p.time), y(p.load))).collect();
            paint_curve(&curve, bottom, theme, window);
        }
        let mut dashes = PathBuilder::stroke(px(1.)).dash_array(&[px(5.), px(4.)]);
        let room = y(self.cores as f64);
        dashes.move_to(point(left, room));
        dashes.line_to(point(right, room));
        if let Ok(path) = dashes.build() {
            window.paint_path(path, theme.ink);
        }

        for bar in &self.bars {
            let start = x(bar.start);
            let length = (x(bar.end) - start - px(2.)).max(px(3.));
            let place = Bounds::new(point(start, bottom + px(7.)), size(length, px(22.)));
            paint_job(bar, place, theme, window, cx);
        }

        let mut text = |text: String, at: Point<Pixels>, align| {
            paint_text(text, at, align, false, theme.soft, window, cx);
        };
        let middle = px(8.);
        text(
            self.cores.to_string(),
            point(bounds.left(), room - middle),
            TextAlign::Left,
        );
        text(
            top_load.to_string(),
            point(bounds.left(), top - middle),
            TextAlign::Left,
        );
        let below = bounds.bottom() - px(17.);
        text("30 min ago".into(), point(left, below), TextAlign::Left);
        text("now".into(), point(right, below), TextAlign::Right);

        let nearest = match self.hover {
            Some(hover) => self.points.iter().min_by(|a, b| {
                let distance = |p: &LoadPoint| f32::from(x(p.time) - hover).abs();
                distance(a).total_cmp(&distance(b))
            }),
            None => self.points.last(),
        };
        let Some(nearest) = nearest else { return };
        let dot = point(x(nearest.time), y(nearest.load));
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
            paint_text(
                text,
                point(at, top - middle),
                align,
                true,
                theme.ink,
                window,
                cx,
            );
        }
        let place = Bounds::centered_at(dot, size(px(10.), px(10.)));
        let circle = quad(
            place,
            px(5.),
            theme.signal,
            px(2.),
            theme.surface,
            Default::default(),
        );
        window.paint_quad(circle);
    }

    /// The time, the load and the job at a point.
    fn hover_text(&self, at: &LoadPoint) -> String {
        let ran = |bar: &&Bar| bar.start <= at.time && (bar.is_active || bar.end >= at.time);
        let job = self.bars.iter().find(ran);
        let job = job.map(|bar| format!(", {}", bar.job_type.label()));
        let (time, load) = (time_of_day(at.time), at.load.round());
        format!("{time}, load {load}{}", job.unwrap_or_default())
    }
}

/// The place of a time in the last 30 minutes, from 0 to 1.
fn place(time: f64, now: f64) -> f32 {
    ((time - now + LOAD_SPAN) / LOAD_SPAN).clamp(0.0, 1.0) as f32
}

/// The load at the top of the chart: a multiple of 10, and at least two times the cores.
fn top_load(points: &[LoadPoint], cores: usize) -> f64 {
    let most = points.iter().map(|p| p.load).fold(0.0, f64::max);
    ((most / 10.0).ceil() * 10.0).max(2.0 * cores as f64)
}

/// The points without a gap between them.
fn parts(points: &[LoadPoint]) -> impl Iterator<Item = &[LoadPoint]> {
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
    let radius = px(5.).min(place.size.width / 2.);
    let (fill, border, icon) = if bar.is_bad {
        (theme.surface, px(2.), theme.warning)
    } else {
        (color, px(0.), theme.on_color)
    };
    let shape = quad(
        place,
        radius,
        fill,
        border,
        theme.warning,
        Default::default(),
    );
    window.paint_quad(shape);
    if place.size.width > px(22.) {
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

fn paint_text(
    text: String,
    at: Point<Pixels>,
    align: TextAlign,
    is_bold: bool,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let mut font = window.text_style().font();
    if is_bold {
        font.weight = FontWeight::BOLD;
    }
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

    fn points(loads: &[(f64, f64)]) -> Vec<LoadPoint> {
        let point = |&(time, load)| LoadPoint { time, load };
        loads.iter().map(point).collect()
    }

    #[test]
    fn the_top_has_space_for_the_curve() {
        assert_eq!(top_load(&points(&[(0.0, 3.0)]), 10), 20.0);
        assert_eq!(top_load(&points(&[(0.0, 3.0), (5.0, 41.0)]), 10), 50.0);
        assert_eq!(top_load(&[], 4), 8.0);
    }

    #[test]
    fn the_curve_has_a_gap_where_the_computer_slept() {
        let points = points(&[(0.0, 1.0), (5.0, 1.0), (100.0, 1.0), (105.0, 1.0)]);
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
    fn a_time_before_the_chart_is_at_its_left_side() {
        assert_eq!(place(0.0, 5000.0), 0.0);
        assert_eq!(place(5000.0 - LOAD_SPAN / 2.0, 5000.0), 0.5);
        assert_eq!(place(5000.0, 5000.0), 1.0);
    }
}
