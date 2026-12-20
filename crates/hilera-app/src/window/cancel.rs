//! The part of a job that cancels it.

use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, Div, FontWeight, Hsla, MouseButton, Pixels, Role, SharedString, Window,
    canvas, div, prelude::*, px,
};
use hilera_core::dashboard::JobView;

use super::{MainWindow, theme::Theme};
use crate::cancel::{Cancels, State};

/// The time that a person needs to see that a button moved.
const SETTLE: Duration = Duration::from_millis(700);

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
        let text = |text: String| div().flex_1().min_w_0().child(text);
        Some(match state {
            None => row.child(button("cancel", "Cancel Job", job, theme, Cancels::request)),
            Some(State::Asks) => row
                .child(text("This job is active. Stop it now?".into()))
                .child(button("keep", "Keep Job", job, theme, Cancels::dismiss))
                .child(
                    button("stop", "Stop Job", job, theme, Cancels::confirm).color(theme.warning),
                ),
            Some(State::Stops) => row.text_color(theme.soft).child(text(
                "Stopping… This usually takes less than 2 minutes.".into(),
            )),
            Some(State::Failed(error)) => row
                .child(text(format!("Cannot cancel the job: {error}")).text_color(theme.warning))
                .child(button("close", "Close", job, theme, Cancels::dismiss)),
        })
    }
}

/// A button that cancels a job, or that answers the question about it.
///
/// When a job ends, the jobs below it move up. Their buttons can then be under a mouse that was
/// about to click something else. So a click with the mouse counts only if the button was at the
/// same place for `SETTLE` before the press. A click that does not count starts that time again, so
/// a person who clicks many times cancels one job only. A key always goes to the button that has the
/// focus.
#[derive(IntoElement)]
struct Button {
    id: SharedString,
    label: &'static str,
    job: JobView,
    theme: Theme,
    action: Action,
    color: Option<Hsla>,
}

fn button(id: &str, label: &'static str, job: &JobView, theme: Theme, action: Action) -> Button {
    Button {
        id: format!("{id}-{}", job.id).into(),
        label,
        job: job.clone(),
        theme,
        action,
        color: None,
    }
}

impl Button {
    fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }
}

/// What a button knows about its place in the window and about the mouse.
#[derive(Default)]
struct Place {
    bounds: Bounds<Pixels>,
    /// The time when the button came to this place, or of the last press or click that did not
    /// count. This is `None` before the first drawing.
    since: Option<Instant>,
    is_press_valid: bool,
}

impl Place {
    fn draw(&mut self, bounds: Bounds<Pixels>, now: Instant) {
        if self.since.is_none() || self.bounds != bounds {
            self.bounds = bounds;
            self.since = Some(now);
        }
    }

    fn press(&mut self, click_count: usize, now: Instant) {
        self.is_press_valid = self.accepts(click_count, now);
    }

    /// Tells if the click counts.
    fn release(&mut self, click_count: usize, now: Instant) -> bool {
        self.accepts(click_count, now) && self.is_press_valid
    }

    fn accepts(&mut self, click_count: usize, now: Instant) -> bool {
        let is_settled = self
            .since
            .is_some_and(|since| now.duration_since(since) >= SETTLE);
        // The second click of a double click belongs to the first one.
        let accepts = is_settled && click_count == 1;
        if !accepts {
            self.since = Some(now);
        }
        accepts
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            job,
            theme,
            action,
            ..
        } = self;
        // GPUI forgets this when the button disappears.
        let place = window.use_keyed_state(id.clone(), cx, |_, _| Place::default());
        let drawn = place.clone();
        let watch = canvas(
            move |bounds, _, cx| {
                let now = cx.background_executor().now();
                drawn.update(cx, |place, _| place.draw(bounds, now));
            },
            |_, _, _, _| {},
        );
        let pressed = place.clone();
        let selector = id.clone();
        div()
            .id(id)
            .debug_selector(move || selector.to_string())
            .relative()
            .role(Role::Button)
            .aria_label(self.label)
            .tab_index(0)
            .cursor_pointer()
            .flex_none()
            .px_3()
            .py_1()
            .rounded(px(6.))
            .border_1()
            .border_color(self.color.unwrap_or(theme.soft))
            .when_some(self.color, |this, color| this.text_color(color))
            .font_weight(FontWeight::SEMIBOLD)
            .hover(|style| style.bg(theme.tint))
            .focus_visible(|style| style.border_color(theme.signal))
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                let now = cx.background_executor().now();
                pressed.update(cx, |place, _| place.press(event.click_count, now));
            })
            .on_click(move |event, _: &mut Window, cx: &mut App| {
                let now = cx.background_executor().now();
                if event.is_keyboard()
                    || place.update(cx, |place, _| place.release(event.click_count(), now))
                {
                    Cancels::global(cx).update(cx, |cancels, cx| action(cancels, &job, cx));
                }
            })
            .child(watch.absolute().size_full())
            .child(self.label)
    }
}
